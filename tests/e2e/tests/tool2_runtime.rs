//! Definition of done for tool 2: read-only inspection of a running conductor.
//!
//! Each sandbox test runs its own conductor. Run them inside `nix develop`.

use base64::prelude::{Engine, BASE64_STANDARD};
use hctk_e2e::{hctk, hctk_mcp, installed, program, root, CliOutput, McpClient, Setup, ZOME};
use holo_hash::{AgentPubKey, DnaHash};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

const TOOLS: [&str; 5] = [
    "runtime_access",
    "runtime_app",
    "runtime_call",
    "runtime_network",
    "runtime_peers",
];
/// The network settles for a while after a start, so its state may need a second look.
const SETTLE: Duration = Duration::from_secs(30);

/// Starts a sandbox and grants the fixture profile's read functions.
async fn granted() -> Setup {
    let setup = Setup::start().await;
    let created = setup.admin_command(["grant", "create"]);
    assert_eq!(created.exit_code, 0, "{}", created.stdout);
    setup
}

fn server_args(setup: &Setup) -> [&str; 5] {
    [
        "runtime",
        "--profile",
        setup.profile.to_str().unwrap(),
        "--credentials",
        setup.credentials.to_str().unwrap(),
    ]
}

fn server(setup: &Setup) -> McpClient {
    McpClient::connect_to(&server_args(setup), &[])
}

/// Runs `hctk runtime <operation>` with the input as JSON.
fn cli(setup: &Setup, operation: &str, input: &Value) -> CliOutput {
    let input = input.to_string();
    let output = setup.hctk(&["runtime", operation, "--input-json", &input]);
    setup.assert_no_secrets(&output);
    output
}

/// Runs an operation through both programs and returns their one answer.
fn both(setup: &Setup, mcp: &mut McpClient, operation: &str, input: Value) -> Result<Value, Value> {
    let deadline = Instant::now() + SETTLE;
    loop {
        let over_cli = cli(setup, operation, &input);
        let over_mcp = mcp.call(&format!("runtime_{operation}"), input.clone());
        let value = match &over_mcp {
            Ok(value) | Err(value) => value.clone(),
        };
        setup.assert_hides_secrets(&value.to_string());
        assert_eq!(
            over_cli.exit_code == 0,
            over_mcp.is_ok(),
            "{operation}:\n{}\n{value}",
            over_cli.stdout
        );
        if over_cli.json() == value {
            let named = if over_mcp.is_ok() {
                &value
            } else {
                &value["context"]
            };
            assert_eq!(named["environment"], "sandbox", "{value}");
            assert_eq!(named["profile"], "fixture", "{value}");
            return over_mcp;
        }
        // Only the network's own state may move between the two reads.
        assert!(
            matches!(operation, "network" | "peers") && Instant::now() < deadline,
            "{operation} differs:\n{}\n{value}",
            over_cli.stdout
        );
    }
}

fn call(function: &str, payload: Value) -> Value {
    json!({ "zome": ZOME, "function": function, "payload": payload })
}

