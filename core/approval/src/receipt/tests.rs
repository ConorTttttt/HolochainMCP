use super::*;
use crate::{Request, State};
use hctk_ops::Ctx;
use hctk_profile::Profile;
use serde_json::{json, Value};
use tempfile::TempDir;

fn key() -> SigningKey {
    SigningKey::from_bytes(&[5; 32])
}

/// A store with `count` used approvals, and their ids.
fn used(count: usize) -> (TempDir, Store, Vec<String>) {
    let root = tempfile::tempdir().unwrap();
    let text = include_str!("../../../../profiles/unyt-1.0.toml");
    let cx = Ctx::new(Profile::parse(text).unwrap());
    let store = Store::at(&cx, root.path().join("state"));
    let mut ids = Vec::new();
    for number in 0..count {
        let encoded = vec![number as u8];
        let made = store.create(Request {
            dna_hash: "dna".into(),
            agent: "agent".into(),
            tool: "notes.create_note".into(),
            zome: "notes".into(),
            function: "create_note".into(),
            payload: json!(number),
            encoded: encoded.clone(),
            bundle: "/bundle".into(),
            bundle_sha256: sha256(b"bundle"),
        });
        let made = made.unwrap();
        let receipts = store.open_receipts(key()).unwrap();
        let claim = store.claim(&made, &encoded, receipts).unwrap();
        claim.finish(State::Executed, json!(null)).unwrap();
        ids.push(made.id);
    }
    (root, store, ids)
}

fn lines(store: &Store) -> Vec<String> {
    let text = std::fs::read_to_string(store.receipts_file(&key().verifying_key())).unwrap();
    text.lines().map(str::to_owned).collect()
}

/// Puts these lines in place of the chain, and returns what reading it says.
fn with(store: &Store, lines: &[String]) -> Result<Chain, ToolError> {
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(store.receipts_file(&key().verifying_key()), text).unwrap();
    store.read_receipts(&key().verifying_key())
}

fn message(result: Result<Chain, ToolError>) -> String {
    let error = result.unwrap_err();
    assert_eq!(error.code, ErrorCode::ApprovalDigestMismatch);
    error.message
}

#[test]
fn receipts_form_a_chain_that_only_the_key_can_extend() {
    let (_root, store, ids) = used(3);
    let chain = store.read_receipts(&key().verifying_key()).unwrap();
    assert_eq!(chain.len(), 3);
    let found: Vec<&str> = chain.0.iter().map(|r| r.approval.as_str()).collect();
    assert_eq!(found, ids);
    assert_eq!(chain.0[0].previous_sha256, "0".repeat(64));
    assert_eq!(chain.last().unwrap().number, 3);
    let whole = lines(&store);
    assert_eq!(chain.0[2].previous_sha256, sha256(whole[1].as_bytes()));

    // Another key signs a perfect receipt, in the right place.
    let mut forged = chain.0[2].clone();
    forged.approval = format!("apr_{}", "0".repeat(26));
    let other = SigningKey::from_bytes(&[6; 32]);
    forged.signature = BASE64_STANDARD.encode(other.sign(&forged.message()).to_bytes());
    let error = with(&store, &[&whole[..2], &[forged.to_line()]].concat());
    assert!(message(error).contains("entry 3 (apr_000"));
}

#[test]
fn a_changed_moved_or_missing_receipt_is_named() {
    let (_root, store, ids) = used(4);
    let whole = lines(&store);
    let entry = |place: usize, id: &str| format!("entry {place} ({id})");

    // Any field of the second one.
    let fields: Value = serde_json::from_str(&whole[1]).unwrap();
    for field in fields.as_object().unwrap().keys() {
        let mut changed = fields.clone();
        changed[field] = match field.as_str() {
            "number" => json!(9),
            "approval" => json!(ids[3]),
            _ => json!("changed"),
        };
        let changed: Receipt = serde_json::from_value(changed).unwrap();
        let mut lines = whole.clone();
        lines[1] = changed.to_line();
        let named = if field == "approval" {
            &ids[3]
        } else {
            &ids[1]
        };
        let error = message(with(&store, &lines));
        assert!(
            error.contains(&format!("{} was changed", entry(2, named))),
            "{field}: {error}"
        );
    }
    // The same receipt, written another way.
    let mut lines = whole.clone();
    lines[1] = lines[1].replacen(':', ": ", 1);
    assert!(message(with(&store, &lines)).contains(&entry(2, &ids[1])));

    let mut lines = whole.clone();
    lines.swap(1, 2);
    let error = message(with(&store, &lines));
    assert!(error.contains(&entry(2, &ids[2])), "{error}");
    assert!(error.contains("is receipt 3"), "{error}");

    for missing in 0..3 {
        let mut lines = whole.clone();
        lines.remove(missing);
        let error = message(with(&store, &lines));
        assert!(
            error.contains(&entry(missing + 1, &ids[missing + 1])),
            "{error}"
        );
    }

    // Text that is no receipt, and one that was cut short, are named by their place.
    let mut lines = whole.clone();
    lines[2] = "\u{1b}[2K".to_owned();
    let error = message(with(&store, &lines));
    assert!(error.contains("entry 3 cannot be read"), "{error}");
    let path = store.receipts_file(&key().verifying_key());
    std::fs::write(&path, whole.join("\n")).unwrap();
    let error = message(store.read_receipts(&key().verifying_key()));
    assert!(error.contains(&entry(4, &ids[3])), "{error}");

    // The known limit: a chain that lost its end still fits together.
    assert_eq!(with(&store, &whole[..3]).unwrap().len(), 3);
}

#[test]
fn a_broken_chain_sends_nothing() {
    let (_root, store, _) = used(2);
    let mut lines = lines(&store);
    lines.remove(0);
    message(with(&store, &lines));
    let error = store.open_receipts(key()).err().unwrap();
    assert!(error.message.contains("entry 1"), "{error}");
}
