//! Definition of done for tool 1: pinned documentation and compatibility.
//!
//! Needs the index from `cargo xtask index build`.

use hctk_e2e::{hctk, hctk_mcp, index, root, McpClient};
use hctk_profile::{Profile, UNYT_READS};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

const HDK: &str = "0.7.1";
const UNYT: &str = "5df508cf45b305ff94bf37577b9fc22d78cdf913";

/// Symbol, source, version, file and line. The lines come from `grep` over the
/// published sources, not from the index.
const PRESENT: [(&str, &str, &str, &str, u32); 30] = [
    ("create_entry", "hdk", HDK, "src/entry.rs", 73),
    ("get_links", "hdk", HDK, "src/link.rs", 151),
    ("create_cap_grant", "hdk", HDK, "src/capability.rs", 127),
    ("get_agent_activity", "hdk", HDK, "src/chain.rs", 29),
    ("call_remote", "hdk", HDK, "src/p2p.rs", 72),
    ("send_remote_signal", "hdk", HDK, "src/p2p.rs", 148),
    ("sys_time", "hdk", HDK, "src/time.rs", 63),
    ("schedule", "hdk", HDK, "src/time.rs", 140),
    ("must_get_entry", "hdi", "0.8.1", "src/entry.rs", 31),
    ("hash_entry", "hdi", "0.8.1", "src/hash.rs", 196),
    ("FlatOp", "hdi", "0.8.1", "src/flat_op.rs", 27),
    ("OpLink", "hdi", "0.8.1", "src/flat_op.rs", 49),
    (
        "AdminWebsocket::connect",
        "holochain_client",
        "0.9.1",
        "src/admin_websocket.rs",
        73,
    ),
    (
        "AdminWebsocket::authorize_signing_credentials",
        "holochain_client",
        "0.9.1",
        "src/admin_websocket.rs",
        635,
    ),
    (
        "AppWebsocket::call_zome",
        "holochain_client",
        "0.9.1",
        "src/app_websocket.rs",
        231,
    ),
    (
        "ClientAgentSigner",
        "holochain_client",
        "0.9.1",
        "src/signing/client_signing.rs",
        25,
    ),
    (
        "SigningCredentials",
        "holochain_client",
        "0.9.1",
        "src/signing/client_signing.rs",
        9,
    ),
    ("hdk_extern", "hdk_derive", HDK, "src/lib.rs", 26),
    (
        "Action::author",
        "holochain_integrity_types",
        HDK,
        "src/action.rs",
        507,
    ),
    (
        "ActionData::CloseChain",
        "holochain_integrity_types",
        HDK,
        "src/action.rs",
        460,
    ),
    (
        "GrantConstraint",
        "holochain_integrity_types",
        HDK,
        "src/capability/grant.rs",
        159,
    ),
    (
        "GrantedFunctions::Listed",
        "holochain_integrity_types",
        HDK,
        "src/capability/grant.rs",
        292,
    ),
    (
        "CapGrant::new_zome_call_grant",
        "holochain_integrity_types",
        HDK,
        "src/capability/grant.rs",
        74,
    ),
    (
        "ChainFilter::until_hash",
        "holochain_integrity_types",
        HDK,
        "src/chain.rs",
        138,
    ),
    ("ActionHash", "holo_hash", HDK, "src/aliases.rs", 29),
    (
        "get_ledger",
        "unyt-app",
        UNYT,
        "dnas/alliance/zomes/coordinator/transactor/src/externs/core/mod.rs",
        17,
    ),
    (
        "get_history",
        "unyt-app",
        UNYT,
        "dnas/alliance/zomes/coordinator/transactor/src/externs/core/get.rs",
        78,
    ),
    (
        "whoami",
        "unyt-app",
        UNYT,
        "dnas/alliance/zomes/coordinator/transactor/src/externs/core/mod.rs",
        11,
    ),
    (
        "get_status",
        "unyt-app",
        UNYT,
        "dnas/alliance/zomes/coordinator/transactor/src/externs/status.rs",
        23,
    ),
    (
        "hdk_get",
        "unyt-app",
        UNYT,
        "dnas/alliance/zomes/coordinator/transactor/src/externs/helper.rs",
        27,
    ),
];

/// Removed name and what replaces it.
const REMOVED: [(&str, Option<&str>); 10] = [
    ("Action::signer", Some("Action::author")),
    ("hdk::prelude::Action::signer", Some("Action::author")),
    ("ZomeCallCapGrant", Some("CapGrant")),
    (
        "CapAccess::Unrestricted",
        Some("GrantConstraint::Unrestricted"),
    ),
    ("CapGrant::RemoteAgent", Some("CapAccess::RemoteAgent")),
    ("Entry::as_cap_grant", Some("Entry::as_cap_access")),
    ("EntryCreationAction", Some("EntryCreationData")),
    ("FlatOp::StoreEntry", Some("FlatOp::CreateEntry")),
    ("Action::Create", Some("ActionData::Create")),
    ("block_agent", None),
];