#[tokio::test]
async fn both_programs_give_the_same_answers() {
    let setup = granted().await;
    let stored = setup.stored();
    let mut mcp = server(&setup);

    let tools = mcp.request("tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().unwrap().clone();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, TOOLS);
    for tool in &tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
    }

    let access = both(&setup, &mut mcp, "access", json!({})).unwrap();
    assert_eq!(access["result"]["dna_hash"], stored["dna_hash"]);
    assert_eq!(access["result"]["functions"], stored["functions"]);

    let app = both(&setup, &mut mcp, "app", json!({})).unwrap();
    let app = &app["result"];
    assert_eq!(app["status"], "enabled");
    assert_eq!(app["agent"], stored["agent"]);
    let cell = &app["roles"]["fixture"][0];
    assert_eq!(cell["dna_hash"], stored["dna_hash"]);
    assert_eq!(cell["callable"], true);

    let network = both(&setup, &mut mcp, "network", json!({})).unwrap();
    let dnas = network["result"]["dnas"].as_array().unwrap();
    assert_eq!(dnas.len(), 1, "{network}");
    assert_eq!(dnas[0]["dna_hash"], stored["dna_hash"]);
    assert_eq!(dnas[0]["local_agents"][0]["agent"], stored["agent"]);

    // With no network, the conductor knows its own agent or nobody.
    let peers = both(&setup, &mut mcp, "peers", json!({})).unwrap();
    for peer in peers["result"]["peers"].as_array().unwrap() {
        assert_eq!(peer["agent"], stored["agent"]);
        assert_eq!(peer["dna_hash"], stored["dna_hash"]);
    }

    let pong = both(&setup, &mut mcp, "call", call("ping_read", Value::Null)).unwrap();
    assert_eq!(pong["result"]["untrusted_output"], "pong");

    // Bytes have a JSON form, and a hash can go back in as text.
    let chain = both(&setup, &mut mcp, "call", call("chain_summary", Value::Null)).unwrap();
    let chain = &chain["result"]["untrusted_output"];
    assert_eq!(chain["agent"], stored["agent"]);
    assert!(chain["signature"]["base64"].is_string(), "{chain}");
    let actions = chain["actions"].as_array().unwrap();
    assert_eq!(actions.len(), setup.chain().await.length);
    let found = both(
        &setup,
        &mut mcp,
        "call",
        call("has_action", actions[0].clone()),
    )
    .unwrap();
    assert_eq!(found["result"]["untrusted_output"], true);

    let wrong = both(&setup, &mut mcp, "call", call("has_action", json!(1))).unwrap_err();
    assert_eq!(wrong["code"], "ZOME_ERROR");
    let unknown = both(&setup, &mut mcp, "app", json!({ "credentials": "/x" })).unwrap_err();
    assert_eq!(unknown["code"], "INVALID_INPUT");

    let (clean, log) = mcp.close_with_log();
    assert!(clean, "{log}");
    assert!(log.contains("operation=runtime.call"), "{log}");
    setup.assert_hides_secrets(&log);
}

#[tokio::test]
async fn unlisted_calls_are_refused_and_reads_do_not_grow_the_chain() {
    let setup = granted().await;
    let mut mcp = server(&setup);
    let before = setup.chain().await;

    for (function, payload) in [
        ("write_note", json!("never written")),
        ("close_chain", Value::Null),
        ("no_such_function", Value::Null),
    ] {
        let input = call(function, payload);
        assert_eq!(cli(&setup, "call", &input).exit_code, 6, "{function}");
        let error = both(&setup, &mut mcp, "call", input).unwrap_err();
        assert_eq!(error["code"], "ZOME_CALL_UNAUTHORISED", "{error}");
        assert_eq!(error["retry"], "never");
        assert_eq!(error["context"]["reason"], "BadCapGrant");
        assert_eq!(error["context"]["function"], function);
    }

    let mixed = [
        ("runtime_access", json!({})),
        ("runtime_app", json!({})),
        ("runtime_network", json!({})),
        ("runtime_peers", json!({ "limit": 5 })),
        ("runtime_call", call("ping_read", Value::Null)),
        ("runtime_call", call("chain_summary", Value::Null)),
    ];
    for (tool, input) in mixed.iter().cycle().take(100) {
        mcp.call(tool, input.clone()).unwrap();
    }
    assert_eq!(setup.chain().await, before);

    let (clean, log) = mcp.close_with_log();
    assert!(clean, "{log}");
    assert!(log.contains("ZOME_CALL_UNAUTHORISED"), "{log}");
    setup.assert_hides_secrets(&log);
}

