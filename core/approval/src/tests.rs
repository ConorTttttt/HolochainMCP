use super::*;
use hctk_ops::{Ctx, ErrorCode};
use hctk_profile::Profile;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tempfile::TempDir;

const ENCODED: &[u8] = b"payload";

fn cx(extra: &str) -> Ctx {
    let text = include_str!("../../../profiles/unyt-1.0.toml");
    let text = text.replace("[limits]", &format!("[limits]\n{extra}"));
    Ctx::new(Profile::parse(&text).unwrap())
}

fn store() -> (TempDir, Store) {
    let root = tempfile::tempdir().unwrap();
    let store = Store::at(&cx(""), root.path().join("state"));
    (root, store)
}

fn request() -> Request {
    Request {
        dna_hash: "dna".into(),
        agent: "agent".into(),
        tool: "notes.create_note".into(),
        zome: "notes".into(),
        function: "create_note".into(),
        payload: json!({ "title": "Hello" }),
        encoded: ENCODED.to_vec(),
        bundle: "/bundle".into(),
        bundle_sha256: sha256(b"bundle"),
    }
}

/// Changes a record on disk, as someone with an editor would.
fn edit(store: &Store, id: &str, change: impl Fn(&mut Value)) {
    let path = store.file(id, "json").unwrap();
    let mut record = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    change(&mut record);
    std::fs::write(&path, record.to_string()).unwrap();
}

fn code<T: std::fmt::Debug>(result: Result<T, hctk_ops::ToolError>) -> ErrorCode {
    result.unwrap_err().code
}

fn log(store: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(store.join("state/audit.jsonl")).unwrap();
    let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
    lines.collect()
}

#[test]
fn an_approval_works_once_and_leaves_a_trace() {
    let (root, store) = store();
    let made = store.create(request()).unwrap();
    assert_eq!(store.get(&made.id).unwrap(), made);
    let shown = store.review(&made.id).unwrap();
    let claim = store.claim(&shown, ENCODED).unwrap();
    assert_eq!(store.get(&made.id).unwrap().state, State::Executing);
    assert_eq!(
        code(store.claim(&shown, ENCODED)),
        ErrorCode::OutcomeUnknown
    );
    let done = claim.finish(State::Executed, json!("uhCkk")).unwrap();
    assert_eq!(store.get(&made.id).unwrap(), done);
    assert_eq!(
        code(store.claim(&shown, ENCODED)),
        ErrorCode::ApprovalRequired
    );
    assert_eq!(code(store.reject(&made.id)), ErrorCode::ApprovalRequired);

    // Putting the old record back does not bring the approval back.
    edit(&store, &made.id, |r| *r = json!(made));
    assert_eq!(
        code(store.claim(&shown, ENCODED)),
        ErrorCode::ApprovalRequired
    );

    let states: Vec<Value> = log(root.path())
        .iter()
        .map(|l| l["state"].clone())
        .collect();
    assert_eq!(states, ["pending", "executing", "executed"]);
    assert!(!json!(log(root.path())).to_string().contains("Hello"));
    for file in [
        "audit.jsonl".to_owned(),
        format!("approvals/{}.json", made.id),
    ] {
        let mode = root.path().join("state").join(&file).metadata().unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o600, "{file}");
    }
}

#[test]
fn any_change_ends_an_approval() {
    let (_root, store) = store();
    for field in [
        "environment",
        "profile",
        "dna_hash",
        "agent",
        "tool",
        "zome",
        "function",
        "bundle",
        "payload_sha256",
        "bundle_sha256",
        "created_at",
        "expires_at",
        "id",
    ] {
        let id = store.create(request()).unwrap().id;
        edit(&store, &id, |r| {
            r[field] = "2999-01-01T00:00:00.000Z".into()
        });
        let expected = match field {
            "environment" | "profile" => ErrorCode::EnvironmentMismatch,
            _ => ErrorCode::ApprovalDigestMismatch,
        };
        assert_eq!(code(store.review(&id)), expected, "{field}");
    }

    // The payload has its own digest, over the bytes that would be sent.
    let shown = store.create(request()).unwrap();
    assert_eq!(
        code(store.claim(&shown, b"other")),
        ErrorCode::ApprovalDigestMismatch
    );
    // Changed between the review and the passphrase.
    edit(&store, &shown.id, |r| {
        r["payload"]["title"] = "Other".into()
    });
    assert_eq!(
        code(store.claim(&shown, ENCODED)),
        ErrorCode::ApprovalDigestMismatch
    );
    // Neither refusal used it up.
    edit(&store, &shown.id, |r| *r = json!(shown));
    let _claim = store.claim(&shown, ENCODED).unwrap();
}

#[test]
fn an_expired_or_rejected_approval_is_over() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::at(&cx("approval_seconds = 1"), root.path().join("state"));
    let shown = store.create(request()).unwrap();
    let rejected = store.create(request()).unwrap();
    assert_eq!(store.reject(&rejected.id).unwrap().state, State::Rejected);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_eq!(store.get(&shown.id).unwrap().state, State::Expired);
    assert_eq!(
        code(store.claim(&shown, ENCODED)),
        ErrorCode::ApprovalExpired
    );
    assert_eq!(store.read(&shown.id).unwrap().state, State::Expired);
    assert_eq!(
        code(store.claim(&rejected, ENCODED)),
        ErrorCode::ApprovalRequired
    );
}

#[test]
fn ids_are_ordered_and_cannot_leave_the_directory() {
    let (_root, store) = store();
    assert!(store.list().unwrap().is_empty());
    let mut ids: Vec<String> = Vec::new();
    for _ in 0..3 {
        ids.push(store.create(request()).unwrap().id);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    ids.reverse();
    let listed: Vec<String> = store.list().unwrap().into_iter().map(|a| a.id).collect();
    assert_eq!(listed, ids);
    for bad in [
        "",
        "apr_",
        "../x",
        "apr_../../../../../../../etc/x",
        "apr_0123456789abcdefghjkmnpqrs",
    ] {
        assert_eq!(code(store.get(bad)), ErrorCode::InvalidInput, "{bad}");
    }
}
