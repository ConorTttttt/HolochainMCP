//! Turns a registry into command-line subcommands.
//!
//! `docs.lookup` becomes `docs lookup`. Required inputs are positional, in the
//! order that the operation declares them. Optional inputs are flags.

mod render;

pub use render::visible;

use clap::{Arg, ArgAction, ArgMatches, Command};
use hctk_ops::{Ctx, DynOperation, Registry, ToolError};
use serde_json::{Map, Number, Value};

const WHOLE_INPUT: &str = "input-json";
const JSON: &str = "json";
/// Flags that a program adds itself. An input with one of these names gets an
/// `input-` prefix.
const RESERVED: [&str; 6] = [WHOLE_INPUT, JSON, "help", "index", "profile", "version"];

/// What to print and the exit code to end with.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: u8,
}

/// Adds a subcommand for each operation, and the `--json` flag.
pub fn add_commands(command: Command, registry: &Registry) -> Command {
    let mut command = with_json(command);
    for op in registry.iter() {
        let name = op.meta().name.to_string();
        let parts: Vec<&str> = name.split('.').collect();
        command = insert(command, &parts, op.as_ref(), &[]);
    }
    command
}

/// Like [`add_commands`], for the operations of one group, without the group's name.
///
/// `reserved` holds the flags that the program adds, beyond the usual ones.
pub fn add_group(command: Command, registry: &Registry, group: &str, reserved: &[&str]) -> Command {
    let mut command = with_json(command);
    for op in registry.iter() {
        let name = op.meta().name.to_string();
        if let Some(name) = name.strip_prefix(group).and_then(|n| n.strip_prefix('.')) {
            command = command.subcommand(leaf(name, op.as_ref(), reserved));
        }
    }
    command
}

fn with_json(command: Command) -> Command {
    command
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(
            Arg::new(JSON)
                .long(JSON)
                .global(true)
                .action(ArgAction::SetTrue)
                .help("Print the result, or the error, as one JSON object"),
        )
}

fn insert(command: Command, parts: &[&str], op: &dyn DynOperation, reserved: &[&str]) -> Command {
    let [part, rest @ ..] = parts else {
        return command;
    };
    let existing = command.find_subcommand(part).is_some();
    if rest.is_empty() {
        return command.subcommand(leaf(part, op, reserved));
    }
    if existing {
        return command.mut_subcommand(*part, |child| insert(child, rest, op, reserved));
    }
    let group = Command::new(part.to_string())
        .about(format!("The {part} operations"))
        .subcommand_required(true)
        .arg_required_else_help(true);
    command.subcommand(insert(group, rest, op, reserved))
}

fn leaf(name: &str, op: &dyn DynOperation, reserved: &[&str]) -> Command {
    let schema = op.input_schema();
    let mut command = Command::new(name.to_owned())
        .about(op.meta().summary.to_string())
        .arg(
            Arg::new(WHOLE_INPUT)
                .long(WHOLE_INPUT)
                .value_name("JSON")
                .value_parser(parse_json)
                .help("Pass the whole input as one JSON object"),
        );
    for field in fields(&schema) {
        command = command.arg(field.arg(reserved));
    }
    command
}

/// One top-level input, as far as the command line needs to know it.
struct Field<'a> {
    name: &'a str,
    schema: &'a Value,
    required: bool,
}

/// Required fields first, in declared order, then the rest by name.
fn fields(schema: &Value) -> Vec<Field<'_>> {
    let Some(properties) = schema["properties"].as_object() else {
        return Vec::new();
    };
    let required: Vec<&str> = schema["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let field = |name: &str, required: bool| {
        let (name, schema) = properties.get_key_value(name)?;
        Some(Field {
            name,
            schema,
            required,
        })
    };
    let mut optional: Vec<&str> = properties
        .keys()
        .map(String::as_str)
        .filter(|name| !required.contains(name))
        .collect();
    // Sorted here, because `serde_json` keeps the declared order instead if any crate
    // in the build turns that feature on.
    optional.sort_unstable();
    let optional = optional.into_iter().filter_map(|name| field(name, false));
    required
        .iter()
        .filter_map(|name| field(name, true))
        .chain(optional)
        .collect()
}