/// One server process lives through all of this.
#[tokio::test]
async fn the_server_survives_a_conductor_restart() {
    let mut setup = granted().await;
    let before = setup.stored();
    let mut mcp = server(&setup);
    let ping = || call("ping_read", Value::Null);
    mcp.call("runtime_call", ping()).unwrap();

    // Killed while it works on a call.
    let slow = mcp.start_call("runtime_call", call("slow_read", json!(15_000)));
    std::thread::sleep(Duration::from_secs(1));
    let killed = Instant::now();
    setup.sandbox.stop().unwrap();
    let error = mcp.finish_call(slow).unwrap_err();
    assert_eq!(error["code"], "CONDUCTOR_UNAVAILABLE", "{error}");
    assert!(killed.elapsed() < Duration::from_secs(10), "{error}");

    let down = both(&setup, &mut mcp, "app", json!({})).unwrap_err();
    assert_eq!(down["code"], "CONDUCTOR_UNAVAILABLE");
    assert_eq!(down["retry"], "after_backoff");
    both(&setup, &mut mcp, "access", json!({})).expect("needs no conductor");

    setup.sandbox.resume().await.unwrap();
    assert_eq!(cli(&setup, "app", &json!({})).exit_code, 4);
    for (operation, input) in [("app", json!({})), ("call", ping())] {
        let stale = both(&setup, &mut mcp, operation, input).unwrap_err();
        assert_eq!(stale["code"], "CONDUCTOR_UNAVAILABLE", "{stale}");
        assert_eq!(stale["retry"], "after_change");
        assert_eq!(stale["context"]["reason"], "app_token_rejected");
        let hint = stale["hint"].as_str().unwrap();
        assert!(hint.contains("hctk token refresh"), "{hint}");
    }

    let refreshed = setup.admin_command(["token", "refresh"]);
    assert_eq!(refreshed.exit_code, 0, "{}", refreshed.stdout);
    let mut after = setup.stored();
    assert_ne!(after["app_token"], before["app_token"]);
    after["app_token"] = before["app_token"].clone();
    assert_eq!(after, before, "only the token may change");

    // The same process, with no restart of its own.
    let pong = both(&setup, &mut mcp, "call", ping()).unwrap();
    assert_eq!(pong["result"]["untrusted_output"], "pong");
    assert_eq!(setup.grants().await, 1);

    // Removing the file ends access at once, even with a connection open.
    std::fs::remove_file(&setup.credentials).unwrap();
    let gone = mcp.call("runtime_app", json!({})).unwrap_err();
    assert_eq!(gone["code"], "INVALID_INPUT");
    assert!(gone["hint"].as_str().unwrap().contains("grant create"));
    assert_eq!(setup.hctk(&["runtime", "app"]).json(), gone);

    let (clean, log) = mcp.close_with_log();
    assert!(clean, "{log}");
    // The old token is no longer in the file, so check the earlier copy too.
    assert!(!log.contains(before["app_token"].as_str().unwrap()));
    assert!(!log.contains(before["cap_secret"].as_str().unwrap()));
}

/// Runs the very command line of the systemd unit, in as bare an environment as the unit has.
/// Nobody else does anything: no call fails first, and the server is not touched.
#[tokio::test]
async fn the_refresh_unit_alone_restores_a_connected_client() {
    const UNIT: &str = include_str!("../../../contrib/isolation/hctk-token-refresh.service");
    let mut setup = Setup::start().await;
    let home = setup.sandbox.path().join("home");
    setup.credentials = home.join(".local/state/hctk/sandbox/fixture.json");
    let created = setup.admin_command(["grant", "create"]);
    assert_eq!(created.exit_code, 0, "{}", created.stdout);
    let profile = setup.profile.to_str().unwrap().to_owned();
    let run = |arguments: &[&str]| {
        let mut command = installed("hctk", "/".as_ref(), &home);
        CliOutput::of(command.args(arguments))
    };
    let status = || {
        let output = run(&["status", "--json", "--profile", &profile]);
        assert_eq!(output.exit_code, 0, "{}", output.stdout);
        output.json()["result"]["profiles"][0].clone()
    };

    // The server finds the credentials in its user's own place too.
    let mut server = installed("hctk-mcp", "/".as_ref(), &home);
    let mut mcp = McpClient::launch(server.args(["serve", "runtime", "--profile", &profile]));
    let ping = || call("ping_read", Value::Null);
    mcp.call("runtime_call", ping()).unwrap();
    let before = setup.chain().await;
    let ready = status();
    assert_eq!(ready["token"], "accepted", "{ready}");
    assert_eq!(ready["agent"], setup.stored()["agent"], "{ready}");

    setup.sandbox.stop().unwrap();
    assert_eq!(status()["token"], "conductor_unavailable");
    setup.sandbox.resume().await.unwrap();
    assert_eq!(status()["token"], "rejected");

    let line = UNIT.lines().find_map(|l| l.strip_prefix("ExecStart="));
    let port = setup.sandbox.admin_port().to_string();
    let words = line.unwrap().split(' ').map(|word| match word {
        "4444" => port.as_str(),
        "/etc/hctk/profiles/unyt-rehearsal.toml" => &profile,
        word => word,
    });
    let words: Vec<&str> = words.collect();
    assert_eq!(words[0], "/usr/local/bin/hctk");
    assert!(words.contains(&port.as_str()) && words.contains(&profile.as_str()));
    let refreshed = run(&words[1..]);
    assert_eq!(refreshed.exit_code, 0, "{}", refreshed.stderr);
    setup.assert_no_secrets(&refreshed);

    let pong = mcp.call("runtime_call", ping()).unwrap();
    assert_eq!(pong["result"]["untrusted_output"], "pong");
    assert_eq!(status()["token"], "accepted");
    assert_eq!(setup.chain().await, before, "the chain grew");
    assert_eq!(setup.grants().await, 1);
    let (clean, log) = mcp.close_with_log();
    assert!(clean, "{log}");
    setup.assert_hides_secrets(&log);
}