/// Asks both interfaces and checks that they agree.
fn ask(mcp: &mut McpClient, symbol: &str) -> Result<Value, Value> {
    let over_mcp = mcp.call("docs_lookup", json!({ "symbol": symbol }));
    let cli = hctk(&["docs", "lookup", symbol, "--json"], &[]);
    match &over_mcp {
        Ok(value) => {
            assert_eq!(cli.exit_code, 0, "{symbol}: {}", cli.stderr);
            assert_eq!(&cli.json(), value, "{symbol}");
        }
        Err(error) => {
            assert_eq!(cli.exit_code, 2, "{symbol}");
            assert_eq!(&cli.json(), error, "{symbol}");
        }
    }
    over_mcp
}

#[test]
fn thirty_questions_give_the_pinned_symbol_version_and_line() {
    let mut mcp = McpClient::connect(&[]);
    for (symbol, source, version, file, line) in PRESENT {
        let answer = ask(&mut mcp, symbol).unwrap_or_else(|e| panic!("{symbol}: {e}"));
        assert_eq!(answer["environment"], "sandbox");
        let matches = answer["result"]["matches"].as_array().unwrap();
        let expected = json!([symbol, source, version, file, line]);
        let found: Vec<Value> = matches
            .iter()
            .map(|m| json!([m["path"], m["source"], m["version"], m["file"], m["line"]]))
            .collect();
        assert!(found.contains(&expected), "{symbol}: {found:?}");
        assert!(matches.iter().all(|m| m["path"] == symbol), "{found:?}");
    }
    assert!(mcp.close());
}

#[test]
fn ten_removed_names_give_the_replacement_and_no_answer() {
    let mut mcp = McpClient::connect(&[]);
    for (symbol, replacement) in REMOVED {
        let error = ask(&mut mcp, symbol).expect_err(symbol);
        assert_eq!(error["code"], "SYMBOL_NOT_IN_PINNED_VERSION", "{symbol}");
        assert_eq!(error["retry"], "after_change");
        assert_eq!(error["context"]["replacement"], json!(replacement));

        // Search must not slip a neighbour in either.
        let query = format!("how do I use {symbol}?");
        let search = mcp.call("docs_search", json!({ "query": query }));
        assert_eq!(
            search.expect_err(symbol)["code"],
            "SYMBOL_NOT_IN_PINNED_VERSION"
        );
    }
}

#[test]
fn a_misspelt_name_is_not_answered_with_a_near_match() {
    let mut mcp = McpClient::connect(&[]);
    for symbol in ["Action::authr", "create_entrys", "get_ledgers"] {
        let error = ask(&mut mcp, symbol).expect_err(symbol);
        assert_eq!(error["code"], "SYMBOL_NOT_IN_PINNED_VERSION");
        assert!(error["context"].get("replacement").is_none(), "{error}");
    }
}

#[test]
fn search_finds_the_smart_agreement_rules() {
    let mut mcp = McpClient::connect(&[]);
    let found = mcp
        .call(
            "docs_search",
            json!({ "query": "setting a credit limit in a smart agreement", "limit": 5 }),
        )
        .unwrap();
    let hits = found["result"]["hits"].as_array().unwrap();
    assert!(
        hits.iter().any(|hit| hit["kind"] == "guide"
            && hit["file"] == "docs/smart_agreement_rules.md"
            && hit["title"].as_str().unwrap().contains("credit limit")),
        "{hits:#?}"
    );
}

#[test]
fn both_protocol_revisions_work_and_offer_only_safe_tools() {
    for mut mcp in [McpClient::connect(&[]), McpClient::connect_stateless()] {
        let reply = mcp.request("tools/list", json!({}));
        let tools = reply["result"]["tools"]
            .as_array()
            .unwrap_or_else(|| panic!("{reply}"));
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            ["compat_check", "docs_lookup", "docs_search", "docs_sources"]
        );
        for tool in tools {
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert_eq!(tool["outputSchema"]["type"], "object");
        }
        mcp.call("docs_lookup", json!({ "symbol": "Action::author" }))
            .unwrap();
        let bad = mcp.call("docs_lookup", json!({ "symbl": "x" }));
        assert_eq!(bad.unwrap_err()["code"], "INVALID_INPUT");
        let unknown = mcp.request("tools/call", json!({ "name": "nope", "arguments": {} }));
        assert!(unknown["error"].is_object(), "{unknown}");
    }
}

/// A directory of stand-in tools, removed at the end of the test.
struct Stubs(PathBuf);

