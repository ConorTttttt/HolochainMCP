//! Definition of done for tool 4: a hApp's own tools, from YAML alone.
//!
//! Each sandbox test runs its own conductor. Run them inside `nix develop`.

use base64::prelude::{Engine, BASE64_STANDARD};
use hctk_e2e::{
    assert_hides_secrets, hctk_mcp, hctk_typing, root, CliOutput, LoneAgent, McpClient, Setup, ZOME,
};
use holo_hash::{ActionHash, AgentPubKey, DnaHash};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PASSPHRASE: &str = "only for the sandbox";

/// The files of one bundle, in a directory that goes with the sandbox.
struct Files {
    state: PathBuf,
    profile: PathBuf,
    credentials: PathBuf,
    bundle: PathBuf,
}

impl Files {
    /// Copies a manifest and its profile from `fixtures/manifests`.
    fn new(directory: &Path, name: &str) -> Self {
        let from = root().join("fixtures/manifests");
        std::fs::create_dir_all(directory.join("state")).unwrap();
        for extension in ["toml", "yaml"] {
            let file = format!("{name}.{extension}");
            std::fs::copy(from.join(&file), directory.join(&file)).unwrap();
        }
        Self {
            state: directory.join("state"),
            profile: directory.join(format!("{name}.toml")),
            credentials: directory.join("credentials/read.json"),
            bundle: directory.join("dist"),
        }
    }

    fn manifest(&self) -> PathBuf {
        self.profile.with_extension("yaml")
    }

    /// Runs `hctk` with this profile and its own state directory.
    fn hctk(&self, args: &[&str], typed: &str) -> CliOutput {
        let profile = ["--profile", self.profile.to_str().unwrap(), "--json"];
        let env = [("XDG_STATE_HOME", self.state.to_str().unwrap())];
        hctk_typing(&[&profile[..], args].concat(), &env, typed)
    }

    fn with_credentials(&self, args: &[&str], typed: &str) -> CliOutput {
        let credentials = ["--credentials", self.credentials.to_str().unwrap()];
        self.hctk(&[args, &credentials].concat(), typed)
    }

    /// Puts a DNA hash in the manifest, and builds the bundle.
    fn build(&self, dna_hash: &str) -> Value {
        let text = std::fs::read_to_string(self.manifest()).unwrap();
        std::fs::write(self.manifest(), text.replace("DNA_HASH", dna_hash)).unwrap();
        let (manifest, out) = (self.manifest(), self.bundle.clone());
        let args = [manifest.to_str().unwrap(), out.to_str().unwrap()];
        let checked = self.hctk(&["happ", "check", args[0]], "");
        assert_eq!(checked.exit_code, 0, "{}", checked.stdout);
        assert_eq!(checked.json()["result"]["not_granted"], json!([]));
        let built = self.hctk(&["happ", "build", args[0], args[1]], "");
        assert_eq!(built.exit_code, 0, "{}", built.stdout);
        built.json()["result"].clone()
    }

    fn server_args(&self) -> [&str; 7] {
        [
            "happ",
            "--bundle",
            self.bundle.to_str().unwrap(),
            "--profile",
            self.profile.to_str().unwrap(),
            "--credentials",
            self.credentials.to_str().unwrap(),
        ]
    }

    fn server(&self) -> McpClient {
        let env = [("XDG_STATE_HOME", self.state.to_str().unwrap())];
        McpClient::connect_to(&self.server_args(), &env)
    }

    fn call(&self, tool: &str, input: &Value) -> CliOutput {
        let bundle = self.bundle.to_str().unwrap();
        let input = input.to_string();
        self.with_credentials(&["happ", "call", bundle, tool, "--input-json", &input], "")
    }

    /// Runs a tool through both programs and returns their one answer. The two approvals
    /// of a write tool differ in what makes each unique, and in nothing else.
    fn both(&self, mcp: &mut McpClient, tool: &str, input: Value) -> Result<Value, Value> {
        let over_cli = self.call(tool.split_once('_').unwrap().1, &input);
        let over_mcp = mcp.call(tool, input);
        let alike = |value: &Value| {
            let mut value = value.clone();
            if let Some(id) = value["result"]["approval_id"].as_str().map(str::to_owned) {
                value["result"]["expires_at"] = Value::Null;
                value = serde_json::from_str(&value.to_string().replace(&id, "ID")).unwrap();
            }
            value
        };
        let value = match &over_mcp {
            Ok(value) | Err(value) => value,
        };
        assert_eq!(alike(&over_cli.json()), alike(value), "{tool}");
        assert_eq!(over_cli.exit_code == 0, over_mcp.is_ok(), "{tool}");
        over_mcp
    }

