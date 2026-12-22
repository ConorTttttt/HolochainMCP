//! The read-only boundary, as the conductor enforces it.
//!
//! Each test runs its own sandbox conductor. Run them inside `nix develop`.

use hctk_conductor_client::{admin::AdminClient, admin::ChainState, AppClient, Credentials};
use hctk_e2e::{hctk, CliOutput};
use hctk_ops::{Ctx, Effect, ErrorCode, Retry};
use hctk_profile::Profile;
use hctk_test_harness::{fixture_dir, Sandbox, APP_ID, ROLE};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

const ZOME: &str = "fixture_coordinator";
const TIMEOUT: Duration = Duration::from_secs(30);

/// A sandbox, a profile and a place for the credentials.
struct Setup {
    sandbox: Sandbox,
    profile: PathBuf,
    credentials: PathBuf,
}

impl Setup {
    async fn start() -> Self {
        let sandbox = Sandbox::start().await.expect("a sandbox");
        let credentials = sandbox.path().join("credentials/fixture.json");
        Self {
            sandbox,
            profile: fixture_dir().join("profile.toml"),
            credentials,
        }
    }

    fn hctk(&self, args: &[&str]) -> CliOutput {
        let mut all = args.to_vec();
        all.extend(["--credentials", self.credentials.to_str().unwrap()]);
        all.extend(["--profile", self.profile.to_str().unwrap(), "--json"]);
        hctk(&all, &[])
    }

    fn admin_command(&self, command: [&str; 2]) -> CliOutput {
        let port = self.sandbox.admin_port().to_string();
        self.hctk(&[command[0], command[1], &port])
    }

    fn call(&self, function: &str, payload: &str) -> CliOutput {
        self.hctk(&["grant", "test", ZOME, function, "--payload", payload])
    }

    fn load(&self) -> Credentials {
        let profile = Profile::load(&self.profile).unwrap();
        Credentials::load(&self.credentials, &Ctx::new(profile)).unwrap()
    }

    fn stored(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(&self.credentials).unwrap()).unwrap()
    }

    async fn admin(&self) -> AdminClient {
        AdminClient::connect(self.sandbox.admin_port(), TIMEOUT)
            .await
            .unwrap()
    }

    async fn chain(&self) -> ChainState {
        let admin = self.admin().await;
        let cell = admin.cell(APP_ID, ROLE).await.unwrap();
        admin.chain(&cell).await.unwrap()
    }

    async fn grants(&self) -> usize {
        let admin = self.admin().await;
        let cell = admin.cell(APP_ID, ROLE).await.unwrap();
        admin.granted_keys(APP_ID, &cell).await.unwrap().len()
    }

    /// The listed read works and the unlisted write does not, through the command
    /// line and through the client that a server uses. The chain does not grow.
    async fn assert_boundary_holds(&self) {
        let before = self.chain().await;

        let read = self.call("ping_read", "null");
        assert_eq!(read.exit_code, 0, "{}", read.stdout);
        let expected = json!({ "allowed": true, "output": "pong" });
        assert_eq!(read.json()["result"], expected);

        let write = self.call("write_note", "\"never written\"");
        assert_eq!(write.exit_code, 6, "{}", write.stdout);
        let error = write.json();
        assert_eq!(error["code"], "ZOME_CALL_UNAUTHORISED");
        assert_eq!(error["retry"], "never");
        assert_eq!(error["context"]["reason"], "BadCapGrant");
        assert_eq!(error["context"]["function"], "write_note");
        self.assert_no_secrets(&write);

        let app = AppClient::connect(&self.load(), TIMEOUT).await.unwrap();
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

        assert_eq!(self.chain().await, before);
    }

    fn assert_no_secrets(&self, output: &CliOutput) {
        let stored = self.stored();
        for field in ["signing_key", "cap_secret", "app_token"] {
            let secret = stored[field].as_str().unwrap();
            assert!(!output.stdout.contains(secret), "{field} on stdout");
            assert!(!output.stderr.contains(secret), "{field} on stderr");
        }
    }
}

#[tokio::test]
async fn the_conductor_refuses_an_unlisted_write() {
    let setup = Setup::start().await;
    let created = setup.admin_command(["grant", "create"]);
    assert_eq!(created.exit_code, 0, "{}", created.stdout);
    let functions = &created.json()["result"]["functions"];
    assert_eq!(functions, &json!({ ZOME: ["ping_read"] }));
    setup.assert_no_secrets(&created);
    let metadata = std::fs::metadata(&setup.credentials).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    let text = std::fs::read_to_string(&setup.credentials).unwrap();
    assert!(!text.contains("admin"));
    assert!(!text.contains(&setup.sandbox.admin_port().to_string()));

    setup.assert_boundary_holds().await;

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

    setup.assert_boundary_holds().await;
    assert_eq!(setup.chain().await, chain);
    assert_eq!(setup.grants().await, 1);
}

/// Also shows that the fixture's writes work for a key that may call them, so the
/// refusals above come from the grant and not from a broken function.
#[tokio::test]
async fn nothing_is_granted_on_a_closed_chain() {
    let mut setup = Setup::start().await;
    let narrow = std::fs::read_to_string(&setup.profile).unwrap();
    let wide = narrow.replace("[\"ping_read\"]", "[\"write_note\", \"close_chain\"]");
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
    std::fs::remove_file(&setup.credentials).unwrap();
    let refused = setup.admin_command(["grant", "create"]);
    assert_eq!(refused.exit_code, 6, "{}", refused.stdout);
    assert_eq!(refused.json()["code"], "POLICY_DENIED");
    assert!(!setup.credentials.exists());
    assert_eq!(setup.chain().await, closed);
}
