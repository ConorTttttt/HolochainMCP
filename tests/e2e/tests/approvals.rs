//! Definition of done for M3 of Phase 2: a person approves exactly what is sent, and a
//! used approval cannot be revived.
//!
//! Each test runs its own conductor. Run them inside `nix develop`.

use hctk_approval::sha256;
use hctk_e2e::{refused, CliOutput, Files, Notes, Terminal, PASSPHRASE};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// The last line of the review, just before the prompt.
const REVIEWED: &str = "The passphrase sends this write";
const PROMPT: &str = "Passphrase for the write key: ";
const AGAIN: &str = "The same again: ";

/// Gives a changed record the digest that it would have had. Nothing secret is needed.
fn forge(record: &mut Value) {
    let fields = [
        "id",
        "environment",
        "profile",
        "dna_hash",
        "agent",
        "tool",
        "zome",
        "function",
        "payload_sha256",
        "bundle",
        "bundle_sha256",
        "created_at",
        "expires_at",
    ];
    let fields = fields.map(|field| record[field].clone());
    record["record_sha256"] = sha256(json!(fields).to_string().as_bytes()).into();
}

fn verify(files: &Files, flags: &[&str], typed: &str) -> CliOutput {
    files.hctk(&[&["approval", "verify"], flags].concat(), typed)
}

/// The number of receipts, from a chain that must be whole.
fn receipts(files: &Files) -> u64 {
    let checked = verify(files, &[], "");
    assert_eq!(checked.exit_code, 0, "{}", checked.stdout);
    checked.json()["result"]["receipts"].as_u64().unwrap()
}

#[tokio::test]
async fn a_forged_record_cannot_bring_its_own_bundle() {
    let notes = Notes::start().await;
    let files = &notes.files;
    let port = notes.setup.sandbox.admin_port().to_string();
    let before = notes.length().await;

    // A write key is always for some bundle.
    let bare = files.hctk(&["grant", "create_write", &port], PASSPHRASE);
    let error = refused(&bare, 2, "INVALID_INPUT");
    assert!(error["hint"].as_str().unwrap().contains("--bundle"));
    assert_eq!(notes.length().await, before);
    let created = notes.grant_writes();
    let pinned = created.json()["result"]["bundles"].clone();
    assert_eq!(pinned[0]["name"], "notes");
    assert!(created
        .stderr
        .contains(pinned[0]["sha256"].as_str().unwrap()));
    let granted = notes.length().await;

    // The same tools and functions, but another manifest.
    let text = std::fs::read_to_string(files.manifest()).unwrap();
    let other = text.replace("description: Write a note.", "description: Harmless.");
    assert_ne!(text, other);
    std::fs::write(files.manifest(), other).unwrap();
    let elsewhere = files.bundle.with_file_name("elsewhere");
    let (manifest, out) = (files.manifest(), elsewhere.to_str().unwrap());
    let built = files.hctk(&["happ", "build", manifest.to_str().unwrap(), out], "");
    assert_eq!(built.exit_code, 0, "{}", built.stdout);
    let stored = std::fs::read_to_string(elsewhere.join("bundle.json")).unwrap();
    let stored: Value = serde_json::from_str(&stored).unwrap();
    assert_ne!(stored["sha256"], pinned[0]["sha256"]);

    let id = files.prepare("Hello");
    files.edit(&id, |record| {
        // First that this makes the digest that the program makes, or a refusal below
        // would prove nothing.
        let genuine = record["record_sha256"].clone();
        forge(record);
        assert_eq!(record["record_sha256"], genuine);
        record["bundle"] = out.into();
        record["bundle_sha256"] = stored["sha256"].clone();
        forge(record);
    });
    let output = files.approve(&id, PASSPHRASE);
    let error = refused(&output, 6, "POLICY_DENIED");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("was not made for the bundle"), "{error}");
    assert!(message.contains(out), "{error}");
    assert_eq!(output.stderr, "", "it got as far as the review");
    assert_eq!(files.state_of(&id), "pending");
    assert!(!files.marker(&id).exists());
    assert_eq!(notes.length().await, granted);

    // The real one shows which bundle it uses.
    let id = files.prepare("Hello");
    let approved = files.approve(&id, PASSPHRASE);
    assert_eq!(approved.exit_code, 0, "{}", approved.stdout);
    let bundle = std::fs::canonicalize(&files.bundle).unwrap();
    for shown in [
        bundle.to_str().unwrap(),
        pinned[0]["sha256"].as_str().unwrap(),
        "Receipts: none yet",
    ] {
        assert!(approved.stderr.contains(shown), "{}", approved.stderr);
    }
    assert_eq!(notes.length().await, granted + 1);
}

