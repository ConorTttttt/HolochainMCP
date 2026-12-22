//! The manifest `hctk/v1alpha1`, and the rules that it has to meet.

use crate::schema::{is_dna_hash, Compiler, RawSchema, Schema};
use crate::wire::Wire;
use hctk_ops::{ErrorCode, ToolError};
use hctk_profile::forbidden;
use holochain_client::ExternIO;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

const API_VERSION: &str = "hctk/v1alpha1";
const KIND: &str = "HappTools";
const DEFAULT_TIMEOUT_MS: u64 = 20_000;
const MAX_TIMEOUT_MS: u64 = 120_000;
const MAX_NAME: usize = 64;
/// Names that the toolkit's own operations start with.
const RESERVED: [&str; 9] = [
    "approval", "approve", "compat", "docs", "grant", "happ", "runtime", "token", "unyt",
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    #[serde(rename = "apiVersion")]
    api_version: String,
    kind: String,
    pub(crate) app: App,
    #[serde(default)]
    schemas: BTreeMap<String, RawSchema>,
    tools: Vec<RawTool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct App {
    pub(crate) name: String,
    pub(crate) role: String,
    pub(crate) holochain: String,
    pub(crate) dna_hashes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTool {
    name: String,
    description: String,
    zome: String,
    function: String,
    /// No default: whoever writes the manifest has to say.
    effect: RawEffect,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval: Option<RawApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input: Option<RawSchema>,
    payload: RawPayload,
    output: RawSchema,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawEffect {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawApproval {
    Required,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "`payload` must be `whole`, `none` or `{ field: <name> }`"
)]
enum RawPayload {
    Word(PayloadWord),
    Field(PayloadField),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PayloadWord {
    Whole,
    None,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PayloadField {
    field: String,
}

/// How a tool's input becomes the one argument of a zome function.
#[derive(Clone, Debug)]
enum Payload {
    Whole,
    Field(String),
    None,
}

/// One tool, checked and with its types resolved.
#[derive(Clone, Debug)]
pub struct Tool {
    /// With the app's name, such as `notes.list_notes`.
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) zome: String,
    pub(crate) function: String,
    pub(crate) writes: bool,
    pub(crate) timeout: Duration,
    pub(crate) input: Schema,
    payload: Payload,
    pub(crate) output: Schema,
}

/// An input that fits its tool.
#[derive(Clone, Debug)]
pub struct Prepared {
    /// With defaults filled in.
    pub input: Value,
    /// The MessagePack bytes for the zome function.
    pub encoded: Vec<u8>,
}

impl Tool {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn zome(&self) -> &str {
        &self.zome
    }
    pub fn function(&self) -> &str {
        &self.function
    }
    /// Whether the manifest calls it a write, which needs a person's approval.
    pub fn writes(&self) -> bool {
        self.writes
    }
    /// For one call of the zome function.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Checks an input against the manifest, and encodes it.
    pub fn prepare(&self, input: &Value) -> Result<Prepared, ToolError> {
        let (input, wire) = self.input.encode(input, "input").map_err(|problem| {
            ToolError::invalid_input(format!("invalid input for {}: {problem}", self.name))
        })?;
        let argument = match (&self.payload, wire) {
            (Payload::Whole, whole) => whole,
            (Payload::Field(field), Wire::Map(entries)) => entries
                .into_iter()
                .find_map(|(key, value)| (key == Wire::Text(field.clone())).then_some(value))
                .expect("the manifest gives this field a value"),
            (Payload::Field(_) | Payload::None, _) => Wire::Nil,
        };
        Ok(Prepared {
            input,
            encoded: argument.encode(),
        })
    }

    /// Reads what the zome function returned.
    pub fn read_output(&self, output: &ExternIO) -> Result<Value, ToolError> {
        let wire: Wire = output
            .decode()
            .map_err(|e| self.unreadable(&e.to_string()))?;
        self.output
            .decode(&wire, "output")
            .map_err(|problem| self.unreadable(&problem))
    }

    fn unreadable(&self, problem: &str) -> ToolError {
        ToolError::new(
            ErrorCode::DecodeError,
            format!("{} did not return its declared type: {problem}", self.name),
        )
        .with_hint("The tool's `output` in the manifest does not match the zome function.")
    }
}

/// Reads YAML. Duplicate and unknown keys are errors.
pub(crate) fn parse(text: &str) -> Result<Manifest, ToolError> {
    let bad = |e: yaml_serde::Error| ToolError::invalid_input(format!("invalid manifest: {e}"));
    // A typed map would keep the last of two equal keys and say nothing.
    yaml_serde::from_str::<yaml_serde::Value>(text).map_err(bad)?;
    yaml_serde::from_str(text).map_err(bad)
}

/// Checks everything, and reports every problem at once.
pub(crate) fn validate(manifest: &Manifest) -> Result<Vec<Tool>, ToolError> {
    let mut compiler = Compiler::new(&manifest.schemas);
    let mut problems = check_app(manifest);
    // Even the ones that no tool uses.
    for (name, raw) in &manifest.schemas {
        compiler.compile(raw, &format!("schemas.{name}"));
    }
    let mut tools: Vec<Tool> = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    if manifest.tools.is_empty() {
        problems.push("tools: list at least one".to_owned());
    }
    for raw in &manifest.tools {
        if names.contains(&raw.name.as_str()) {
            problems.push(format!("tools.{}: two tools have this name", raw.name));
        }
        names.push(&raw.name);
        tools.extend(tool(&manifest.app.name, raw, &mut compiler, &mut problems));
    }
    problems.append(&mut compiler.problems);
    if problems.is_empty() {
        return Ok(tools);
    }
    Err(
        ToolError::invalid_input(format!("invalid manifest: {}", problems.join("; ")))
            .with_context("problems", problems),
    )
}

fn check_app(manifest: &Manifest) -> Vec<String> {
    let mut problems = Vec::new();
    let mut check = |ok: bool, problem: String| {
        if !ok {
            problems.push(problem);
        }
    };
    let app = &manifest.app;
    check(
        manifest.api_version == API_VERSION,
        format!("apiVersion: expected `{API_VERSION}`"),
    );
    check(manifest.kind == KIND, format!("kind: expected `{KIND}`"));
    check(
        is_name(&app.name),
        "app.name: use lower-case letters, digits and `_`".to_owned(),
    );
    check(
        !RESERVED.contains(&app.name.as_str()),
        format!("app.name: `{}` is one of hctk's own names", app.name),
    );
    check(
        is_identifier(&app.role),
        "app.role: not a plain name".to_owned(),
    );
    let mut parts = app.holochain.split('.');
    let number = |part: Option<&str>| {
        part.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    };
    check(
        number(parts.next()) && number(parts.next()) && parts.next().is_none(),
        "app.holochain: expected a release line in quotes, such as \"0.7\"".to_owned(),
    );
    check(
        !app.dna_hashes.is_empty(),
        "app.dna_hashes: list at least one".to_owned(),
    );
    for hash in &app.dna_hashes {
        check(
            is_dna_hash(hash),
            format!("app.dna_hashes: `{hash}` is not a DNA hash with a valid checksum"),
        );
    }
    problems
}

fn tool(
    app: &str,
    raw: &RawTool,
    compiler: &mut Compiler<'_>,
    problems: &mut Vec<String>,
) -> Option<Tool> {
    let at = format!("tools.{}", raw.name);
    let known = problems.len();
    let mut problem = |text: &str| problems.push(format!("{at}: {text}"));
    let name = format!("{app}.{}", raw.name);
    if !is_name(&raw.name) {
        problem("a tool name is lower-case letters, digits and `_`");
    }
    if name.len() > MAX_NAME {
        problem(&format!("`{name}` is longer than {MAX_NAME} characters"));
    }
    if raw.description.trim().is_empty() {
        problem("needs a description");
    }
    for part in [&raw.zome, &raw.function] {
        if !is_identifier(part) {
            problem(&format!("`{part}` is not a plain name"));
        }
    }
    let writes = raw.effect == RawEffect::Write;
    match (writes, raw.approval) {
        (true, None) => problem("a write needs `approval: required`"),
        (false, Some(_)) => problem("a read cannot have `approval`"),
        _ => {}
    }
    if let Some(reason) = forbidden(&raw.zome, &raw.function, writes) {
        problem(&format!(
            "`{}.{}` is refused: {reason}",
            raw.zome, raw.function
        ));
    }
    let timeout = raw.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
    if !(1..=MAX_TIMEOUT_MS).contains(&timeout) {
        problem(&format!("timeout_ms must be 1 to {MAX_TIMEOUT_MS}"));
    }

    let input = match &raw.input {
        Some(raw) => compiler.compile(raw, &format!("{at}.input")),
        None => Some(Schema::empty()),
    };
    let output = compiler.compile(&raw.output, &format!("{at}.output"));
    let payload = match &raw.payload {
        RawPayload::Word(PayloadWord::Whole) => Payload::Whole,
        RawPayload::Word(PayloadWord::None) => Payload::None,
        RawPayload::Field(PayloadField { field }) => Payload::Field(field.clone()),
    };
    if let Some(input) = &input {
        match (input.fields(), &payload) {
            (None, _) => problem("`input` must be an object, because a tool's input is one"),
            (Some(fields), Payload::None) if !fields.is_empty() => {
                problem("`payload: none` would drop the input");
            }
            (Some(fields), Payload::Field(field)) => match fields.as_slice() {
                [(only, always)] if only == field => {
                    if !always {
                        problem(&format!("`{field}` is the payload, so it must be required"));
                    }
                }
                _ => problem(&format!(
                    "with `payload: {{ field: {field} }}`, `{field}` must be the only input"
                )),
            },
            _ => {}
        }
    }
    if problems.len() > known {
        return None;
    }
    Some(Tool {
        name,
        description: raw.description.trim().to_owned(),
        zome: raw.zome.clone(),
        function: raw.function.clone(),
        writes,
        timeout: Duration::from_millis(timeout),
        input: input?,
        payload,
        output: output?,
    })
}

fn is_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
