//! Edits the recorded exchange in `fixtures/unyt`, one rule at a time.

mod recorded;
mod synthetic;

use crate::{audit, Kind, Report};
use hctk_ledger::Book;
use serde_json::{json, Value};

const PAYER_PAID: &str = "/details/Commitment/ledger";

fn recorded() -> Value {
    serde_json::from_str(include_str!("../../../fixtures/unyt/untouched.json")).unwrap()
}

fn audited(book: Value) -> Report {
    audit(&serde_json::from_value::<Book>(book).expect("still a recording"))
}

fn kinds(report: &Report) -> Vec<Kind> {
    report.findings.iter().map(|finding| finding.kind).collect()
}

fn by_type<'a>(book: &'a mut Value, name: &str) -> &'a mut Value {
    let history = book["history"].as_array_mut().unwrap();
    history.iter_mut().find(|tx| tx["tx_type"] == name).unwrap()
}

/// The terms of the only fee.
fn terms(book: &mut Value) -> &mut Value {
    let definitions = book["definitions"]["global"].as_object_mut().unwrap();
    let definition = definitions.values_mut().next().unwrap();
    &mut definition["system_rave_agreements"]["compute_transaction_fee"]["unit_fees"][0]
}

/// Sets the fee and every ledger as if the commitment had charged this much.
fn charge(book: &mut Value, fee: &str, balance: &str) {
    let owed = if fee == "0" {
        json!({})
    } else {
        json!({ "0": fee })
    };
    by_type(book, "Commitment")["fee"] = owed.clone();
    let commitment = by_type(book, "Commitment").pointer_mut(PAYER_PAID).unwrap();
    commitment["balance"]["0"] = json!(balance);
    commitment["fees_owed"] = owed.clone();
    let receipt = &mut by_type(book, "Receipt")["details"]["Receipt"]["ledger"];
    receipt["balance"]["0"] = json!(balance);
    receipt["fees_owed"] = owed.clone();
    book["ledger"]["balance"]["0"] = json!(balance);
    book["ledger"]["fees_owed"] = owed;
}

#[test]
fn an_untouched_recording_has_no_findings() {
    let report = audited(recorded());
    assert_eq!(report.findings, []);
    // It is in format 1, so nobody can tell whether a record is missing from it.
    assert_eq!(report.not_checked.len(), 1);
    assert!(report.not_checked[0].contains("format 1"));
    assert!(report.complete && report.transactions_checked >= 2);
}

#[test]
fn a_wrong_fee_is_reported_once_even_if_the_ledgers_agree_with_it() {
    let mut book = recorded();
    charge(&mut book, "0.2", "-10.2");
    let report = audited(book);
    assert_eq!(kinds(&report), [Kind::WrongFee]);
    assert_eq!(report.findings[0].expected.as_deref(), Some("0.1"));
}

#[test]
fn those_who_pay_no_fee_are_allowed_for() {
    let payer = recorded()["agent"].clone();
    let exempt = |book: &mut Value| terms(book)["exempt_agents"] = json!([payer]);
    let collector = |book: &mut Value| {
        let collectors = book["definitions"]["collectors"].as_object_mut().unwrap();
        *collectors.values_mut().next().unwrap() = payer.clone();
    };
    let recovery = |book: &mut Value| {
        let definitions = book["definitions"]["global"].as_object_mut().unwrap();
        let definition = definitions.values_mut().next().unwrap();
        let terms = &definition["system_rave_agreements"]["compute_transaction_fee"];
        let agreement = terms["agreement"].clone();
        definition["unit_recovery"] = json!({ "agent": payer, "agreement": agreement });
    };
    let changes: [&dyn Fn(&mut Value); 3] = [&exempt, &collector, &recovery];
    for change in changes {
        let mut charged = recorded();
        change(&mut charged);
        assert_eq!(kinds(&audited(charged)), [Kind::WrongFee]);
        let mut free = recorded();
        change(&mut free);
        charge(&mut free, "0", "-10");
        assert_eq!(audited(free).findings, []);
    }
}

#[test]
fn a_fee_rounds_up_and_stops_at_its_cap() {
    let mut capped = recorded();
    terms(&mut capped)["fee_cap"] = json!("0.05");
    charge(&mut capped, "0.05", "-10.05");
    assert_eq!(audited(capped).findings, []);

    // A third of a percent of 10 is 0.0333…, which rounds away from zero.
    let mut rounded = recorded();
    let percent = &mut terms(&mut rounded)["spender_pay_percent"];
    assert_eq!(*percent, json!({ "numerator": 1, "denominator": 100 }));
    *percent = json!({ "numerator": 1, "denominator": 300 });
    charge(&mut rounded, "0.033334", "-10.033334");
    assert_eq!(audited(rounded).findings, []);
}