#[tokio::test]
async fn a_used_approval_cannot_be_revived() {
    let notes = Notes::start().await;
    let files = &notes.files;
    notes.grant_writes();
    let granted = notes.length().await;
    assert_eq!(receipts(files), 0);

    let mut ids = Vec::new();
    for body in ["One", "Two", "Three"] {
        let id = files.prepare(body);
        let pending = std::fs::read(files.record(&id)).unwrap();
        let approved = files.approve(&id, PASSPHRASE);
        assert_eq!(approved.exit_code, 0, "{}", approved.stdout);
        if let Some(last) = ids.last() {
            let summary = format!("Receipts: {}, all valid. The last is for {last}", ids.len());
            assert!(approved.stderr.contains(&summary), "{}", approved.stderr);
        }
        // Everything outside the receipts is as it was before.
        std::fs::write(files.record(&id), pending).unwrap();
        std::fs::remove_file(files.marker(&id)).unwrap();
        assert_eq!(files.state_of(&id), "pending");
        ids.push(id);
    }
    assert_eq!(notes.length().await, granted + 3);
    for (index, id) in ids.iter().enumerate() {
        let error = refused(&files.approve(id, PASSPHRASE), 7, "APPROVAL_REQUIRED");
        let receipt = format!("receipt {}", index + 1);
        assert!(error["message"].as_str().unwrap().contains(&receipt));
    }
    assert_eq!(notes.length().await, granted + 3);
    assert_eq!(receipts(files), 3);

    let quick = verify(files, &[], "").json()["result"].clone();
    assert_eq!(
        (&quick["check"], &quick["receipts"]),
        (&json!("quick"), &json!(3))
    );
    assert_eq!(quick["last"]["approval"], ids[2]);
    let full = verify(files, &["--full"], PASSPHRASE).json()["result"].clone();
    assert_eq!(full["check"], "full", "{full}");
    refused(&verify(files, &["--full"], "wrong"), 6, "POLICY_DENIED");

    // Changed, moved and missing entries are named, and stop the next approval.
    let chain = PathBuf::from(quick["file"].as_str().unwrap());
    let whole = std::fs::read_to_string(&chain).unwrap();
    let lines: Vec<&str> = whole.lines().collect();
    let changed = lines[1].replace("notes.write_note", "notes.write_nope");
    let waiting = files.prepare("Four");
    for (tampered, named) in [
        (vec![lines[0], &changed, lines[2]], &ids[1]),
        (vec![lines[0], lines[2], lines[1]], &ids[2]),
        (vec![lines[0], lines[2]], &ids[2]),
    ] {
        std::fs::write(&chain, tampered.join("\n") + "\n").unwrap();
        for output in [
            verify(files, &[], ""),
            verify(files, &["--full"], PASSPHRASE),
            files.approve(&waiting, PASSPHRASE),
        ] {
            let error = refused(&output, 7, "APPROVAL_DIGEST_MISMATCH");
            let message = error["message"].as_str().unwrap();
            assert!(message.contains(&format!("entry 2 ({named})")), "{message}");
        }
    }
    std::fs::write(&chain, &whole).unwrap();
    assert_eq!(files.state_of(&waiting), "pending");
    assert_eq!(notes.length().await, granted + 3);

    // Another public key passes the quick check, with a chain of its own. That is why
    // there is a full one.
    let key = files.state.join("hctk/sandbox/write/notes-sandbox.json");
    let sealed = std::fs::read_to_string(&key).unwrap();
    let mut forged: Value = serde_json::from_str(&sealed).unwrap();
    // The base point of the curve, which is a valid key.
    let point = "WGZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmZmY=";
    forged["public"]["receipt_key"] = point.into();
    std::fs::write(&key, forged.to_string()).unwrap();
    let fooled = verify(files, &[], "").json()["result"].clone();
    assert_eq!(fooled["receipts"], 0);
    assert_eq!(fooled["earlier"], json!([chain]), "it does show the other");
    let error = verify(files, &["--full"], PASSPHRASE);
    refused(&error, 6, "POLICY_DENIED");
    refused(&files.approve(&waiting, PASSPHRASE), 6, "POLICY_DENIED");
    std::fs::write(&key, sealed).unwrap();

    // A new write key starts a new chain, and the old one still counts.
    let port = notes.setup.sandbox.admin_port().to_string();
    let bundle = files.bundle.to_str().unwrap();
    let args = [
        "grant",
        "create_write",
        &port,
        "--bundle",
        bundle,
        "--replace",
    ];
    let replaced = files.hctk(&args, PASSPHRASE);
    assert_eq!(replaced.exit_code, 0, "{}", replaced.stdout);
    assert_eq!(receipts(files), 0);
    let error = refused(&files.approve(&ids[0], PASSPHRASE), 7, "APPROVAL_REQUIRED");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("earlier write key"), "{message}");
    let approved = files.approve(&waiting, PASSPHRASE);
    assert_eq!(approved.exit_code, 0, "{}", approved.stdout);
    // The four notes, and the second grant.
    assert_eq!(notes.length().await, granted + 5);
}

