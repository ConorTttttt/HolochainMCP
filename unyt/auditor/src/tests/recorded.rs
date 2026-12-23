//! Audits real accounts, recorded from local Unyt networks by
//! `tests/e2e/tests/recordings.rs`, and the same accounts with one figure changed.

use crate::{audit, Finding, Kind};
use hctk_ledger::Book;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn recordings() -> Vec<(String, Value)> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/unyt");
    let list = |folder: &Path| -> Vec<PathBuf> {
        let entries = std::fs::read_dir(folder).unwrap();
        entries.map(|entry| entry.unwrap().path()).collect()
    };
    let scenarios = list(&folder).into_iter().filter(|path| path.is_dir());
    let files: BTreeSet<PathBuf> = scenarios.flat_map(|scenario| list(&scenario)).collect();
    let read = |path: PathBuf| {
        let name = path.strip_prefix(&folder).unwrap().display().to_string();
        let text = std::fs::read_to_string(path).unwrap();
        (name, serde_json::from_str(&text).unwrap())
    };
    files.into_iter().map(read).collect()
}

fn book(recording: &Value) -> Book {
    serde_json::from_value(recording.clone()).expect("still a recording")
}

/// Leaves the list of records, and takes away what they say.
fn without_raw(recording: &Value) -> Value {
    let mut recording = recording.clone();
    for record in recording["chain"]["records"].as_array_mut().unwrap() {
        record.as_object_mut().unwrap().remove("raw");
    }
    recording
}

/// The ledger that a transaction carries, if any.
fn ledger(tx: &mut Value) -> Option<&mut Value> {
    let details = tx["details"].as_object_mut()?.values_mut().next()?;
    if details.get("ledger").is_some_and(Value::is_object) {
        return details.get_mut("ledger");
    }
    details.get("proposed_balance").is_some().then_some(details)
}

/// Adds one to a figure, which may be absent and then counts as zero.
fn add_one(amounts: &mut Value, unit: &str) {
    let amount = amounts.get(unit).and_then(Value::as_str).unwrap_or("0");
    let amount: f64 = amount.parse().unwrap();
    amounts[unit] = json!(((amount + 1.0) * 1e6).round() / 1e6)
        .to_string()
        .into();
}

#[test]
fn no_untouched_recording_has_a_finding() {
    let mut types = BTreeSet::new();
    for (name, recording) in recordings() {
        for recording in [&recording, &without_raw(&recording)] {
            let report = audit(&book(recording));
            assert_eq!(report.findings, [], "{name}");
            assert_eq!(report.not_checked, Vec::<String>::new(), "{name}");
            assert_eq!(report.unread, [], "{name}");
            assert!(report.complete, "{name}");
        }
        for tx in recording["history"].as_array().unwrap() {
            types.insert(tx["tx_type"].as_str().unwrap().to_owned());
        }
    }
    let expected = [
        "Accept",
        "Commitment",
        "ParkedSpend",
        "Proposal",
        "RAVE",
        "Receipt",
        "Reclaim",
        "Reject",
    ];
    assert_eq!(types, expected.map(str::to_owned).into());
}

/// Every transaction in every recording, one figure at a time.
#[test]
fn each_changed_figure_is_reported_once() {
    let mut wrong = Vec::new();
    let mut tried = 0;
    for (name, recording) in recordings() {
        for index in 0..recording["history"].as_array().unwrap().len() {
            for (field, unit) in ["amount", "fee", "proposed_balance"]
                .into_iter()
                .flat_map(|field| [(field, "0"), (field, "1")])
            {
                for raw in [true, false] {
                    let mut changed = if raw {
                        recording.clone()
                    } else {
                        without_raw(&recording)
                    };
                    let tx = &mut changed["history"][index];
                    let id = tx["id"].as_str().unwrap().to_owned();
                    let kind = tx["tx_type"].clone();
                    let by_hand = !raw && name.starts_with("parked") && tx["fee"] == json!({});
                    if field == "proposed_balance" {
                        let Some(ledger) = ledger(tx) else { continue };
                        add_one(&mut ledger[field], unit);
                    } else {
                        add_one(&mut tx[field], unit);
                    }
                    tried += 1;
                    let found = audit(&book(&changed)).findings;
                    if !matches!(&found[..], [one] if says(one, &id, field, unit, raw, by_hand)) {
                        let found: Vec<&String> = found.iter().map(|f| &f.message).collect();
                        wrong.push(format!(
                            "{name}, {kind} {index}, {field} of {unit}, raw {raw}: {found:#?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {tried}:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

fn says(finding: &Finding, id: &str, field: &str, unit: &str, raw: bool, by_hand: bool) -> bool {
    // The lane was never named, so the unit itself is the mistake.
    if finding.kind == Kind::UnknownUnit {
        return unit == "1" && finding.unit == unit && finding.field == field;
    }
    let kind = match field {
        // The signed record is there to compare with, whatever the sums say.
        _ if finding.kind == Kind::RecordDiffers => raw,
        "amount" if finding.kind == Kind::BrokenBalance => {
            // A fee that was paid by hand costs no fee itself. Without the signed record,
            // nothing tells which of the amount and the ledger is wrong.
            let same = finding.field == "balance" && finding.unit == unit;
            return same && by_hand && finding.transaction.as_deref() == Some(id);
        }
        "amount" => finding.kind == Kind::WrongAmount,
        "fee" => finding.kind == Kind::WrongFee,
        _ => finding.kind == Kind::BrokenBalance,
    };
    let same = finding.field == field && finding.unit == unit;
    kind && same && finding.transaction.as_deref() == Some(id)
}