#[test]
fn the_current_ledger_must_be_the_last_one() {
    let mut book = recorded();
    book["ledger"]["balance"]["0"] = json!("1000");
    let report = audited(book);
    assert_eq!(kinds(&report), [Kind::BrokenBalance]);
    assert_eq!(report.findings[0].transaction, None);
}

#[test]
fn a_unit_from_a_lane_that_was_not_named_is_reported() {
    let mut book = recorded();
    let commitment = &mut by_type(&mut book, "Commitment")["details"]["Commitment"];
    commitment["lane_definitions"] = json!([]);
    let report = audited(book);
    assert_eq!(kinds(&report), [Kind::UnknownUnit]);
    assert_eq!(report.findings[0].unit, "1");
}

#[test]
fn what_cannot_be_checked_is_said() {
    let mut book = recorded();
    book["definitions"]["global"] = json!({});
    book["definitions"]["collectors"] = json!({});
    let report = audited(book);
    assert_eq!(report.findings, []);
    let notes = report.not_checked.join("\n");
    assert!(
        notes.contains("the fee of") && notes.contains("units of"),
        "{notes}"
    );

    // An account that moved from an earlier network opens with a balance.
    let mut moved = recorded();
    charge(&mut moved, "0.1", "89.9");
    let report = audited(moved);
    assert_eq!(report.findings, []);
    assert!(report.not_checked[0].contains("the opening balance"));

    let mut part = recorded();
    part["complete"] = json!(false);
    let report = audited(part);
    assert_eq!(report.findings, []);
    assert!(report.not_checked[0].contains("older"));
}

#[test]
fn paying_the_fees_owed_moves_only_them() {
    let mut book = recorded();
    let agreement = {
        let definitions = book["definitions"]["global"].as_object().unwrap();
        let definition = definitions.values().next().unwrap();
        definition["system_rave_agreements"]["compute_transaction_fee"]["agreement"].clone()
    };
    let (receipt, global) = {
        let receipt = by_type(&mut book, "Receipt").clone();
        let commitment = &by_type(&mut book, "Commitment")["details"]["Commitment"];
        (receipt, commitment["global_definition"].clone())
    };
    let mut paid = receipt.clone();
    paid["tx_type"] = json!("ParkedSpend");
    paid["amount"] = json!({ "0": "0.1" });
    paid["history"] = json!([]);
    paid["timestamp"] = json!(receipt["timestamp"].as_i64().unwrap() + 1);
    let spend = |agreement: &Value, balance: &str, owed: Value| {
        json!({ "ParkedSpend": {
            "is_parked_spend_credit": true, "ea_id": agreement, "smart_agreement_title": "",
            "spender": receipt["creator"], "executor": receipt["creator"], "ct_role_id": "",
            "role_display_name": "", "global_definition": global, "lane_definitions": [],
            "new_balance": { "0": balance, "1": "5" }, "fees_owed": owed,
            "proposed_balance": {}, "attached_payload": null,
        }})
    };
    let with = |mut tx: Value, details: Value| {
        let mut book = book.clone();
        let ledger = &details["ParkedSpend"];
        book["ledger"]["balance"] = ledger["new_balance"].clone();
        book["ledger"]["fees_owed"] = ledger["fees_owed"].clone();
        tx["details"] = details;
        book["history"].as_array_mut().unwrap().insert(0, tx);
        audited(book)
    };
    let report = with(paid.clone(), spend(&agreement, "-10.1", json!({})));
    assert_eq!(report.findings, []);

    // Paid by hand, it leaves the balance, and the fee is still owed. That is how Unyt
    // does it; see `parked_spend_and_run/alice.json`.
    let report = with(
        paid.clone(),
        spend(&agreement, "-10.2", json!({ "0": "0.1" })),
    );
    assert_eq!(report.findings, []);
    // Both at once is neither.
    let report = with(paid.clone(), spend(&agreement, "-10.2", json!({})));
    assert_eq!(kinds(&report), [Kind::BrokenBalance]);
    // Unyt never collects a part.
    let mut part = paid.clone();
    part["amount"] = json!({ "0": "0.04" });
    let report = with(part, spend(&agreement, "-10.1", json!({ "0": "0.06" })));
    assert_ne!(report.findings, []);

    // The same amount to any other agreement leaves the balance, and costs a fee.
    let mut other = paid;
    other["fee"] = json!({ "0": "0.001" });
    let report = with(other, spend(&global, "-10.201", json!({ "0": "0.101" })));
    assert_eq!(report.findings, []);
}
