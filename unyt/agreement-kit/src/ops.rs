//! `agreements.list`, `agreements.validate` and `agreements.run`.

use crate::rules::{check, Finding, Severity};
use crate::template::Template;
use async_trait::async_trait;
use hctk_ops::{Ctx, Effect, ErrorCode, OpMeta, Operation, Registry, ToolError};
use hctk_unyt_types::{schema, PresetVariables, RhaiEngine};
use holo_hash::{ActionHashB64, AgentPubKeyB64};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Adds the three operations. `root` holds one directory for each template, in the
/// layout of Unyt's `smart_agreement_library`. Without one, each call says so, which
/// lets the command line list these operations before it knows the directory.
pub fn register(registry: &mut Registry, root: Option<PathBuf>) -> Result<(), ToolError> {
    let root = Arc::new(root);
    registry.register(List(root.clone()))?;
    registry.register(Validate(root.clone()))?;
    registry.register(Run(root))
}

/// The directory of templates, which whoever starts the program chooses.
fn root(root: &Option<PathBuf>) -> Result<&PathBuf, ToolError> {
    let root = root.as_ref().ok_or_else(|| {
        ToolError::invalid_input("no directory of templates was given")
            .with_hint("Start the program with `--templates <DIR>`.")
    })?;
    if root.is_dir() {
        Ok(root)
    } else {
        Err(ToolError::invalid_input(format!(
            "{} is not a directory of templates",
            root.display()
        )))
    }
}

struct List(Arc<Option<PathBuf>>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Nothing {}

#[derive(Serialize, JsonSchema)]
struct ListOut {
    templates: Vec<String>,
}

#[async_trait]
impl Operation for List {
    type In = Nothing;
    type Out = ListOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "agreements.list",
            "List the Smart Agreement templates that this server can check and run.",
            Effect::ReadLocal,
            Duration::from_secs(10),
        );
        META
    }

    async fn run(&self, _: &Ctx, _: Nothing) -> Result<ListOut, ToolError> {
        Ok(ListOut {
            templates: Template::list(root(&self.0)?)?,
        })
    }
}

struct Validate(Arc<Option<PathBuf>>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ValidateIn {
    /// A name from `agreements.list`
    template: String,
}

#[derive(Serialize, JsonSchema)]
struct ValidateOut {
    template: String,
    /// `true` if there is no error. Warnings do not count.
    valid: bool,
    errors: usize,
    warnings: usize,
    findings: Vec<Finding>,
    /// What these checks cannot show
    not_checked: Vec<&'static str>,
}

const NOT_CHECKED: [&str; 3] = [
    "that the code keeps every amount exact: only the usual ways of losing it are looked for",
    "that the code does what its author meant: run it with `agreements.run`",
    "templates that call host functions, such as `get_data_blob`, which need a network",
];

#[async_trait]
impl Operation for Validate {
    type In = ValidateIn;
    type Out = ValidateOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "agreements.validate",
            "Check a Smart Agreement template against Unyt's authoring rules. Each finding names \
             its section of the rules. Schemas are checked by the same engine that the network uses.",
            Effect::ReadLocal,
            Duration::from_secs(30),
        );
        META
    }

    async fn run(&self, _: &Ctx, input: ValidateIn) -> Result<ValidateOut, ToolError> {
        let template = Template::load(root(&self.0)?, &input.template)?;
        let findings = check(&template);
        let count = |severity| findings.iter().filter(|f| f.severity == severity).count();
        let (errors, warnings) = (count(Severity::Error), count(Severity::Warning));
        Ok(ValidateOut {
            template: template.name,
            valid: errors == 0,
            errors,
            warnings,
            findings,
            not_checked: NOT_CHECKED.to_vec(),
        })
    }
}

