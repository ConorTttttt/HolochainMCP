//! Definition of done for tool 5, as far as it runs without the Unyt desktop app: the
//! draft through both programs, and the profile's limits. Opening a link in Unyt Dev is
//! in `docs/smoke-test.md`.

use hctk_e2e::*;
use serde_json::{json, Value};
use std::path::PathBuf;

const NET: &str = "uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw";
const AGENT: &str = "uhCAktHkOcfbVNJAPGlL5ATeoyYIUsfoGt9B4z9jN6Z2pYvesBxlC";

fn recording() -> String {
    root()
        .join("fixtures/unyt/untouched.json")
        .display()
        .to_string()
}

/// The shipped profile with `[limits]` replaced.
fn profile(limits: &str) -> PathBuf {
    let text = std::fs::read_to_string(root().join("profiles/unyt-1.0.toml")).unwrap();
    let start = text.find("[limits]").unwrap();
    let path = std::env::temp_dir().join(format!(
        "hctk-tool5-{}-{}.toml",
        std::process::id(),
        limits.len()
    ));
    std::fs::write(&path, format!("{}[limits]\n{limits}\n", &text[..start])).unwrap();
    path
}

/// Runs a draft through both programs, checks they agree, and returns the answer.
fn draft(profile: &str, input: Value) -> Result<Value, Value> {
    let args = ["--profile", profile, "--recording", &recording()].map(str::to_owned);
    let text = input.to_string();
    let mut cli_args = vec!["unyt", "payment", "draft", "--input-json", &text, "--json"];
    cli_args.extend(args.iter().map(String::as_str));
    let cli = hctk(&cli_args, &[]);
    let mut server = vec!["unyt"];
    server.extend(args.iter().map(String::as_str));
    let mut mcp = McpClient::connect_to(&server, &[]);
    let answer = mcp.call("unyt_payment_draft", input);
    assert!(mcp.close(), "the server did not stop cleanly");
    let value = match &answer {
        Ok(value) | Err(value) => value,
    };
    assert_eq!(cli.json(), *value);
    assert_eq!(cli.exit_code == 0, answer.is_ok(), "{}", cli.stderr);
    answer
}

fn pay(amount: &str) -> Value {
    json!({
        "kind": "pay",
        "to": AGENT,
        "amounts": [{ "unit": "ZF", "amount": amount }],
        "memo": "Order 1042",
        "network": NET,
    })
}

#[test]
fn a_draft_is_a_link_that_moves_nothing() {
    let answer = draft("unyt-1.0", pay("25.5")).unwrap();
    let result = &answer["result"];
    assert_eq!(answer["environment"], "sandbox");
    assert_eq!(result["moves_funds"], false);
    assert_eq!(
        result["link"],
        format!("unyt-app-dev://{NET}/pay?to={AGENT}&amount=25.5%20ZF&memo=Order%201042")
    );
    assert_eq!(result["source"], "recording");
}

#[test]
fn bad_amounts_and_units_are_refused() {
    for (amount, unit, expected) in [
        ("1.0000001", "ZF", "decimal places"),
        ("0", "ZF", "above zero"),
        ("1e3", "ZF", "above zero"),
        ("1", "HF", "no unit"),
    ] {
        let mut input = pay(amount);
        input["amounts"][0]["unit"] = json!(unit);
        let error = draft("unyt-1.0", input).unwrap_err();
        assert_eq!(error["code"], "INVALID_INPUT", "{error}");
        assert!(
            error["message"].as_str().unwrap().contains(expected),
            "{error}"
        );
    }
}

#[test]
fn the_profile_limits_stop_a_draft_early() {
    let limited = profile(&format!(
        "allow_drafts = true\npayees = [\"{AGENT}\"]\nmax_per_draft = {{ ZF = \"50\" }}"
    ));
    let limited = limited.to_str().unwrap();
    draft(limited, pay("50")).unwrap();
    let over = draft(limited, pay("50.000001")).unwrap_err();
    assert_eq!(over["code"], "POLICY_DENIED", "{over}");

    let mut stranger = pay("1");
    stranger["to"] = json!(AGENT.replace("uhCAkt", "uhCAkX"));
    let denied = draft(limited, stranger).unwrap_err();
    assert!(
        denied["message"].as_str().unwrap().contains("payees"),
        "{denied}"
    );

    let mut other_unit = pay("1");
    other_unit["amounts"][0]["unit"] = json!("SVC");
    let denied = draft(limited, other_unit).unwrap_err();
    assert!(
        denied["message"]
            .as_str()
            .unwrap()
            .contains("does not list"),
        "{denied}"
    );

    let off = profile("allow_drafts = false");
    let refused = draft(off.to_str().unwrap(), pay("1")).unwrap_err();
    assert_eq!(refused["code"], "POLICY_DENIED", "{refused}");
}
