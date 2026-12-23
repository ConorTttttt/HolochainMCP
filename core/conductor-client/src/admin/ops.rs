//! `grant create`, `grant create_write`, `grant test` and `token refresh`.
//!
//! All of them have [`Effect::Write`], so `Registry::for_mcp` refuses a registry that
//! holds any of them.

use super::write_key::{check_passphrase, seal, Scope};
use super::{default_write_path, store::Pending, AdminClient, AskPassphrase, BundlePin, PinBundle};
use crate::credentials::check_dna;
use crate::{default_path, AppClient, Credentials};
use async_trait::async_trait;
use hctk_ops::{Ctx, Effect, ErrorCode, OpMeta, Operation, Registry, ToolError};
use hctk_profile::{Environment, Grant};
use holochain_client::{CellId, ExternIO};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// For one request. Committing a grant can run the hApp's `init` first.
const REQUEST: Duration = Duration::from_secs(60);
/// For a whole operation, which makes several requests.
const OPERATION: Duration = Duration::from_secs(120);
/// For one that also waits for a person to type.
const ATTENDED: Duration = Duration::from_secs(15 * 60);

/// Adds the operations that a person runs. For the `hctk` command line only.
pub fn register(
    registry: &mut Registry,
    ask: Arc<dyn AskPassphrase>,
    bundles: Arc<dyn PinBundle>,
) -> Result<(), ToolError> {
    registry.register(GrantCreate)?;
    registry.register(GrantCreateWrite { ask, bundles })?;
    registry.register(GrantTest)?;
    registry.register(TokenRefresh)
}

fn path(cx: &Ctx, given: Option<String>) -> Result<PathBuf, ToolError> {
    given.map_or_else(|| default_path(cx), |path| Ok(path.into()))
}

/// Uses the port asked for, else the one already in use, else the only one.
fn choose_port(
    open: &[u16],
    asked: Option<u16>,
    current: Option<u16>,
    app_id: &str,
) -> Result<u16, ToolError> {
    let list = || {
        let ports: Vec<String> = open.iter().map(u16::to_string).collect();
        format!("Open app ports: {}.", ports.join(", "))
    };
    if let Some(port) = asked {
        return if open.contains(&port) {
            Ok(port)
        } else {
            let message = format!("app `{app_id}` cannot use app port {port}");
            Err(ToolError::invalid_input(message).with_hint(list()))
        };
    }
    match (current.filter(|port| open.contains(port)), open) {
        (Some(port), _) => Ok(port),
        (None, [port]) => Ok(*port),
        (None, []) => Err(ToolError::invalid_input(format!(
            "the conductor has no app port for `{app_id}`"
        ))
        .with_hint("Attach an app interface first, for example with `hc client call add-app-ws`.")),
        (None, _) => Err(
            ToolError::invalid_input(format!("`{app_id}` can use several app ports"))
                .with_hint(format!("{} Pass --app-port.", list())),
        ),
    }
}

/// What a person can see of the credentials. No key, secret or token.
#[derive(Serialize, JsonSchema)]
struct Summary {
    /// The file that `hctk-mcp` reads.
    credentials: String,
    app_id: String,
    app_port: u16,
    dna_hash: String,
    agent: String,
    /// Public half of the scoped key.
    signing_key: String,
    /// Every function that the key can call, by zome.
    functions: BTreeMap<String, Vec<String>>,
}

impl Summary {
    fn new(path: &std::path::Path, credentials: &Credentials) -> Self {
        Self {
            credentials: path.display().to_string(),
            app_id: credentials.app_id.clone(),
            app_port: credentials.app_port,
            dna_hash: credentials.cell_id.dna_hash().to_string(),
            agent: credentials.cell_id.agent_pubkey().to_string(),
            signing_key: credentials.signing_agent().to_string(),
            functions: credentials.functions.clone(),
        }
    }
}

struct GrantCreate;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GrantCreateIn {
    /// The conductor's admin port. Used once and not stored
    admin_port: u16,
    /// Installed app ID, if the profile does not name one
    app_id: Option<String>,
    /// App port, if the conductor has several
    app_port: Option<u16>,
    /// Where to keep the credentials, if not in the default place
    credentials: Option<String>,
    /// Commit another grant and overwrite the existing credentials
    #[serde(default)]
    replace: bool,
    /// Required on a live profile: the profile's name, to confirm the write
    confirm: Option<String>,
}

