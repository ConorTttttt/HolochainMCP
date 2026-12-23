//! The read-only boundary, as the conductor enforces it.
//!
//! Each test runs its own sandbox conductor. Run them inside `nix develop`.

use base64::prelude::{Engine, BASE64_STANDARD};
use hctk_conductor_client::AppClient;
use hctk_e2e::{Setup, TIMEOUT, ZOME};
use hctk_ops::{Effect, ErrorCode, Retry};
use holochain_client::{AppWebsocket, ClientAgentSigner};
use holochain_zome_types::prelude::GrantConstraint;
use serde_json::json;
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;

/// The listed read works and the unlisted write does not, through the command
/// line and through the client that a server uses. The chain does not grow.
async fn assert_boundary_holds(setup: &Setup) {
    let before = setup.chain().await;

    let read = setup.call("ping_read", "null");
    assert_eq!(read.exit_code, 0, "{}", read.stdout);
    let expected = json!({ "allowed": true, "output": "pong" });
    assert_eq!(read.json()["result"], expected);

    let write = setup.call("write_note", "\"never written\"");
    assert_eq!(write.exit_code, 6, "{}", write.stdout);
    let error = write.json();
    assert_eq!(error["code"], "ZOME_CALL_UNAUTHORISED");
    assert_eq!(error["retry"], "never");
    assert_eq!(error["context"]["reason"], "BadCapGrant");
    assert_eq!(error["context"]["function"], "write_note");
    setup.assert_no_secrets(&write);

    let app = AppClient::connect(&setup.load(), TIMEOUT).await.unwrap();
    let read = Effect::ReadNetwork;
    let pong: String = app
        .call(ZOME, "ping_read", read, (), TIMEOUT)
        .await
        .unwrap();
    assert_eq!(pong, "pong");
    let error = app
        .call::<_, Vec<u8>>(ZOME, "write_note", Effect::Write, "no", TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::ZomeCallUnauthorised);

    assert_eq!(setup.chain().await, before);
}

#[tokio::test]
async fn the_conductor_refuses_an_unlisted_write() {
    let setup = Setup::start().await;
    let created = setup.admin_command(["grant", "create"]);
    assert_eq!(created.exit_code, 0, "{}", created.stdout);
    let functions = &created.json()["result"]["functions"];
    assert_eq!(
        functions,
        &json!({ ZOME: ["ping_read", "chain_summary", "has_action", "slow_read"] })
    );
    setup.assert_no_secrets(&created);
    let metadata = std::fs::metadata(&setup.credentials).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    let text = std::fs::read_to_string(&setup.credentials).unwrap();
    assert!(!text.contains("admin"));
    assert!(!text.contains(&setup.sandbox.admin_port().to_string()));

    assert_boundary_holds(&setup).await;

    // A second run must not add a second grant.
    let before = setup.chain().await;
    let again = setup.admin_command(["grant", "create"]);
    assert_eq!(again.exit_code, 2, "{}", again.stdout);
    assert!(again.json()["hint"].as_str().unwrap().contains("refresh"));
    assert_eq!(setup.chain().await, before);
    assert_eq!(setup.grants().await, 1);
}

#[tokio::test]
async fn a_restart_needs_a_new_token_and_not_a_new_grant() {
    let mut setup = Setup::start().await;
    let created = setup.admin_command(["grant", "create"]);
    assert_eq!(created.exit_code, 0, "{}", created.stdout);
    let before = setup.stored();
    let chain = setup.chain().await;

    setup.sandbox.stop().unwrap();
    let down = setup.call("ping_read", "null");
    assert_eq!(down.exit_code, 4, "{}", down.stdout);
    assert_eq!(down.json()["code"], "CONDUCTOR_UNAVAILABLE");
    assert_eq!(down.json()["retry"], "after_backoff");
    assert!(down.json()["context"].get("reason").is_none());

    setup.sandbox.resume().await.unwrap();
    let stale = setup.call("ping_read", "null");
    assert_eq!(stale.exit_code, 4, "{}", stale.stdout);
    let error = stale.json();
    assert_eq!(error["code"], "CONDUCTOR_UNAVAILABLE");
    assert_eq!(error["context"]["reason"], "app_token_rejected");
    assert_eq!(error["retry"], "after_change");
    assert!(error["hint"].as_str().unwrap().contains("token refresh"));
    let error = AppClient::connect(&setup.load(), TIMEOUT)
        .await
        .unwrap_err();
    assert_eq!(error.retry, Retry::AfterChange);

    let refreshed = setup.admin_command(["token", "refresh"]);
    assert_eq!(refreshed.exit_code, 0, "{}", refreshed.stdout);
    setup.assert_no_secrets(&refreshed);
    let mut after = setup.stored();
    assert_ne!(after["app_token"], before["app_token"]);
    after["app_token"] = before["app_token"].clone();
    assert_eq!(after, before, "only the token may change");

    assert_boundary_holds(&setup).await;
    assert_eq!(setup.chain().await, chain);
    assert_eq!(setup.grants().await, 1);
}