    fn record(&self, id: &str) -> PathBuf {
        let records = self.state.join("hctk/sandbox/approvals");
        records.join(format!("{id}.json"))
    }

    /// Changes an approval on disk, as someone with an editor would.
    fn edit(&self, id: &str, change: impl Fn(&mut Value)) {
        let path = self.record(id);
        let mut record = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        change(&mut record);
        std::fs::write(&path, record.to_string()).unwrap();
    }

    fn approve(&self, id: &str, passphrase: &str) -> CliOutput {
        self.with_credentials(&["approve", id], &format!("{passphrase}\n"))
    }
}

/// The fixture hApp with both of its keys, and its bundle.
struct Notes {
    setup: Setup,
    files: Files,
}

impl Notes {
    async fn start() -> Self {
        let mut setup = Setup::start().await;
        let files = Files::new(&setup.sandbox.path().join("tool4"), "fixture");
        setup.profile = files.profile.clone();
        setup.credentials = files.credentials.clone();
        let created = setup.admin_command(["grant", "create"]);
        assert_eq!(created.exit_code, 0, "{}", created.stdout);
        files.build(setup.stored()["dna_hash"].as_str().unwrap());
        Self { setup, files }
    }

    fn grant_writes(&self) -> CliOutput {
        let port = self.setup.sandbox.admin_port().to_string();
        let args = ["grant", "create_write", &port];
        let created = self.files.hctk(&args, &format!("{PASSPHRASE}\n"));
        assert_eq!(created.exit_code, 0, "{}", created.stdout);
        created
    }

    async fn length(&self) -> usize {
        self.setup.chain().await.length
    }
}

fn refused(output: &CliOutput, exit_code: i32, code: &str) -> Value {
    assert_eq!(output.exit_code, exit_code, "{}", output.stdout);
    let error = output.json();
    assert_eq!(error["code"], code, "{error}");
    error
}