/// A live profile needs its own name typed out before anything is written.
fn confirm(cx: &Ctx, grant: &Grant, given: Option<&str>) -> Result<(), ToolError> {
    let profile = &cx.profile;
    if profile.environment() != Environment::Live || given == Some(profile.name()) {
        return Ok(());
    }
    let functions: Vec<String> = grant
        .functions
        .iter()
        .map(|(zome, functions)| format!("{zome}: {}", functions.join(", ")))
        .collect();
    Err(ToolError::new(
        ErrorCode::ApprovalRequired,
        format!(
            "`{}` is live. This would write a permanent record to the agent's source chain, \
             letting a new key call {}",
            profile.name(),
            functions.join("; ")
        ),
    )
    .with_hint(format!(
        "If that list is right, run it again with `--confirm {}`.",
        profile.name()
    )))
}

#[async_trait]
impl Operation for GrantCreate {
    type In = GrantCreateIn;
    type Out = Summary;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "grant.create",
            "Create a key that can call only the profile's read functions. Writes one grant to \
             the agent's source chain. Run it once per app, not after each restart. In a zome named \
             `transactor`, Unyt's, only its 18 reviewed reads are allowed, whatever the hApp.",
            Effect::Write,
            OPERATION,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: GrantCreateIn) -> Result<Summary, ToolError> {
        let profile = &cx.profile;
        let (grant, app_id) = requested(cx, input.app_id)?;
        confirm(cx, grant, input.confirm.as_deref())?;
        let path = path(cx, input.credentials)?;
        if path.exists() && !input.replace {
            return Err(ToolError::invalid_input(format!(
                "credentials already exist at {}",
                path.display()
            ))
            .with_hint(
                "After a conductor restart, run `hctk token refresh` instead. To commit \
                 another grant anyway, pass --replace.",
            ));
        }

        // Everything that can fail comes before the grant, which cannot be undone.
        let (admin, cell_id) = open_cell(cx, input.admin_port, &app_id, &grant.role).await?;
        let ports = admin.app_ports(&app_id).await?;
        let app_port = choose_port(&ports, input.app_port, None, &app_id)?;
        let pending = Pending::open(&path)?;
        let app_token = admin.issue_token(&app_id).await?;

        let signing = admin.authorise(&cell_id, &grant.functions).await?;
        let credentials = Credentials {
            profile: profile.name().to_owned(),
            environment: profile.environment().as_str().to_owned(),
            app_id,
            app_port,
            cell_id,
            functions: grant.functions.clone(),
            signing_key: signing.keypair,
            cap_secret: signing.cap_secret,
            app_token,
        };
        pending
            .save(&credentials.to_json(), input.replace)
            .map_err(|e| key_lost(&path, &e))?;
        Ok(Summary::new(&path, &credentials))
    }
}

/// The profile's grant, and the app that it is for.
fn requested(cx: &Ctx, app_id: Option<String>) -> Result<(&Grant, String), ToolError> {
    let profile = &cx.profile;
    let grant = profile.grant.as_ref().ok_or_else(|| {
        ToolError::invalid_input(format!("profile `{}` has no [grant]", profile.name()))
            .with_hint("List the read functions under [grant.functions].")
    })?;
    let app_id = app_id.or_else(|| grant.app_id.clone()).ok_or_else(|| {
        ToolError::invalid_input("the profile does not name an app").with_hint("Pass --app-id.")
    })?;
    Ok((grant, app_id))
}

/// Finds the cell, and checks that a grant may be written to its chain.
async fn open_cell(
    cx: &Ctx,
    admin_port: u16,
    app_id: &str,
    role: &str,
) -> Result<(AdminClient, CellId), ToolError> {
    let admin = AdminClient::connect(admin_port, REQUEST).await?;
    let cell_id = admin.cell(app_id, role).await?;
    check_dna(cx, &cell_id)?;
    if admin.chain(&cell_id).await?.closed {
        return Err(ToolError::new(
            ErrorCode::PolicyDenied,
            format!("the source chain of `{app_id}` is closed, so nothing can be granted"),
        )
        .with_hint("Peers warrant an agent that writes to a closed chain."));
    }
    Ok((admin, cell_id))
}

