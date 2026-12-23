//! Unyt on a conductor of its own, set up as docs/unyt-standalone.md says: stock programs,
//! the configuration in `contrib/standalone`, and Lair in its own process.

use hctk_conductor_client::admin::AdminClient;
use hctk_e2e::*;
use holochain_client::AdminWebsocket;
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::process::Command;
use std::time::{Duration, Instant};

const NAME: &str = "standalone";

/// Audits the whole chain, without a checkpoint, until the network has seen all of it.
async fn full_audit(run: impl Fn(&[&str]) -> CliOutput, length: u64) -> Value {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let output = run(&["unyt", "audit", "--full"]);
        let audit = output.json()["result"].take();
        let read = audit["reading"]["records_read"].as_u64();
        if audit["complete"] == true && read == Some(length) {
            assert_eq!(output.exit_code, 0, "{audit}");
            assert_eq!(audit["reading"]["checkpoint"], "ignored", "{audit}");
            assert_eq!(audit["findings"], json!([]), "{audit}");
            assert_eq!(audit["unread"], json!([]), "{audit}");
            assert_eq!(audit["not_checked"], json!([]), "{audit}");
            return audit;
        }
        assert!(Instant::now() < deadline, "{length} records, but {audit}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::test]
async fn a_standalone_account_audits_clean_before_and_after_a_restart() {
    let mut network = UnytNetwork::start_with_standalone(&["progenitor", "trader"], NAME)
        .await
        .unwrap();
    // It pays, and is paid.
    network.exchange(NAME, "trader", "out").await.unwrap();
    network.exchange("trader", NAME, "in").await.unwrap();

    let credentials = grant(&network, network.agent(NAME));
    let state = network.sandbox(NAME).path().join("state");
    let run = |arguments: &[&str]| {
        let mut all = arguments.to_vec();
        all.extend(["--credentials", credentials.to_str().unwrap()]);
        all.extend(["--profile", UNYT_PROFILE, "--json"]);
        hctk(&all, &[("XDG_STATE_HOME", state.to_str().unwrap())])
    };
    let port = network.agent(NAME).admin_port;
    let cell = network.agent(NAME).cell().clone();
    let chain = || async {
        let admin = AdminClient::connect(port, TIMEOUT).await.unwrap();
        admin.chain(&cell).await.unwrap()
    };

    let before = chain().await;
    let length = before.length as u64;
    let audit = full_audit(run, length).await;
    let balance = run(&["unyt", "balance"]).json()["result"].take();
    // 10 out and 10 in, less 1% of what it sent. The service unit is back to nothing.
    assert_eq!(balance["balance"], json!({ "0": "-0.1" }));
    assert_eq!(balance["fees_owed"], json!({ "0": "0.1" }));

    // A page in a browser is turned away, although it can reach the port.
    let page = Some("https://example.com".to_owned());
    let refused = AdminWebsocket::connect((Ipv4Addr::LOCALHOST, port), page).await;
    assert!(refused.is_err(), "any web page can open the admin port");

    network.restart(NAME).await.unwrap();
    let stale = run(&["unyt", "balance"]);
    assert_ne!(stale.exit_code, 0, "the old token still works");
    let refreshed = run(&["token", "refresh", &port.to_string()]);
    assert_eq!(refreshed.exit_code, 0, "{}", refreshed.stdout);
    let again = full_audit(run, length).await;
    for field in ["findings", "not_checked", "unread", "complete"] {
        assert_eq!(again[field], audit[field], "{field}");
    }
    let kept = run(&["unyt", "balance"]).json()["result"].take();
    assert_eq!(kept["balance"], balance["balance"]);
    assert_eq!(
        chain().await,
        before,
        "reading or restarting wrote something"
    );

    // Unyt's own program signs through this Lair, so it needs no grant. A person can use it
    // to submit a transaction, which hctk never does.
    let ports = || async {
        let admin = AdminWebsocket::connect((Ipv4Addr::LOCALHOST, port), None).await;
        admin.unwrap().list_app_interfaces().await.unwrap().len()
    };
    let sandbox = network.sandbox(NAME);
    let unyt = Command::new(unyt_file("unyt_cli"))
        .args(["--admin-port", &port.to_string()])
        .args(["--app-port", &sandbox.app_port().to_string()])
        .args(["--app-id", NAME])
        .arg("--conductor-config")
        .arg(sandbox.config())
        .arg("--lair-passphrase-file")
        .arg(sandbox.passphrase())
        .args(["zome_call", "ledger"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&unyt.stdout);
    let problem = String::from_utf8_lossy(&unyt.stderr);
    assert!(unyt.status.success(), "{text}\n{problem}");
    assert!(text.contains("Fuel(-0.1)"), "{text}");
    assert_eq!(chain().await, before, "unyt_cli wrote a grant");
    assert_eq!(ports().await, 1, "unyt_cli opened another app port");
}
