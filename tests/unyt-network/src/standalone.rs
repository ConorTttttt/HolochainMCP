//! Installs Unyt on a standalone conductor with stock commands only, as
//! docs/unyt-standalone.md tells a person to.

use crate::{authorize, unyt_file, UnytAgent, NETWORK_SEED, UNYT_ROLE};
use anyhow::{ensure, Context, Result};
use hctk_test_harness::Sandbox;
use holochain_client::AdminWebsocket;
use std::net::Ipv4Addr;
use std::process::Command;

pub async fn install(sandbox: &Sandbox, app_id: &str, progenitor: &str) -> Result<UnytAgent> {
    let port = sandbox.admin_port().to_string();
    let call = |arguments: &[&str]| -> Result<String> {
        let output = Command::new("hc")
            .args(["client", "call", "--port", &port])
            .args(arguments)
            .output()
            .context("cannot run hc; use `nix develop`")?;
        ensure!(
            output.status.success(),
            "`hc client call {}` failed:\n{}",
            arguments[0],
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let key: String = serde_json::from_str(&call(&["new-agent"])?)?;
    let roles = sandbox.path().join("roles.yaml");
    std::fs::write(
        &roles,
        format!(
            "{UNYT_ROLE}:\n  type: provisioned\n  modifiers:\n    network_seed: {NETWORK_SEED}\n    \
             properties: {{ progenitor_pubkey: {progenitor} }}\n"
        ),
    )?;
    let (happ, roles) = (unyt_file("unyt.happ"), roles.display().to_string());
    let happ = happ.display().to_string();
    // The empty argument is the network seed, which the file of roles already has.
    let named = ["install-app", "--app-id", app_id, "--agent-key", &key];
    call(&[&named[..], &[&happ, "", &roles]].concat())?;
    call(&["enable-app", app_id])?;
    let app_port = sandbox.app_port().to_string();
    // Not tied to the app: `unyt_cli` would then add a port that takes any origin, for good.
    let origin = ["--allowed-origins", "holochain_websocket"];
    call(&[&["add-app-ws", &app_port][..], &origin].concat())?;

    let admin = AdminWebsocket::connect((Ipv4Addr::LOCALHOST, sandbox.admin_port()), None).await?;
    let apps = admin.list_apps(None).await?;
    let app = apps.into_iter().find(|app| app.installed_app_id == app_id);
    let agent = authorize(sandbox, &admin, app.context("the app is installed")?).await?;
    ensure!(agent.key.to_string() == key, "the app has another agent");
    Ok(agent)
}