fn key_lost(path: &std::path::Path, error: &std::io::Error) -> ToolError {
    ToolError::invalid_input(format!(
        "the grant was committed, but {} could not be saved: {error}",
        path.display()
    ))
    .with_hint("Its key is lost, so nobody can use that grant. Create another.")
}

struct GrantCreateWrite {
    ask: Arc<dyn AskPassphrase>,
    bundles: Arc<dyn PinBundle>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GrantCreateWriteIn {
    /// The conductor's admin port. Used once and not stored
    admin_port: u16,
    /// Installed app ID, if the profile does not name one
    app_id: Option<String>,
    /// Directory of a bundle whose writes the key may approve. Repeat it for each one.
    /// A bundle that is built again with changes needs a new key
    #[serde(default)]
    bundle: Vec<String>,
    /// Where to keep the sealed key, if not in the default place
    write_key: Option<String>,
    /// Commit another grant and overwrite the existing key
    #[serde(default)]
    replace: bool,
}

/// No secret, and no way to use the key without its passphrase.
#[derive(Serialize, JsonSchema)]
struct WriteSummary {
    /// The file that `hctk approve` opens with the passphrase.
    write_key: String,
    app_id: String,
    dna_hash: String,
    agent: String,
    /// Public half of the write key.
    signing_key: String,
    /// Every function that the key can call, by zome.
    functions: BTreeMap<String, Vec<String>>,
    /// The only bundles whose writes it can approve.
    bundles: Vec<BundlePin>,
}

#[async_trait]
impl Operation for GrantCreateWrite {
    type In = GrantCreateWriteIn;
    type Out = WriteSummary;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "grant.create_write",
            "Create a second key, sealed with a passphrase, that can call only the profile's \
             write functions, for the bundles that --bundle names. `hctk approve` uses it. \
             Writes one grant to the agent's source chain. Refused on a live profile, and for any function of a zome named `transactor`.",
            Effect::Write,
            ATTENDED,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: GrantCreateWriteIn) -> Result<WriteSummary, ToolError> {
        let profile = &cx.profile;
        if profile.environment() == Environment::Live {
            return Err(ToolError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "`{}` is live, and hctk holds no key that writes there",
                    profile.name()
                ),
            ));
        }
        let (grant, app_id) = requested(cx, input.app_id)?;
        if grant.write_functions.is_empty() {
            return Err(ToolError::invalid_input(format!(
                "profile `{}` has no write functions",
                profile.name()
            ))
            .with_hint("List them under [grant.write_functions]."));
        }
        if input.bundle.is_empty() {
            return Err(ToolError::invalid_input(
                "a write key needs at least one bundle, or it could approve nothing",
            )
            .with_hint("Pass --bundle with the directory that `hctk happ build` wrote."));
        }
        let path = match input.write_key {
            Some(path) => path.into(),
            None => default_write_path(cx)?,
        };
        if path.exists() && !input.replace {
            return Err(ToolError::invalid_input(format!(
                "a write key already exists at {}",
                path.display()
            ))
            .with_hint(
                "It outlasts a conductor restart. To commit another grant, pass --replace.",
            ));
        }
        let (admin, cell_id) = open_cell(cx, input.admin_port, &app_id, &grant.role).await?;
        let dna_hash = cell_id.dna_hash().to_string();
        let mut bundles: Vec<BundlePin> = Vec::new();
        for directory in &input.bundle {
            let pin = self.bundles.pin(cx, directory.as_ref(), &dna_hash)?;
            if !bundles.contains(&pin) {
                bundles.push(pin);
            }
        }
        let mut review = format!(
            "New write key for `{app_id}` ({}), agent {}.\nIt will be able to call:\n",
            profile.environment(),
            cell_id.agent_pubkey()
        );
        for (zome, functions) in &grant.write_functions {
            review.push_str(&format!("  {zome}: {}\n", functions.join(", ")));
        }
        review.push_str("It will approve writes of these bundles only:\n");
        for pin in &bundles {
            review.push_str(&format!("  {}: SHA-256 {}\n", pin.name, pin.sha256));
        }
        let passphrase = self.ask.ask(&review, true).await?;
        check_passphrase(&passphrase)?;

        // Last, because it cannot be undone.
        let pending = Pending::open(&path)?;
        let functions = &grant.write_functions;
        let signing = admin.authorise(&cell_id, functions).await?;
        let scope = Scope {
            app_id: &app_id,
            cell_id: &cell_id,
            functions,
            bundles: &bundles,
        };
        let text = seal(cx, &scope, &signing, &passphrase)?;
        pending
            .save(&text, input.replace)
            .map_err(|e| key_lost(&path, &e))?;
        Ok(WriteSummary {
            write_key: path.display().to_string(),
            app_id,
            dna_hash,
            agent: cell_id.agent_pubkey().to_string(),
            signing_key: signing.signing_agent_key.to_string(),
            functions: functions.clone(),
            bundles,
        })
    }
}