struct Run(Arc<Option<PathBuf>>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunIn {
    /// A name from `agreements.list`
    template: String,
    /// What the code reads as `consumed_inputs`. Each input is `{ "data": ... }`, or a list
    /// of those for an aggregate template, and may hold `link_hash`. Amounts are strings.
    #[serde(default)]
    consumed_inputs: Map<String, Value>,
    /// What the code reads as `inputs`, each as `{ "data": ... }`
    #[serde(default)]
    inputs: Map<String, Value>,
    /// What the network tells the code about the run. Needed only if the code reads
    /// `ea_id`, `executor_pub_key` or `executed_timestamp`.
    execution: Option<ExecutionIn>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExecutionIn {
    /// The agreement's hash, beginning `uhCkk`
    agreement: String,
    /// The key of the agent who runs it, beginning `uhCAk`
    executor: String,
    /// When it runs, such as `2026-01-31T12:00:00Z`
    time: String,
}

impl ExecutionIn {
    fn preset(&self) -> Result<PresetVariables, ToolError> {
        let bad = |name: &str| ToolError::invalid_input(format!("`execution.{name}` is not valid"));
        Ok(PresetVariables {
            ea_id: ActionHashB64::from_b64_str(&self.agreement)
                .map_err(|_| bad("agreement"))?
                .into(),
            executor: AgentPubKeyB64::from_b64_str(&self.executor)
                .map_err(|_| bad("executor"))?
                .into(),
            executed_timestamp: self.time.parse().map_err(|_| bad("time"))?,
        })
    }
}

#[derive(Serialize, JsonSchema)]
struct RunOut {
    template: String,
    /// The engine that ran it, as the profile pins it
    engine: String,
    /// What the code returned, in the form that the network records
    output: Value,
    rejected_links: Value,
    redacted_links: Value,
    /// Nothing is sent or recorded. This ran on this computer only.
    moves_funds: bool,
    checked: Vec<&'static str>,
}

#[async_trait]
impl Operation for Run {
    type In = RunIn;
    type Out = RunOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "agreements.run",
            "Run a Smart Agreement template on inputs you give, with the engine that the network \
             uses. Nothing is sent or recorded. Returns the output that an execution would record.",
            Effect::ReadLocal,
            Duration::from_secs(60),
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: RunIn) -> Result<RunOut, ToolError> {
        let template = Template::load(root(&self.0)?, &input.template)?;
        let errors: Vec<String> = check(&template)
            .into_iter()
            .filter(|f| f.severity == Severity::Error)
            .map(|f| format!("{} [{}]: {}", f.file, f.rule, f.message))
            .collect();
        if !errors.is_empty() {
            return Err(ToolError::invalid_input(format!(
                "{} does not pass `agreements.validate`: {}",
                template.name,
                errors.join("; ")
            )));
        }
        let given = json!({ "consumed_inputs": input.consumed_inputs, "inputs": input.inputs });
        if let Err(mismatch) = schema::validate_rave_inputs(&template.runtime, &given) {
            return Err(ToolError::invalid_input(format!(
                "the inputs do not match the runtime input schema at {}: {}",
                mismatch.path().join("."),
                mismatch.reason()
            )));
        }
        let preset = input
            .execution
            .as_ref()
            .map(ExecutionIn::preset)
            .transpose()?;
        let code = msgpack_string(&template.code);
        let ran = tokio::task::spawn_blocking({
            let given = given.clone();
            move || {
                RhaiEngine::new()
                    .execute(&given, code, preset)
                    .map_err(|e| e.to_string())
            }
        })
        .await
        .map_err(|_| {
            ToolError::new(ErrorCode::InvalidInput, "the template made the engine fail")
        })?;
        let ran = ran.map_err(|e| {
            ToolError::new(ErrorCode::InvalidInput, format!("the template failed: {e}"))
        })?;
        let decode = |e: serde_json::Error| {
            ToolError::new(
                ErrorCode::DecodeError,
                format!("cannot read the output: {e}"),
            )
        };
        let output = serde_json::to_value(&ran.output).map_err(decode)?;
        if let Err(mismatch) = schema::validate_json_schema(&template.output, &output) {
            return Err(ToolError::invalid_input(format!(
                "the output does not match the output schema at {}: {}",
                mismatch.path().join("."),
                mismatch.reason()
            )));
        }
        Ok(RunOut {
            template: template.name,
            engine: format!("rave_engine {}", cx.profile.profile.rave_engine),
            output,
            rejected_links: serde_json::to_value(&ran.rejected_links).map_err(decode)?,
            redacted_links: serde_json::to_value(&ran.redacted_links).map_err(decode)?,
            moves_funds: false,
            checked: vec![
                "template passes the rule checks, with no error",
                "inputs against the runtime input schema",
                "output against the output schema",
            ],
        })
    }
}

/// The engine takes its code as a MessagePack string, as Unyt stores it.
fn msgpack_string(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() + 5);
    match bytes.len() {
        n if n < 32 => out.push(0xa0 | n as u8),
        n if n <= u8::MAX as usize => out.extend([0xd9, n as u8]),
        n if n <= u16::MAX as usize => {
            out.push(0xda);
            out.extend((n as u16).to_be_bytes());
        }
        n => {
            out.push(0xdb);
            out.extend((n as u32).to_be_bytes());
        }
    }
    out.extend(bytes);
    out
}

#[cfg(test)]
mod tests {
    use super::msgpack_string;

    #[test]
    fn strings_are_encoded_as_message_pack_does() {
        assert_eq!(msgpack_string(""), [0xa0]);
        assert_eq!(msgpack_string("ab"), [0xa2, b'a', b'b']);
        let long = "x".repeat(40);
        assert_eq!(&msgpack_string(&long)[..2], [0xd9, 40]);
        let longer = "x".repeat(300);
        assert_eq!(&msgpack_string(&longer)[..3], [0xda, 1, 44]);
        let longest = "x".repeat(70_000);
        assert_eq!(&msgpack_string(&longest)[..5], [0xdb, 0, 1, 17, 112]);
    }
}
