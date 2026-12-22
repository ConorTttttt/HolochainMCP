use super::*;
use async_trait::async_trait;
use hctk_ops::{Effect, OpMeta};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// Returns its input.
struct Echo(OpMeta);

#[async_trait]
impl DynOperation for Echo {
    fn meta(&self) -> &OpMeta {
        &self.0
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "required": ["to", "amount"],
            "properties": {
                "amount": { "type": "integer" },
                "to": { "type": "string" },
                "dry_run": { "type": ["boolean", "null"] },
                "tags": { "type": "array", "items": { "type": "string" } },
                "extra": { "type": "object" },
                "profile": { "type": "string" },
            },
        })
    }
    fn output_schema(&self) -> Value {
        json!({ "type": "object" })
    }
    async fn call(&self, _: &Ctx, input: Value) -> Result<Value, ToolError> {
        Ok(input)
    }
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for name in ["pay.draft", "pay.deep.echo"] {
        let meta = OpMeta::new(name, "Echo.", Effect::Draft, Duration::from_secs(1));
        registry.register_dyn(Arc::new(Echo(meta))).unwrap();
    }
    registry
}

fn input(args: &[&str]) -> Result<Value, clap::Error> {
    let registry = registry();
    let command = add_commands(Command::new("t"), &registry);
    let matches = command.try_get_matches_from([&["t"], args].concat())?;
    Ok(selected(&registry, None, &matches).unwrap().1)
}

#[test]
fn one_group_has_short_names_and_room_for_more_flags() {
    let registry = registry();
    let command = add_group(Command::new("t"), &registry, "pay", &["dry-run"]);
    let args = ["t", "draft", "bob", "5", "--input-dry-run"];
    let matches = command.try_get_matches_from(args).unwrap();
    let (op, input) = selected(&registry, Some("pay"), &matches).unwrap();
    assert_eq!(op.meta().name, "pay.draft");
    assert_eq!(input, json!({ "to": "bob", "amount": 5, "dry_run": true }));
}

#[test]
fn text_from_others_cannot_control_the_terminal() {
    let envelope = json!({ "result": { "note": "a\u{1b}[31mb\u{202e}", "two": "c\r\nd\u{9b}" } });
    let text = render::human(&envelope);
    assert!(text.contains("a\\u{1b}[31mb\\u{202e}"), "{text}");
    assert!(!text.chars().any(|c| c.is_control() && c != '\n'), "{text}");
}

#[test]
fn the_generated_command_is_valid() {
    add_commands(Command::new("t"), &registry()).debug_assert();
}

#[test]
fn arguments_become_typed_json() {
    assert_eq!(
        input(&["pay", "draft", "bob", "-5"]).unwrap(),
        json!({ "to": "bob", "amount": -5 })
    );
    let all = [
        "pay",
        "deep",
        "echo",
        "9007199254740993",
        "18446744073709551615",
        "--dry-run",
        "--tags",
        "a",
        "--tags",
        "b",
        "--extra",
        "{\"k\":1}",
        "--input-profile",
        "p",
    ];
    // `to` stays text although it looks like a number, and the integer is exact.
    assert_eq!(
        input(&all).unwrap(),
        json!({
            "to": "9007199254740993",
            "amount": 18446744073709551615u64,
            "dry_run": true,
            "tags": ["a", "b"],
            "extra": { "k": 1 },
            "profile": "p",
        })
    );
    assert_eq!(
        input(&["pay", "draft", "--input-json", "{\"x\":1}"]).unwrap(),
        json!({ "x": 1 })
    );
}

#[test]
fn bad_arguments_use_the_invalid_input_exit_code() {
    for args in [
        &["pay", "draft", "bob"][..],
        &["pay", "draft", "bob", "1.5"],
        &["pay", "draft", "bob", "1", "--input-json", "{}"],
        &["pay", "nope"],
    ] {
        let error = input(args).unwrap_err();
        assert_eq!(error.exit_code(), 2, "{args:?}");
    }
}

#[test]
fn errors_print_the_same_object_as_mcp() {
    let error = ToolError::invalid_input("bad").with_hint("do this");
    let outcome = failure(&error, true);
    assert_eq!(outcome.exit_code, 2);
    assert_eq!(
        serde_json::from_str::<Value>(&outcome.stdout).unwrap(),
        error.to_json()
    );
    let outcome = failure(&error, false);
    assert_eq!(outcome.stdout, "");
    assert_eq!(
        outcome.stderr,
        "error: bad (INVALID_INPUT)\nhint: do this\n"
    );
}

#[test]
fn text_output_is_readable() {
    let envelope = json!({
        "environment": "sandbox",
        "profile": "p",
        "result": { "items": [{ "doc": "a\n\nb", "line": 3 }], "none": null },
    });
    assert_eq!(
        render::human(&envelope),
        "[sandbox · p]\nitems:\n  -\n    doc:\n      a\n\n      b\n    line: 3\n"
    );
}