struct TokenRefresh;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TokenRefreshIn {
    /// The conductor's admin port. Used once and not stored
    admin_port: u16,
    /// App port, if it changed and the conductor has several
    app_port: Option<u16>,
    /// The credentials file, if not in the default place
    credentials: Option<String>,
}

#[async_trait]
impl Operation for TokenRefresh {
    type In = TokenRefreshIn;
    type Out = Summary;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "token.refresh",
            "Replace the app token after a conductor restart. Keeps the key and its grant, and \
             writes nothing to the source chain.",
            Effect::Write,
            OPERATION,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: TokenRefreshIn) -> Result<Summary, ToolError> {
        let path = path(cx, input.credentials)?;
        let mut credentials = Credentials::load(&path, cx)?;
        let app_id = credentials.app_id.clone();

        let admin = AdminClient::connect(input.admin_port, REQUEST).await?;
        // The grant is what matters here. Without it, a new token opens a connection
        // on which every call is refused.
        let keys = admin.granted_keys(&app_id, &credentials.cell_id).await?;
        if !keys.contains(&credentials.signing_agent()) {
            return Err(ToolError::new(
                ErrorCode::ZomeCallUnauthorised,
                format!(
                    "this conductor has no grant for the key in {}",
                    path.display()
                ),
            )
            .with_hint(
                "The grant was revoked, or the app was reinstalled. Run `hctk grant create` \
                 with --replace.",
            ));
        }
        let ports = admin.app_ports(&app_id).await?;
        let current = Some(credentials.app_port);
        credentials.app_port = choose_port(&ports, input.app_port, current, &app_id)?;
        let pending = Pending::open(&path)?;
        let fresh = admin.issue_token(&app_id).await?;
        let old = std::mem::replace(&mut credentials.app_token, fresh);
        pending.save(&credentials.to_json(), true).map_err(|e| {
            ToolError::invalid_input(format!("cannot save {}: {e}", path.display()))
        })?;
        // After a restart the conductor has already forgotten it, so failing is fine.
        let _ = admin.revoke_token(old).await;
        Ok(Summary::new(&path, &credentials))
    }
}

