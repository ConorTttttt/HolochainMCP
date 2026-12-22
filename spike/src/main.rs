use anyhow::{bail, Context, Result};
use holochain_client::{
    AdminWebsocket, AgentSigner, AppWebsocket, AuthorizeSigningCredentialsPayload, CellInfo,
    ClientAgentSigner, ExternIO, GrantedFunctions,
    IssueAppAuthenticationTokenPayload, ZomeCallTarget,
};
use holochain_zome_types::prelude::{FunctionName, ZomeName};
use std::collections::HashSet;
use std::io::{self, Write};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let admin = AdminWebsocket::connect("localhost:9000", None)
        .await
        .context("failed to connect to admin interface on :9000")?;

    let apps = admin.list_apps(None).await?;
    let app = apps
        .into_iter()
        .find(|a| a.installed_app_id == "fixture")
        .context("app 'fixture' not found")?;

    let cell_id = app
        .cell_info
        .get("fixture")
        .and_then(|cells| cells.first())
        .and_then(|info| match info {
            CellInfo::Provisioned(c) => Some(c.cell_id.clone()),
            _ => None,
        })
        .context("provisioned cell for role 'fixture' not found")?;

    let mut allowed = HashSet::new();
    allowed.insert((
        ZomeName::from("fixture_coordinator"),
        FunctionName::from("ping_read"),
    ));

    let credentials = admin
        .authorize_signing_credentials(AuthorizeSigningCredentialsPayload {
            cell_id: cell_id.clone(),
            functions: Some(GrantedFunctions::Listed(allowed)),
        })
        .await
        .context("failed to authorise scoped signing credentials")?;

    // Request a reusable, non-expiring token so expiry/single-use cannot skew the restart test.
    let mut token_req =
        IssueAppAuthenticationTokenPayload::for_installed_app_id("fixture".to_string());
    token_req.expiry_seconds = 0;
    token_req.single_use = false;

    let old_token = admin.issue_app_auth_token(token_req).await?.token;

    let signer = ClientAgentSigner::default();
    signer.add_credentials(cell_id.clone(), credentials);
    let signer: Arc<dyn AgentSigner + Send + Sync> = Arc::new(signer);

    // Baseline check before restart
    let app_ws = AppWebsocket::connect(
        "localhost:9001",
        old_token.clone(),
        Arc::clone(&signer),
        None,
    )
    .await?;

    let pong: String = app_ws
        .call_zome(
            ZomeCallTarget::CellId(cell_id.clone()),
            ZomeName::from("fixture_coordinator"),
            FunctionName::from("ping_read"),
            ExternIO::encode(())?,
        )
        .await?
        .decode()?;
    println!("BEFORE RESTART: ping_read -> {pong:?}");

    drop(app_ws);
    drop(admin);

    print!("\n>>> Restart the sandbox in Terminal 1, wait for 'Conductor launched', then press Enter here: ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;

    // Check 1: Does the old app auth token survive restart?
    match AppWebsocket::connect(
        "localhost:9001",
        old_token,
        Arc::clone(&signer),
        None,
    )
    .await
    {
        Ok(ws) => {
            let res: String = ws
                .call_zome(
                    ZomeCallTarget::CellId(cell_id.clone()),
                    ZomeName::from("fixture_coordinator"),
                    FunctionName::from("ping_read"),
                    ExternIO::encode(())?,
                )
                .await?
                .decode()?;
            println!("RESULT 1 (TOKEN): SURVIVED restart! ping_read -> {res:?}");
        }
        Err(err) => {
            println!("RESULT 1 (TOKEN): INVALIDATED on restart (as expected): {err}");
        }
    }

    // Check 2: With only a fresh token (NO new cap grant), does the original scoped key still work?
    let admin = AdminWebsocket::connect("localhost:9000", None)
        .await
        .context("failed to reconnect to admin interface on :9000")?;

    let fresh_token = admin
        .issue_app_auth_token(IssueAppAuthenticationTokenPayload::for_installed_app_id(
            "fixture".to_string(),
        ))
        .await?
        .token;

    let app_ws = AppWebsocket::connect(
        "localhost:9001",
        fresh_token,
        Arc::clone(&signer),
        None,
    )
    .await?;

    let pong: String = app_ws
        .call_zome(
            ZomeCallTarget::CellId(cell_id.clone()),
            ZomeName::from("fixture_coordinator"),
            FunctionName::from("ping_read"),
            ExternIO::encode(())?,
        )
        .await?
        .decode()?;
    println!("RESULT 2 (GRANT): SURVIVED restart! ping_read -> {pong:?}");

    // Confirm write is still refused after restart
    match app_ws
        .call_zome(
            ZomeCallTarget::CellId(cell_id),
            ZomeName::from("fixture_coordinator"),
            FunctionName::from("write_note"),
            ExternIO::encode("still refused".to_string())?,
        )
        .await
    {
        Ok(val) => bail!("FAIL: conductor allowed write after restart: {val:?}"),
        Err(err) => println!("RESULT 3 (SCOPE): Write still refused after restart: {err}"),
    }

    Ok(())
}