/// Nothing here is isolated, so an assistant could do all of it, as `hctk doctor` must say.
#[tokio::test]
async fn doctor_finds_every_boundary_open_on_an_unprotected_machine() {
    let setup = granted().await;
    let before = (setup.stored(), setup.chain().await);
    let state = setup.credentials.parent().unwrap();
    let listed = || std::fs::read_dir(state).unwrap().count();
    let files = listed();
    let sudo = format!("{} serve runtime", program("hctk-mcp").display());
    let port = setup.sandbox.admin_port().to_string();
    let arguments = [
        "doctor",
        "--admin-port",
        &port,
        "--state",
        state.to_str().unwrap(),
        "--sudo-command",
        &sudo,
    ];
    let output = setup.hctk(&arguments);
    assert_eq!(output.exit_code, 6, "{}", output.stdout);
    setup.assert_no_secrets(&output);
    let error = output.json();
    assert_eq!(error["code"], "POLICY_DENIED");
    let attempts = error["context"]["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 4);
    for attempt in attempts {
        assert_eq!(attempt["boundary"], "open", "{attempt}");
    }
    assert_eq!((setup.stored(), setup.chain().await), before);
    assert_eq!(listed(), files, "it left a file behind");
}

/// Nothing listens on the port in these files, so a refusal comes before connecting.
#[test]
fn credentials_for_another_profile_or_environment_stop_the_launch() {
    let profile = root().join("fixtures/spike-happ/profile.toml");
    let profile = profile.to_str().unwrap();
    let file = std::env::temp_dir().join(format!("hctk-e2e-{}-wrong.json", std::process::id()));
    let path = file.to_str().unwrap();
    let write = |profile: &str, environment: &str, mode: u32| {
        let stored = json!({
            "format": 1, "profile": profile, "environment": environment,
            "app_id": "fixture", "app_port": 9, "functions": { ZOME: ["ping_read"] },
            "dna_hash": DnaHash::from_raw_32(vec![7; 32]).to_string(), "agent": AgentPubKey::from_raw_32(vec![8; 32]).to_string(),
            "signing_key": bytes(32), "cap_secret": bytes(64), "app_token": bytes(16),
        });
        std::fs::write(&file, stored.to_string()).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    for (named, environment, mode, code) in [
        ("other", "sandbox", 0o600, "ENVIRONMENT_MISMATCH"),
        ("fixture", "live", 0o600, "ENVIRONMENT_MISMATCH"),
        ("fixture", "sandbox", 0o644, "POLICY_DENIED"),
    ] {
        write(named, environment, mode);
        let args = ["--profile", profile, "--credentials", path];
        let server = hctk_mcp(&[&["serve", "runtime"][..], &args].concat());
        assert_eq!((server.exit_code, server.stdout.as_str()), (6, ""));
        assert!(server.stderr.contains(code), "{}", server.stderr);
        let cli = hctk(&[&["runtime", "app", "--json"][..], &args].concat(), &[]);
        assert_eq!(cli.exit_code, 6, "{}", cli.stdout);
        assert_eq!(cli.json()["code"], code);
        for output in [&server.stderr, &cli.stdout, &cli.stderr] {
            assert!(!output.contains(&bytes(64)[..20]), "{output}");
        }
    }
    // The right file loads with the conductor down, so the refusals are about the file.
    write("fixture", "sandbox", 0o600);
    let server = ["runtime", "--profile", profile, "--credentials", path];
    let mut mcp = McpClient::connect_to(&server, &[]);
    mcp.call("runtime_access", json!({})).unwrap();
    let down = mcp.call("runtime_app", json!({})).unwrap_err();
    assert_eq!(down["code"], "CONDUCTOR_UNAVAILABLE", "{down}");
    std::fs::remove_file(&file).unwrap();
}

fn bytes(count: usize) -> String {
    BASE64_STANDARD.encode(vec![0xA7; count])
}