#[tokio::test]
async fn a_manifest_alone_makes_typed_tools() {
    let notes = Notes::start().await;
    let files = &notes.files;
    let mut mcp = files.server();

    let tools = mcp.request("tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().unwrap().clone();
    let listed: Vec<(&str, bool)> = tools
        .iter()
        .map(|t| {
            let read_only = t["annotations"]["readOnlyHint"].as_bool().unwrap();
            (t["name"].as_str().unwrap(), read_only)
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("approval_list", true),
            ("approval_show", true),
            ("notes_echo", true),
            ("notes_has_action", true),
            ("notes_list_notes", true),
            ("notes_nothing", true),
            ("notes_write_note", false),
            ("notes_write_slowly", false),
        ]
    );
    let list = &tools[4]["inputSchema"]["properties"]["limit"];
    assert_eq!(
        (&list["maximum"], &list["default"]),
        (&json!(100), &json!(20))
    );

    // A 39-byte hash, both 64-bit integers at their limits, a time and bytes.
    let before = notes.length().await;
    let hash = ActionHash::from_raw_32(vec![7; 32]).to_string();
    let kinds = json!({
        "hash": hash, "hash_text": hash,
        "count": i64::MIN.to_string(), "total": u64::MAX.to_string(),
        "at": "2026-12-22T10:00:00.000001Z",
        "bytes": BASE64_STANDARD.encode([3; 64]),
        "amount": "10.50",
    });
    let echoed = files.both(&mut mcp, "notes_echo", kinds.clone()).unwrap();
    assert_eq!(echoed["environment"], "sandbox");
    let echoed = &echoed["result"]["untrusted_output"];
    assert_eq!(echoed["kinds"], kinds);
    // The zome's own reading of them.
    let micros = 1_797_933_600_000_001_i64;
    let seen = format!("{hash} {} {} {micros} 192", i64::MIN, u64::MAX);
    assert_eq!(echoed["seen"], seen);

    let unit = files.both(&mut mcp, "notes_nothing", json!({})).unwrap();
    assert_eq!(unit["result"], json!({ "untrusted_output": null }));
    let bare = files.both(&mut mcp, "notes_has_action", json!({ "hash": hash }));
    assert_eq!(bare.unwrap()["result"]["untrusted_output"], false);

    for (tool, input) in [
        (
            "notes_has_action",
            json!({ "hash": AgentPubKey::from_raw_32(vec![7; 32]).to_string() }),
        ),
        ("notes_list_notes", json!({ "limit": 101 })),
        ("notes_list_notes", json!({ "limits": 1 })),
        ("notes_write_note", json!({})),
    ] {
        let error = files.both(&mut mcp, tool, input).unwrap_err();
        assert_eq!(error["code"], "INVALID_INPUT", "{error}");
    }

    // Flags of the tool and of the program, in one command.
    let bundle = files.bundle.to_str().unwrap();
    let args = ["happ", "call", bundle, "list_notes", "--limit", "2"];
    let listed = files.with_credentials(&args, "");
    assert_eq!(listed.exit_code, 0, "{}", listed.stdout);
    assert_eq!(listed.json()["result"]["untrusted_output"], json!([]));

    // Every read is called on a real chain, except one that needs an input.
    let port = notes.setup.sandbox.admin_port().to_string();
    let verify = |inputs: &Value| {
        let inputs = inputs.to_string();
        files.with_credentials(&["happ", "verify", bundle, &port, "--inputs", &inputs], "")
    };
    let partial = verify(&json!({ "echo": kinds }));
    assert_eq!(partial.exit_code, 0, "{}", partial.stdout);
    assert_eq!(partial.json()["result"]["complete"], false);
    let unverified = &partial.json()["result"]["unverified"];
    assert_eq!(unverified[0]["tool"], "notes.has_action", "{unverified}");
    let whole = verify(&json!({ "echo": kinds, "has_action": { "hash": hash } }));
    assert_eq!(whole.json()["result"]["complete"], true, "{}", whole.stdout);
    assert_eq!(notes.length().await, before);

    let (clean, log) = mcp.close_with_log();
    assert!(clean, "{log}");
    notes.setup.assert_hides_secrets(&log);

    // Another DNA in the manifest, and the server does not start.
    let other = DnaHash::from_raw_32(vec![9; 32]).to_string();
    let dna = notes.setup.stored()["dna_hash"]
        .as_str()
        .unwrap()
        .to_owned();
    let text = std::fs::read_to_string(files.manifest()).unwrap();
    std::fs::write(files.manifest(), text.replace(&dna, &other)).unwrap();
    files.build(&other);
    let server = hctk_mcp(&[&["serve"][..], &files.server_args()].concat());
    assert_eq!((server.exit_code, server.stdout.as_str()), (3, ""));
    assert!(
        server.stderr.contains("DNA_HASH_MISMATCH"),
        "{}",
        server.stderr
    );
    refused(&files.call("nothing", &json!({})), 3, "DNA_HASH_MISMATCH");
}

/// A manifest that calls a write a read, and a profile that grants it as one.
#[tokio::test]
async fn verify_finds_a_read_that_writes() {
    let mut setup = Setup::start().await;
    let files = Files::new(&setup.sandbox.path().join("tool4"), "fixture");
    let edit = |path: &Path, from: &str, to: &str| {
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains(from), "the test is stale: {from}");
        std::fs::write(path, text.replacen(from, to, 1)).unwrap();
    };
    edit(
        &files.profile,
        "\"list_notes\"",
        "\"write_note\", \"list_notes\"",
    );
    edit(
        &files.profile,
        "[\"write_note\", \"write_slowly\"]",
        "[\"write_slowly\"]",
    );
    let write = "function: write_note\n    effect: write\n    approval: required";
    edit(
        &files.manifest(),
        write,
        "function: write_note\n    effect: read",
    );
    setup.profile = files.profile.clone();
    setup.credentials = files.credentials.clone();
    let created = setup.admin_command(["grant", "create"]);
    assert_eq!(created.exit_code, 0, "{}", created.stdout);
    files.build(setup.stored()["dna_hash"].as_str().unwrap());

    let port = setup.sandbox.admin_port().to_string();
    let bundle = files.bundle.to_str().unwrap();
    let inputs = json!({ "write_note": { "body": "oops" } }).to_string();
    let args = ["happ", "verify", bundle, &port, "--inputs", &inputs];
    let found = files.with_credentials(&args, "");
    let error = refused(&found, 6, "POLICY_DENIED");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("notes.write_note"), "{message}");
    assert!(!message.contains("notes.list_notes"), "{message}");
}