impl Stubs {
    fn new(name: &str, holochain: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("hctk-e2e-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (tool, line) in [
            ("holochain", format!("holochain {holochain}")),
            ("hc", "holochain_cli 0.7.3".to_owned()),
            ("lair-keystore", "lair_keystore 0.9.0".to_owned()),
            ("rustc", "rustc 1.95.0 (59807616e 2026-04-14)".to_owned()),
        ] {
            let path = dir.join(tool);
            // `echo` is built in, so the stub works with nothing else on the path.

            std::fs::write(&path, format!("#!/bin/sh\necho '{line}'\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self(dir)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for Stubs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn an_old_conductor_exits_with_code_3_and_is_named() {
    let stubs = Stubs::new("old", "0.6.1");
    let env = [("PATH", stubs.path())];
    let cli = hctk(&["compat", "check", "--json"], &env);
    assert_eq!(cli.exit_code, 3, "{}", cli.stderr);
    let error = cli.json();
    assert_eq!(error["code"], "VERSION_MISMATCH");
    assert_eq!(error["retry"], "never");
    assert_eq!(
        error["message"],
        "profile `unyt-1.0` does not match: holochain is 0.6.1, expected 0.7.3"
    );
    let over_mcp = McpClient::connect(&env).call("compat_check", json!({}));
    assert_eq!(over_mcp.unwrap_err(), error);

    let text = hctk(&["compat", "check"], &env);
    assert_eq!((text.exit_code, text.stdout.as_str()), (3, ""));
    assert!(text.stderr.contains("holochain is 0.6.1, expected 0.7.3"));
}

#[test]
fn matching_tools_pass_and_the_secondary_profile_differs() {
    let stubs = Stubs::new("good", "0.7.3");
    let env = [("PATH", stubs.path())];
    let cli = hctk(&["compat", "check", "--json"], &env);
    assert_eq!(cli.exit_code, 0, "{}", cli.stdout);
    assert_eq!(cli.json()["result"]["tools"].as_array().unwrap().len(), 4);

    let args = ["compat", "check", "--profile", "holochain-0.7.2"];
    let secondary = hctk(&args, &env);
    assert_eq!(secondary.exit_code, 3);
    assert!(secondary.stderr.contains("hc is 0.7.3, expected 0.7.2"));
}

#[test]
fn a_profile_that_mixes_environments_stops_the_launch() {
    let text = std::fs::read_to_string(root().join("profiles/unyt-1.0.toml")).unwrap();
    let mixed = text.replace("\"unyt-app-dev://\"", "\"https://link.unyt.co\"");
    assert_ne!(text, mixed);
    let path = std::env::temp_dir().join(format!("hctk-e2e-{}-mixed.toml", std::process::id()));
    std::fs::write(&path, mixed).unwrap();
    let profile = path.to_str().unwrap();

    let server = hctk_mcp(&["serve", "docs", "--profile", profile]);
    let cli = hctk(&["docs", "sources", "--json", "--profile", profile], &[]);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(server.exit_code, 6);
    assert_eq!(server.stdout, "");
    assert!(server.stderr.contains("ENVIRONMENT_MISMATCH"));
    assert_eq!(cli.exit_code, 6);
    assert_eq!(cli.json()["code"], "ENVIRONMENT_MISMATCH");
}

#[test]
fn a_missing_index_stops_the_server_but_not_the_version_check() {
    let server = hctk_mcp(&["serve", "docs", "--index", "/nonexistent/index.json"]);
    assert_eq!((server.exit_code, server.stdout.as_str()), (2, ""));
    assert!(server.stderr.contains("cargo xtask index build"));

    let stubs = Stubs::new("no-index", "0.7.3");
    let args = ["compat", "check", "--index", "/nonexistent/index.json"];
    assert_eq!(hctk(&args, &[("PATH", stubs.path())]).exit_code, 0);
}

#[test]
fn usage_errors_are_json_when_asked() {
    let cli = hctk(&["docs", "lookup", "--json"], &[]);
    assert_eq!(cli.exit_code, 2);
    assert_eq!(cli.json()["code"], "INVALID_INPUT");
    let text = hctk(&["docs", "lookup"], &[]);
    assert_eq!((text.exit_code, text.stdout.as_str()), (2, ""));
}

/// Every function in the pinned source, and not a sample of them, is tried as a read.
#[test]
fn only_the_reviewed_unyt_functions_load_as_reads() {
    let index: Value = serde_json::from_slice(&std::fs::read(index()).unwrap()).unwrap();
    let functions: Vec<&str> = index["symbols"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|symbol| symbol["kind"] == "zome_function" && symbol["source"] == "unyt-app")
        .map(|symbol| symbol["path"].as_str().unwrap())
        .collect();
    assert!(functions.len() > 100, "only {} found", functions.len());

    let base = std::fs::read_to_string(root().join("profiles/unyt-1.0.toml")).unwrap();
    let (start, rest) = base.split_once("[grant.functions]").unwrap();
    let (_, end) = rest.split_once("[limits]").unwrap();
    let mut loaded: Vec<&str> = Vec::new();
    for function in functions {
        let grant = format!("[grant.functions]\ntransactor = [\"{function}\"]\n\n[limits]");
        match Profile::parse(&format!("{start}{grant}{end}")) {
            Ok(_) => loaded.push(function),
            // Refused for what it is, and not because this test wrote a bad profile.
            Err(error) => assert!(
                error
                    .to_string()
                    .contains(&format!("`{function}` is refused")),
                "{error}"
            ),
        }
    }
    loaded.sort_unstable();
    assert_eq!(loaded, UNYT_READS);
}