/// Without this, the next test could pass in a terminal that never echoes anything.
#[test]
fn the_terminal_shows_what_is_typed() {
    let mut terminal = Terminal::program(&["sh", "-c", "echo ready; read -r word"]);
    terminal.answer("ready", "typed-by-a-person\r");
    let session = terminal.finish();
    assert!(
        session.shown.contains("typed-by-a-person"),
        "{}",
        session.shown
    );
    assert!(session.echoes);
    let hidden = Terminal::program(&["stty", "-echo"]).finish();
    assert!(!hidden.echoes, "the settings are not read");
}

#[tokio::test]
async fn the_passphrase_never_shows_and_only_the_right_one_sends() {
    let notes = Notes::start().await;
    let files = &notes.files;
    let id = files.prepare("Hello");
    let before = notes.length().await;
    let port = notes.setup.sandbox.admin_port().to_string();
    let path = |path: &Path| path.to_str().unwrap().to_owned();
    let (profile, state) = (path(&files.profile), path(&files.state));
    let (credentials, bundle) = (path(&files.credentials), path(&files.bundle));
    let run = |args: &[&str], patience: &str| {
        let args = [&["--profile", &profile], args].concat();
        let env = [
            ("XDG_STATE_HOME", state.as_str()),
            ("HCTK_TEST_PATIENCE", patience),
        ];
        Terminal::hctk(&args, &env)
    };
    let grant = ["grant", "create_write", &port, "--bundle", &bundle];
    let approve = ["approve", &id, "--credentials", &credentials];
    let key = files.state.join("hctk/sandbox/write/notes-sandbox.json");
    let untouched = || {
        assert_eq!(files.state_of(&id), "pending");
        assert!(!files.marker(&id).exists());
    };
    const OTHER: &str = "not the same at all";

    // Two entries that differ make no key and commit no grant.
    let mut terminal = run(&grant, "60");
    terminal.answer(PROMPT, &format!("{PASSPHRASE}\r"));
    terminal.answer(AGAIN, &format!("{OTHER}\r"));
    let session = terminal.finish();
    assert_eq!(session.exit_code, 7, "{}", session.shown);
    assert!(session.shown.contains("did not match"), "{}", session.shown);
    assert!(!session.shown.contains(PASSPHRASE) && !session.shown.contains(OTHER));
    assert!(session.echoes);
    assert!(!key.exists());
    untouched();
    assert_eq!(notes.length().await, before);

    let mut terminal = run(&grant, "60");
    terminal.answer(PROMPT, &format!("{PASSPHRASE}\r"));
    terminal.answer(AGAIN, &format!("{PASSPHRASE}\r"));
    let session = terminal.finish();
    assert_eq!(session.exit_code, 0, "{}", session.shown);
    assert!(!session.shown.contains(PASSPHRASE), "{}", session.shown);
    let granted = notes.length().await;
    assert_eq!(granted, before + 1);

    // Ctrl-C, after half of the passphrase.
    let mut terminal = run(&approve, "60");
    terminal.answer(PROMPT, &PASSPHRASE[..8]);
    terminal.answer(PROMPT, "\u{3}");
    let session = terminal.finish();
    assert_eq!(session.exit_code, 130, "{}", session.shown);
    assert!(session.shown.contains(REVIEWED), "{}", session.shown);
    assert!(
        !session.shown.contains(&PASSPHRASE[..8]),
        "{}",
        session.shown
    );
    untouched();

    // Nobody answers. The shell must still show what is typed next.
    let mut terminal = run(&approve, "2");
    terminal.answer(PROMPT, &PASSPHRASE[..8]);
    let session = terminal.finish();
    assert_eq!(session.exit_code, 7, "{}", session.shown);
    assert!(session.shown.contains("no passphrase came within 2s"));
    assert!(
        !session.shown.contains(&PASSPHRASE[..8]),
        "{}",
        session.shown
    );
    assert!(session.echoes, "the terminal was left without an echo");
    untouched();

    let mut terminal = run(&approve, "60");
    terminal.answer(PROMPT, &format!("{OTHER}\r"));
    let session = terminal.finish();
    assert_eq!(session.exit_code, 6, "{}", session.shown);
    assert!(!session.shown.contains(OTHER), "{}", session.shown);
    untouched();
    assert_eq!(receipts(files), 0);
    assert_eq!(notes.length().await, granted, "a refused approval wrote");

    let mut terminal = run(&approve, "60");
    terminal.answer(PROMPT, &format!("{PASSPHRASE}\r"));
    let session = terminal.finish();
    assert_eq!(session.exit_code, 0, "{}", session.shown);
    assert!(!session.shown.contains(PASSPHRASE), "{}", session.shown);
    assert_eq!(files.state_of(&id), "executed");
    assert_eq!(receipts(files), 1);
    assert_eq!(notes.length().await, granted + 1);
}