#[tokio::test]
async fn a_write_waits_for_a_person_and_happens_once() {
    let mut notes = Notes::start().await;
    let before = notes.length().await;
    let mut mcp = notes.files.server();
    let write = |body: &str| json!({ "body": body });
    let asked = notes
        .files
        .both(&mut mcp, "notes_write_note", write("Hello"))
        .unwrap();
    let id = asked["result"]["approval_id"].as_str().unwrap().to_owned();
    assert_eq!(asked["result"]["state"], "pending");
    assert_eq!(notes.length().await, before, "a write tool wrote");

    // Without the second key there is nothing to approve with.
    let files = &notes.files;
    let error = refused(&files.approve(&id, PASSPHRASE), 2, "INVALID_INPUT");
    assert!(error["hint"].as_str().unwrap().contains("create_write"));
    let created = notes.grant_writes();
    let result = &created.json()["result"];
    assert_eq!(
        result["functions"],
        json!({ ZOME: ["write_note", "write_slowly"] })
    );
    let key = PathBuf::from(result["write_key"].as_str().unwrap());
    assert!(key.starts_with(&files.state), "{}", key.display());
    assert_eq!(key.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    for text in [
        &created.stdout,
        &created.stderr,
        &std::fs::read_to_string(&key).unwrap(),
    ] {
        assert!(!text.contains(PASSPHRASE));
        notes.setup.assert_hides_secrets(text);
    }
    // The server's own key still cannot write.
    let direct = notes.setup.call("write_note", "\"no\"");
    refused(&direct, 6, "ZOME_CALL_UNAUTHORISED");
    let granted = notes.length().await;
    assert_eq!(granted, before + 1, "one record, for the grant");

    // A wrong passphrase, or none, sends nothing and uses nothing up.
    refused(&files.approve(&id, "something else"), 6, "POLICY_DENIED");
    refused(
        &files.with_credentials(&["approve", &id], ""),
        7,
        "APPROVAL_REQUIRED",
    );
    assert_eq!(notes.length().await, granted);

    let approved = files.approve(&id, PASSPHRASE);
    assert_eq!(approved.exit_code, 0, "{}", approved.stdout);
    for shown in ["Hello", "notes.write_note", "expires", &id] {
        assert!(approved.stderr.contains(shown), "{}", approved.stderr);
    }
    notes.setup.assert_no_secrets(&approved);
    let record = approved.json()["result"].clone();
    assert_eq!(record["state"], "executed");
    let hash = record["untrusted_outcome"]["output"].clone();
    assert_eq!(notes.length().await, granted + 1);

    // The assistant can see what became of it, and the note itself.
    let shown = mcp.call("approval_show", json!({ "id": id })).unwrap();
    assert_eq!(shown["result"], record);
    assert_eq!(files.hctk(&["approval", "show", &id], "").json(), shown);
    let list = files.both(&mut mcp, "notes_list_notes", json!({})).unwrap();
    let list = &list["result"]["untrusted_output"];
    assert_eq!(
        (&list[0]["hash"], &list[0]["note"]["body"]),
        (&hash, &json!("Hello"))
    );

    // Used once, and putting the old record back changes nothing.
    refused(&files.approve(&id, PASSPHRASE), 7, "APPROVAL_REQUIRED");
    files.edit(&id, |record| {
        record["state"] = "pending".into();
        record.as_object_mut().unwrap().remove("untrusted_outcome");
    });
    refused(&files.approve(&id, PASSPHRASE), 7, "APPROVAL_REQUIRED");

    // Any edit ends it, whether of the payload or of when it expires.
    let mut prepare = |body: &str| {
        let asked = mcp.call("notes_write_note", write(body)).unwrap();
        asked["result"]["approval_id"].as_str().unwrap().to_owned()
    };
    let edited = prepare("Pay Ann");
    files.edit(&edited, |record| {
        record["payload"]["body"] = "Pay Bob".into()
    });
    refused(
        &files.approve(&edited, PASSPHRASE),
        7,
        "APPROVAL_DIGEST_MISMATCH",
    );
    let extended = prepare("Later");
    files.edit(&extended, |record| {
        record["expires_at"] = "2999-01-01T00:00:00Z".into()
    });
    refused(
        &files.approve(&extended, PASSPHRASE),
        7,
        "APPROVAL_DIGEST_MISMATCH",
    );
    let rejected = prepare("No");
    let ended = files.hctk(&["approval", "reject", &rejected], "");
    assert_eq!(
        ended.json()["result"]["state"],
        "rejected",
        "{}",
        ended.stdout
    );
    refused(
        &files.approve(&rejected, PASSPHRASE),
        7,
        "APPROVAL_REQUIRED",
    );

    let waiting = prepare("Wait");
    let text = std::fs::read_to_string(&files.profile).unwrap();
    std::fs::write(
        &files.profile,
        format!("{text}\n[limits]\napproval_seconds = 1\n"),
    )
    .unwrap();
    let expired = files.call("write_note", &write("Too late"));
    let expired = expired.json()["result"]["approval_id"]
        .as_str()
        .unwrap()
        .to_owned();
    std::thread::sleep(Duration::from_millis(1100));
    refused(&files.approve(&expired, PASSPHRASE), 7, "APPROVAL_EXPIRED");
    std::fs::write(&files.profile, text).unwrap();
    assert_eq!(
        notes.length().await,
        granted + 1,
        "a refused approval wrote"
    );

    // A conductor that is down does not use an approval up.
    notes.setup.sandbox.stop().unwrap();
    let files = &notes.files;
    refused(
        &files.approve(&waiting, PASSPHRASE),
        4,
        "CONDUCTOR_UNAVAILABLE",
    );
    notes.setup.sandbox.resume().await.unwrap();
    let refreshed = notes.setup.admin_command(["token", "refresh"]);
    assert_eq!(refreshed.exit_code, 0, "{}", refreshed.stdout);
    let approved = files.approve(&waiting, PASSPHRASE);
    assert_eq!(approved.exit_code, 0, "{}", approved.stdout);
    assert_eq!(notes.length().await, granted + 2);

    // A write that gets no answer in time is never sent again, and here it did land.
    let slow = json!({ "body": "Slow", "milliseconds": 4000 });
    let slow = mcp.call("notes_write_slowly", slow).unwrap();
    let slow = slow["result"]["approval_id"].as_str().unwrap().to_owned();
    let lost = refused(&files.approve(&slow, PASSPHRASE), 8, "OUTCOME_UNKNOWN");
    assert_eq!(lost["retry"], "never");
    let shown = mcp.call("approval_show", json!({ "id": slow })).unwrap();
    assert_eq!(shown["result"]["state"], "outcome_unknown");
    refused(&files.approve(&slow, PASSPHRASE), 8, "OUTCOME_UNKNOWN");
    let deadline = Instant::now() + Duration::from_secs(20);
    while notes.length().await < granted + 3 {
        assert!(Instant::now() < deadline, "the slow write never landed");
        std::thread::sleep(Duration::from_millis(200));
    }

    let (clean, log) = mcp.close_with_log();
    assert!(clean, "{log}");
    notes.setup.assert_hides_secrets(&log);
    assert!(!log.contains("Pay Ann"), "a payload in the log: {log}");
    let audit = files.state.join("hctk/sandbox/audit.jsonl");
    let audit = std::fs::read_to_string(audit).unwrap();
    assert!(!audit.contains("Pay Ann"), "{audit}");
    for state in [
        "pending",
        "executing",
        "executed",
        "rejected",
        "expired",
        "outcome_unknown",
    ] {
        assert!(audit.contains(&format!("\"{state}\"")), "{state}: {audit}");
    }
}

/// The gate of week 5. This hApp is not ours, and there is no Rust for it in tool 4.
#[tokio::test]
async fn a_second_happ_works_with_yaml_alone() {
    let lone = LoneAgent::start().await.unwrap();
    let files = Files::new(&lone.sandbox.path().join("tool4"), "unyt");
    let port = lone.sandbox.admin_port().to_string();
    let created = files.with_credentials(&["grant", "create", &port], "");
    assert_eq!(created.exit_code, 0, "{}", created.stdout);
    let built = files.build(created.json()["result"]["dna_hash"].as_str().unwrap());
    assert_eq!(built["server"], "hctk-alliance-sandbox");

    let mut mcp = files.server();
    let me = files.both(&mut mcp, "alliance_whoami", json!({})).unwrap();
    assert_eq!(me["result"]["untrusted_output"], lone.agent.key.to_string());
    let lanes = files
        .both(&mut mcp, "alliance_list_lanes", json!({}))
        .unwrap();
    assert_eq!(lanes["result"]["untrusted_output"], json!([]));

    let (clean, log) = mcp.close_with_log();
    assert!(clean, "{log}");
    let stored = std::fs::read_to_string(&files.credentials).unwrap();
    assert_hides_secrets(&serde_json::from_str(&stored).unwrap(), &log);
}

/// Needs no conductor: nothing here gets as far as a call.
#[test]
fn a_live_profile_prepares_and_approves_nothing() {
    let directory = std::env::temp_dir().join(format!("hctk-e2e-{}-live", std::process::id()));
    let files = Files::new(&directory, "fixture");
    let dna = DnaHash::from_raw_32(vec![7; 32]).to_string();
    let live = |drafts: &str| {
        let text = std::fs::read_to_string(root().join("fixtures/manifests/fixture.toml")).unwrap();
        let (reads, _) = text.split_once("# For a second key").unwrap();
        let text = reads.replace("\"sandbox\"", "\"live\"");
        std::fs::write(&files.profile, format!("{text}\n[limits]\n{drafts}\n")).unwrap();
    };
    live("");
    let bytes = |count| BASE64_STANDARD.encode(vec![0xA7; count]);
    let stored = json!({
        "format": 1, "profile": "notes-sandbox", "environment": "live",
        "app_id": "fixture", "app_port": 9, "functions": { ZOME: ["list_notes"] },
        "dna_hash": dna, "agent": AgentPubKey::from_raw_32(vec![8; 32]).to_string(),
        "signing_key": bytes(32), "cap_secret": bytes(64), "app_token": bytes(16),
    });
    std::fs::create_dir_all(files.credentials.parent().unwrap()).unwrap();
    std::fs::write(&files.credentials, stored.to_string()).unwrap();
    std::fs::set_permissions(&files.credentials, PermissionsExt::from_mode(0o600)).unwrap();
    let text = std::fs::read_to_string(files.manifest()).unwrap();
    std::fs::write(files.manifest(), text.replace("DNA_HASH", &dna)).unwrap();
    let (manifest, out) = (files.manifest(), files.bundle.clone());
    let args = [
        "happ",
        "build",
        manifest.to_str().unwrap(),
        out.to_str().unwrap(),
    ];
    assert_eq!(files.hctk(&args, "").exit_code, 0);

    // Refused by default, and also when the profile allows drafts.
    for drafts in ["", "allow_drafts = true"] {
        live(drafts);
        // The conductor is down, which does not stop the launch.
        let mut mcp = files.server();
        let input = json!({ "body": "never" });
        let error = files.both(&mut mcp, "notes_write_note", input).unwrap_err();
        assert_eq!(error["code"], "POLICY_DENIED", "{drafts}: {error}");
        assert_eq!(error["context"]["environment"], "live");
    }
    let id = format!("apr_{}", "0".repeat(26));
    refused(&files.approve(&id, PASSPHRASE), 6, "POLICY_DENIED");
    let write = files.hctk(&["grant", "create_write", "9"], &format!("{PASSPHRASE}\n"));
    refused(&write, 6, "POLICY_DENIED");
    assert!(!files.state.join("hctk").exists(), "something was recorded");
    std::fs::remove_dir_all(&directory).unwrap();
}