struct GrantTest;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GrantTestIn {
    /// Zome name
    zome: String,
    /// Function name. It really is called, if the grant allows it
    function: String,
    /// The function's argument as JSON [default: null]
    payload: Option<Value>,
    /// The credentials file, if not in the default place
    credentials: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct GrantTestOut {
    allowed: bool,
    /// What the function returned. Absent if it has no JSON form, such as a hash.
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<Value>,
}

/// Uses the stored credentials alone, exactly as a server does.
///
/// It has [`Effect::Write`] because it calls any function by name, and only the
/// grant knows which of them write.
#[async_trait]
impl Operation for GrantTest {
    type In = GrantTestIn;
    type Out = GrantTestOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "grant.test",
            "Call one function with the stored key, to see whether the conductor allows it.",
            Effect::Write,
            OPERATION,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: GrantTestIn) -> Result<GrantTestOut, ToolError> {
        let credentials = Credentials::load(&path(cx, input.credentials)?, cx)?;
        let payload = ExternIO::encode(input.payload.unwrap_or(Value::Null))
            .map_err(|e| ToolError::invalid_input(format!("cannot encode the payload: {e}")))?;
        let app = AppClient::connect(&credentials, REQUEST).await?;
        let output = app
            .call_raw(
                &input.zome,
                &input.function,
                Effect::Write,
                payload,
                REQUEST,
            )
            .await?;
        Ok(GrantTestOut {
            allowed: true,
            output: output.decode().ok(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hctk_profile::Profile;
    use zeroize::Zeroizing;

    struct Nobody;

    #[async_trait]
    impl AskPassphrase for Nobody {
        async fn ask(&self, _: &str, _: bool) -> Result<Zeroizing<String>, ToolError> {
            panic!("asked for a passphrase")
        }
    }

    impl PinBundle for Nobody {
        fn pin(&self, _: &Ctx, _: &std::path::Path, _: &str) -> Result<BundlePin, ToolError> {
            panic!("asked for a bundle")
        }
    }

    #[test]
    fn mcp_refuses_every_operation_here() {
        let mut all = Registry::new();
        register(&mut all, Arc::new(Nobody), Arc::new(Nobody)).unwrap();
        let names: Vec<String> = all.iter().map(|op| op.meta().name.to_string()).collect();
        assert_eq!(
            names,
            [
                "grant.create",
                "grant.create_write",
                "grant.test",
                "token.refresh"
            ]
        );
        for name in &names {
            let mut one = Registry::new();
            one.register_dyn(all.get(name).unwrap().clone()).unwrap();
            let error = one.for_mcp().err().expect("must refuse");
            assert_eq!(error.code, ErrorCode::PolicyDenied, "{name}");
            assert!(error.message.contains(name.as_str()), "{error}");
        }
    }

    #[test]
    fn the_app_port_is_never_guessed() {
        let choose = |open: &[u16], asked, current| choose_port(open, asked, current, "app").ok();
        assert_eq!(choose(&[1], None, None), Some(1));
        assert_eq!(choose(&[1, 2], None, None), None);
        assert_eq!(choose(&[], None, None), None);
        assert_eq!(choose(&[1, 2], Some(2), None), Some(2));
        assert_eq!(choose(&[1, 2], Some(3), None), None);
        assert_eq!(choose(&[1, 2], None, Some(2)), Some(2));
        assert_eq!(choose(&[1], None, Some(2)), Some(1));
    }

    #[tokio::test]
    async fn a_live_profile_must_be_confirmed_by_name() {
        let dna = holo_hash::DnaHash::from_raw_32(vec![1; 32]);
        let text = include_str!("../../../../profiles/unyt-1.0.toml")
            .replace("\"sandbox\"", "\"live\"")
            .replace("\"unyt-app-dev://\"", "\"https://link.unyt.co\"")
            .replace("[unyt]", &format!("[unyt]\ndna_hash = \"{dna}\""));
        let cx = Ctx::new(Profile::parse(&text).unwrap());
        let input = |confirm: Option<&str>| GrantCreateIn {
            admin_port: 1, // Nothing listens here.
            app_id: Some("app".into()),
            app_port: None,
            credentials: Some("/nonexistent/hctk.json".into()),
            replace: false,
            confirm: confirm.map(str::to_owned),
        };
        for given in [None, Some("yes")] {
            let error = GrantCreate.run(&cx, input(given)).await.err().unwrap();
            assert_eq!(error.code, ErrorCode::ApprovalRequired);
            assert!(error.message.contains("get_ledger"), "{error}");
        }
        let error = GrantCreate.run(&cx, input(Some("unyt-1.0"))).await;
        assert_eq!(error.err().unwrap().code, ErrorCode::ConductorUnavailable);

        // No confirmation is enough for a key that writes.
        let input = GrantCreateWriteIn {
            admin_port: 1,
            app_id: Some("app".into()),
            bundle: vec!["/nonexistent/bundle".into()],
            write_key: Some("/nonexistent/write.json".into()),
            replace: false,
        };
        let error = GrantCreateWrite {
            ask: Arc::new(Nobody),
            bundles: Arc::new(Nobody),
        };
        let error = error.run(&cx, input).await;
        assert_eq!(error.err().unwrap().code, ErrorCode::PolicyDenied);
    }
}
