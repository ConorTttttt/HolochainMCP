use crate::{check, register, Severity, Template};
use hctk_ops::{Ctx, ErrorCode, Registry};
use hctk_profile::Profile;
use serde_json::{json, Value};
use std::path::PathBuf;

const AGENT: &str = "uhCAktHkOcfbVNJAPGlL5ATeoyYIUsfoGt9B4z9jN6Z2pYvesBxlC";
const FIRST: &str = "uhCkkRiIkoTiKc0Kg-trjRBeW0X7Kl3CgW-J2QzCmWbtcUeIYzJUq";
const SECOND: &str = "uhCkk_2grdkNtdWcuaSZIBDBmThXJOM7ve3-vMOP5xo5HgohHrOIq";

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/agreements")
}

fn rules(name: &str) -> Vec<(Severity, &'static str)> {
    let template = Template::load(&fixtures(), name).unwrap();
    check(&template)
        .into_iter()
        .map(|f| (f.severity, f.rule))
        .collect()
}

#[test]
fn the_library_template_has_no_finding() {
    assert_eq!(rules("aggregate_payment"), []);
}

#[test]
fn a_template_that_adds_amounts_as_floats_fails() {
    let found = rules("float_amounts");
    assert!(
        found.contains(&(Severity::Error, "amounts.float")),
        "{found:?}"
    );
}

#[test]
fn an_undeclared_role_fails_in_both_places_that_name_one() {
    let template = Template::load(&fixtures(), "undeclared_role").unwrap();
    let findings = check(&template);
    let undeclared: Vec<_> = findings
        .iter()
        .filter(|f| f.rule == "roles.undeclared")
        .map(|f| (f.section, f.file.as_str()))
        .collect();
    assert_eq!(
        undeclared,
        [
            ("Roles", "agreements/agreement_rules_1.json"),
            ("Input Rules", "agreements/agreement_rules_1.json")
        ]
    );
    // The declared role now has nobody to fill it.
    assert!(findings.iter().any(|f| f.rule == "roles.unfilled"));
}

#[test]
fn locking_under_any_executor_fails() {
    let found = rules("locks_under_any");
    assert!(
        found.contains(&(Severity::Error, "executor.lock_needs_authorised")),
        "{found:?}"
    );
}

#[test]
fn a_name_is_one_directory_and_never_a_path() {
    for name in [
        "",
        "..",
        "../x",
        "a/b",
        "/etc",
        "aggregate_payment/",
        "a b",
        "a\0b",
    ] {
        let error = Template::load(&fixtures(), name).err().expect(name);
        assert_eq!(error.code, ErrorCode::InvalidInput, "{name}");
    }
    let error = Template::load(&fixtures(), "missing").err().unwrap();
    assert!(
        error.message.contains("no template named"),
        "{}",
        error.message
    );
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_directory_is_refused() {
    let dir = tempdir();
    let outside = tempdir();
    std::fs::write(outside.join("secret.json"), "{}").unwrap();
    let template = dir.join("t");
    std::fs::create_dir(&template).unwrap();
    for file in [
        "agreement_definition_input.json",
        "runtime_input_signature.json",
        "output_signature.json",
        "execution_code.rhai",
    ] {
        std::fs::write(template.join(file), "{}").unwrap();
    }
    std::fs::remove_file(template.join("output_signature.json")).unwrap();
    std::os::unix::fs::symlink(
        outside.join("secret.json"),
        template.join("output_signature.json"),
    )
    .unwrap();
    let error = Template::load(&dir, "t").err().unwrap();
    assert!(
        error.message.contains("outside the template"),
        "{}",
        error.message
    );
    // And a template that is itself a link to somewhere else.
    std::os::unix::fs::symlink(&template, outside.join("t")).unwrap();
    let error = Template::load(&outside, "t").err().unwrap();
    assert_eq!(error.code, ErrorCode::InvalidInput);
}

fn tempdir() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "hctk-kit-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn context() -> (Registry, Ctx) {
    let profile = include_str!("../../../profiles/unyt-1.0.toml");
    let mut registry = Registry::new();
    register(&mut registry, Some(fixtures())).unwrap();
    (registry, Ctx::new(Profile::parse(profile).unwrap()))
}

fn inputs(amounts: &[(&str, &str)]) -> Value {
    let links: Vec<Value> = amounts
        .iter()
        .map(|(amount, source)| {
            json!({ "data": { "amount": { "0": amount }, "source": source }, "link_hash": source })
        })
        .collect();
    json!({
        "template": "aggregate_payment",
        "consumed_inputs": { "spender_allocations": links },
        "inputs": { "receiver": { "data": AGENT } },
    })
}

#[tokio::test]
async fn aggregate_payment_returns_one_allocation_for_each_link_with_exact_amounts() {
    let (registry, cx) = context();
    let input = inputs(&[("100.5", FIRST), ("0.000001", SECOND)]);
    let answer = registry.call(&cx, "agreements.run", input).await.unwrap();
    let result = &answer["result"];
    assert_eq!(result["moves_funds"], false);
    assert_eq!(result["engine"], "rave_engine 0.16.0");
    // The amounts leave as the strings that went in: no float is on the way.
    assert_eq!(
        result["output"]["unyt_allocation"],
        json!([
            { "receiver": AGENT, "amounts": { "0": "100.5" }, "sources": [FIRST] },
            { "receiver": AGENT, "amounts": { "0": "0.000001" }, "sources": [SECOND] },
        ]),
        "{result}"
    );
}

#[tokio::test]
async fn a_run_refuses_inputs_that_break_the_schema_and_templates_that_fail_the_rules() {
    let (registry, cx) = context();
    let mut wrong = inputs(&[("1", FIRST)]);
    wrong["inputs"] = json!({});
    let error = registry
        .call(&cx, "agreements.run", wrong)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidInput);
    assert!(
        error.message.contains("runtime input schema"),
        "{}",
        error.message
    );

    let mut float = inputs(&[("1", FIRST)]);
    float["template"] = json!("float_amounts");
    let error = registry
        .call(&cx, "agreements.run", float)
        .await
        .unwrap_err();
    assert!(error.message.contains("amounts.float"), "{}", error.message);

    let mut path = inputs(&[("1", FIRST)]);
    path["template"] = json!("../aggregate_payment");
    let error = registry
        .call(&cx, "agreements.run", path)
        .await
        .unwrap_err();
    assert!(
        error.message.contains("not a template name"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn validate_reports_and_lists_name_the_templates() {
    let (registry, cx) = context();
    let list = registry
        .call(&cx, "agreements.list", json!({}))
        .await
        .unwrap();
    assert_eq!(
        list["result"]["templates"],
        json!([
            "aggregate_payment",
            "float_amounts",
            "locks_under_any",
            "undeclared_role"
        ])
    );
    let bad = registry
        .call(
            &cx,
            "agreements.validate",
            json!({ "template": "float_amounts" }),
        )
        .await
        .unwrap();
    assert_eq!(bad["result"]["valid"], false);
    assert_eq!(bad["result"]["findings"][0]["rule"], "amounts.float");
    assert_eq!(
        bad["result"]["findings"][0]["section"],
        "Rules for the Output"
    );
}

#[tokio::test]
async fn without_a_directory_each_call_says_so() {
    let mut registry = Registry::new();
    register(&mut registry, None).unwrap();
    let cx = context().1;
    let error = registry
        .call(&cx, "agreements.list", json!({}))
        .await
        .unwrap_err();
    assert!(
        error.message.contains("no directory of templates"),
        "{}",
        error.message
    );
}
