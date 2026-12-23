//! Made-up agreements, one rule at a time. `tests/e2e/tests/agreement_links.rs` does the
//! same with real ones.

use super::*;
use serde_json::json;

const ME: &str = "uhCAktHkOcfbVNJAPGlL5ATeoyYIUsfoGt9B4z9jN6Z2pYvesBxlC";
const ID: &str = "uhCkkp2noIic3fywIvGEEe9u5a1jT0l4MYZKckIlkwhySDsfXSpaY";

fn version(edit: impl FnOnce(&mut Value)) -> SmartAgreementExt {
    let provided =
        |name: &str, role: &str| json!({ "name": name, "instruction": { "ProvidedBy": role } });
    let role = |id: &str| {
        json!({
            "ct_role_id": id, "display_name": id, "description": "",
            "qualification": { "Any": null },
        })
    };
    let mut version = json!({
        "id": ID, "author": ME, "fulfilled": false, "title": "A test", "version": "0.0.0",
        "code_template_id": ID,
        "input_rules": [
            provided("payer_allocations", "payer"),
            provided("receiver", "payer"),
            provided("return_address", "payer"),
            provided("count", "payer"),
            provided("share", "payer"),
            provided("asker_allocations_invoice", "asker"),
            { "name": "rate", "instruction": { "ExecutorProvided": null } },
        ],
        "roles": [role("payer"), role("asker"), role("teller"), role("executor")],
        "executor_rules": { "Any": null },
        "published_at": 1, "tags": [{ "Public": "escrow" }], "permissions": { "Default": null },
    });
    edit(&mut version);
    serde_json::from_value(version).unwrap()
}

fn agreement(versions: Vec<SmartAgreementExt>) -> Agreement {
    let role = |id: &str, kind: Value| json!({ "const": { "id": id, "parked_link_type": kind } });
    let template = json!({
        "id": ID, "author": ME, "version": "0.0.0", "title": "A test",
        "execution_engine": "Rhai", "execution_code": [],
        "agreement_definition_input": { "type": "object", "properties": { "expected_roles": {
            "type": "array",
            "items": [
                role("payer", json!("ParkedSpendCredit")),
                role("asker", json!({ "ParkedData": true })),
                role("teller", json!({ "ParkedData": false })),
            ],
        }}, "required": ["expected_roles"] },
        "runtime_input_signature": { "type": "object", "properties": {
            "consumed_inputs": { "properties": {
                "count": { "type": "integer" },
                "share": { "type": "array", "items": { "type": "number" } },
            }},
            "inputs": { "properties": {} },
        }},
        "output_signature": {}, "one_time_run": false, "aggregate_execution": true,
        "tags": [], "published_at": 1, "permissions": { "Default": null },
    });
    Agreement {
        versions,
        listed: true,
        template: serde_json::from_value(template).unwrap(),
        has_run: false,
    }
}

fn asked(
    agreement: &Agreement,
    action: Action,
    role: &str,
    has_amount: bool,
    inputs: Value,
) -> Result<(), String> {
    let me = AgentPubKeyB64::from_b64_str(ME).unwrap();
    let inputs = inputs.as_object().unwrap();
    let asked = Asked {
        action,
        role,
        has_amount,
        inputs,
        agent: &me,
    };
    check(agreement, &asked)
}

fn paid(agreement: &Agreement) -> Result<(), String> {
    asked(agreement, Action::AgreementPay, "payer", true, json!({}))
}

#[test]
fn only_a_public_agreement_that_can_still_run_is_linked() {
    paid(&agreement(vec![version(|_| {})])).unwrap();
    paid(&agreement(vec![version(|v| v["tags"] = json!([]))])).unwrap();
    for (field, value, expected) in [
        ("permissions", json!({ "Lane": null }), "a lane agreement"),
        (
            "permissions",
            json!({ "Global": null }),
            "a system agreement",
        ),
        (
            "tags",
            json!([{ "Public": "a" }, { "Lane": "x" }]),
            "a lane agreement",
        ),
        ("tags", json!([{ "System": "fee" }]), "a system agreement"),
        (
            "tags",
            json!([{ "Public": "example" }]),
            "an example agreement",
        ),
    ] {
        let refused = agreement(vec![version(|v| v[field] = value.clone())]);
        let reason = paid(&refused).unwrap_err();
        assert!(reason.contains(expected), "{field} {value}: {reason}");
    }
    let mut ran = agreement(vec![version(|_| {})]);
    ran.has_run = true;
    assert!(paid(&ran).unwrap_err().contains("already ran"));
}

#[test]
fn an_older_version_counts_for_its_permissions_and_not_for_its_tags() {
    let older = |edit: fn(&mut Value)| agreement(vec![version(|_| {}), version(edit)]);
    paid(&older(|v| v["tags"] = json!([{ "Public": "example" }]))).unwrap();
    let reason = paid(&older(|v| v["permissions"] = json!({ "Lane": null }))).unwrap_err();
    assert!(reason.contains("a lane agreement"), "{reason}");
}

#[test]
fn a_role_must_exist_and_suit_the_link_and_the_person() {
    let agreement = agreement(vec![version(|v| {
        v["roles"][2]["qualification"] = json!({ "Authorized": [] });
    })]);
    use Action::{AgreementPay as Pay, AgreementRequest as Request};
    asked(&agreement, Request, "asker", true, json!({})).unwrap();
    for (action, role, amount, expected) in [
        (Pay, "executor", true, "never names the role"),
        (Pay, "nobody", true, "payer, asker"),
        (Pay, "asker", true, "does not pay"),
        (Request, "payer", false, "agreement_pay"),
        (Request, "teller", false, "not one of those"),
    ] {
        let reason = asked(&agreement, action, role, amount, json!({})).unwrap_err();
        assert!(reason.contains(expected), "{role}: {reason}");
    }
    // Without its own invoice input, a request has nowhere to keep an amount.
    let open = self::agreement(vec![version(|_| {})]);
    asked(&open, Request, "teller", false, json!({})).unwrap();
    let reason = asked(&open, Request, "teller", true, json!({})).unwrap_err();
    assert!(reason.contains("teller_allocations_invoice"), "{reason}");
}

#[test]
fn an_input_must_be_one_that_the_role_fills_in() {
    let agreement = agreement(vec![version(|_| {})]);
    let fill = |inputs| asked(&agreement, Action::AgreementPay, "payer", true, inputs);
    fill(json!({ "receiver": ME, "count": 3, "share": 0.5 })).unwrap();
    for (inputs, expected) in [
        (json!({ "return_address": ME }), "payer's own choice"),
        (json!({ "payer_allocations": 1 }), "not an input"),
        (json!({ "rate": 1 }), "not an input"),
        (json!({ "asker_allocations_invoice": 1 }), "not an input"),
        (json!({ "count": 1.5 }), "`integer`"),
        (json!({ "count": "3" }), "`integer`"),
        (json!({ "share": [1] }), "`number`"),
    ] {
        let reason = fill(inputs.clone()).unwrap_err();
        assert!(reason.contains(expected), "{inputs}: {reason}");
    }
}