impl Field<'_> {
    /// The JSON type, ignoring `null`, which only marks an optional input.
    fn kind(&self) -> &str {
        match &self.schema["type"] {
            Value::String(kind) => kind,
            Value::Array(kinds) => kinds
                .iter()
                .filter_map(Value::as_str)
                .find(|kind| *kind != "null")
                .unwrap_or_default(),
            _ => "",
        }
    }

    fn id(&self) -> String {
        format!("field:{}", self.name)
    }

    fn arg(&self, reserved: &[&str]) -> Arg {
        let mut help = self.schema["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if let Some(default) = self.schema.get("default").filter(|value| !value.is_null()) {
            help.push_str(&format!(" [default: {default}]"));
        }
        let mut arg = Arg::new(self.id())
            .help(help.trim().to_owned())
            .value_name(self.name.to_uppercase())
            .conflicts_with(WHOLE_INPUT);
        if self.required {
            arg = arg.required_unless_present(WHOLE_INPUT);
        } else {
            let mut flag = self.name.replace('_', "-");
            if RESERVED.contains(&flag.as_str()) || reserved.contains(&flag.as_str()) {
                flag.insert_str(0, "input-");
            }
            arg = arg.long(flag);
        }
        match self.kind() {
            "string" => arg.value_parser(|text: &str| Ok::<_, String>(Value::from(text))),
            "integer" => arg.value_parser(parse_integer).allow_negative_numbers(true),
            "boolean" if !self.required => arg
                .num_args(0..=1)
                .require_equals(true)
                .default_missing_value("true")
                .value_parser(parse_json),
            "array" if self.schema["items"]["type"] == "string" => arg
                .action(ArgAction::Append)
                .value_parser(|text: &str| Ok::<_, String>(Value::from(text))),
            _ => arg.value_parser(parse_json).allow_negative_numbers(true),
        }
    }

    fn value(&self, matches: &ArgMatches) -> Option<Value> {
        let mut values = matches.get_many::<Value>(&self.id())?.cloned();
        if self.kind() == "array" && self.schema["items"]["type"] == "string" {
            return Some(values.collect());
        }
        values.next()
    }
}

fn parse_json(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))
}

fn parse_integer(text: &str) -> Result<Value, String> {
    text.parse::<Number>()
        .ok()
        .filter(|number| !number.is_f64())
        .map(Value::Number)
        .ok_or_else(|| "expected a whole number".to_owned())
}

/// Finds the operation that the arguments chose, and its input.
fn selected<'a>(
    registry: &'a Registry,
    group: Option<&str>,
    mut matches: &ArgMatches,
) -> Option<(&'a dyn DynOperation, Value)> {
    let mut parts: Vec<&str> = group.into_iter().collect();
    while let Some((name, child)) = matches.subcommand() {
        parts.push(name);
        matches = child;
    }
    let op = registry.get(&parts.join("."))?.as_ref();
    if let Some(input) = matches.get_one::<Value>(WHOLE_INPUT) {
        return Some((op, input.clone()));
    }
    let schema = op.input_schema();
    let input: Map<String, Value> = fields(&schema)
        .iter()
        .filter_map(|field| Some((field.name.to_owned(), field.value(matches)?)))
        .collect();
    Some((op, Value::Object(input)))
}

/// Runs the chosen operation.
pub async fn run(registry: &Registry, cx: &Ctx, matches: &ArgMatches) -> Outcome {
    run_selected(registry, cx, matches, None, matches.get_flag(JSON)).await
}

/// Runs the operation chosen from commands that [`add_group`] made.
pub async fn run_group(
    registry: &Registry,
    cx: &Ctx,
    matches: &ArgMatches,
    group: &str,
    json: bool,
) -> Outcome {
    run_selected(registry, cx, matches, Some(group), json).await
}

async fn run_selected(
    registry: &Registry,
    cx: &Ctx,
    matches: &ArgMatches,
    group: Option<&str>,
    json: bool,
) -> Outcome {
    let Some((op, input)) = selected(registry, group, matches) else {
        return failure(&ToolError::invalid_input("no such command"), json);
    };
    match registry.call(cx, &op.meta().name, input).await {
        Ok(value) if json => Outcome {
            stdout: format!("{value}\n"),
            stderr: String::new(),
            exit_code: 0,
        },
        Ok(value) => Outcome {
            stdout: render::human(&value),
            stderr: String::new(),
            exit_code: 0,
        },
        Err(error) => failure(&error, json),
    }
}

/// Reports an error: as JSON on standard output, or as text on standard error.
pub fn failure(error: &ToolError, json: bool) -> Outcome {
    let (stdout, stderr) = if json {
        (format!("{}\n", error.to_json()), String::new())
    } else {
        // A message can quote a file that somebody else wrote.
        let shown = |text: &str| text.lines().map(visible).collect::<Vec<_>>().join("\n");
        let mut text = format!("error: {} ({})\n", shown(&error.message), error.code);
        if let Some(hint) = &error.hint {
            text.push_str(&format!("hint: {}\n", shown(hint)));
        }
        (String::new(), text)
    };
    Outcome {
        stdout,
        stderr,
        exit_code: error.exit_code(),
    }
}

#[cfg(test)]
mod tests;