/// Also shows that the fixture's writes work for a key that may call them, so the
/// refusals above come from the grant and not from a broken function.
#[tokio::test]
async fn nothing_is_granted_on_a_closed_chain() {
    let mut setup = Setup::start().await;
    let narrow = std::fs::read_to_string(&setup.profile).unwrap();
    let wide = narrow.replace("[\"ping_read\"", "[\"write_note\", \"close_chain\"");
    assert_ne!(narrow, wide);
    setup.profile = setup.sandbox.path().join("wide.toml");
    std::fs::write(&setup.profile, wide).unwrap();

    let created = setup.admin_command(["grant", "create"]);
    assert_eq!(created.exit_code, 0, "{}", created.stdout);
    let granted = setup.chain().await;
    assert!(!granted.closed);
    let written = setup.call("write_note", "\"written\"");
    assert_eq!(written.exit_code, 0, "{}", written.stdout);
    assert!(setup.chain().await.length > granted.length);
    let ended = setup.call("close_chain", "null");
    assert_eq!(ended.exit_code, 0, "{}", ended.stdout);

    let closed = setup.chain().await;
    assert!(closed.closed);
    // The conductor refuses this itself, which matters to `hctk approve`: it has no
    // admin port, so it cannot look at the chain first.
    let late = setup.call("write_note", "\"after the end\"");
    assert_ne!(late.exit_code, 0, "{}", late.stdout);
    assert_eq!(setup.chain().await, closed);
    std::fs::remove_file(&setup.credentials).unwrap();
    let refused = setup.admin_command(["grant", "create"]);
    assert_eq!(refused.exit_code, 6, "{}", refused.stdout);
    assert_eq!(refused.json()["code"], "POLICY_DENIED");
    assert!(!setup.credentials.exists());
    assert_eq!(setup.chain().await, closed);
}

/// A gap in the conductor, and not a boundary of ours: this one app request commits a
/// record with the app token alone. `cargo xtask check-pins` keeps the request out of
/// shipped code, and the credentials file must stay out of an assistant's reach.
///
/// If this fails because the chain did not grow, Holochain has closed the gap. Then
/// change the assertion, and section 2 of the Phase 1 plan with it.
#[tokio::test]
async fn the_app_token_alone_still_commits_a_direct_signal_grant() {
    let setup = Setup::start().await;
    let created = setup.admin_command(["grant", "create"]);
    assert_eq!(created.exit_code, 0, "{}", created.stdout);
    let stored = setup.stored();
    let token = BASE64_STANDARD
        .decode(stored["app_token"].as_str().unwrap())
        .unwrap();
    let before = setup.chain().await;

    let port = u16::try_from(stored["app_port"].as_u64().unwrap()).unwrap();
    // It holds no key at all.
    let signer = ClientAgentSigner::default();
    let app = AppWebsocket::connect((Ipv4Addr::LOCALHOST, port), token, signer.into(), None)
        .await
        .unwrap();
    let cell = setup.load().cell_id().clone();
    let answer = app
        .grant_direct_signal_capability(cell, "hctk-e2e".into(), GrantConstraint::Unrestricted)
        .await;
    let grown = setup.chain().await.length - before.length;
    println!("GrantDirectSignalCapability: {answer:?}, chain grew by {grown}");
    assert!(answer.is_ok(), "the conductor refused it: {answer:?}");
    assert_eq!(grown, 1, "the chain did not grow by one record");
}
