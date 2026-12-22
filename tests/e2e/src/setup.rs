//! One sandbox conductor with a profile and credentials for it.

use crate::{hctk, CliOutput};
use base64::prelude::{Engine, BASE64_STANDARD};
use hctk_conductor_client::{admin::AdminClient, admin::ChainState, Credentials};
use hctk_ops::Ctx;
use hctk_profile::Profile;
use hctk_test_harness::{fixture_dir, Sandbox, APP_ID, ROLE};
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

/// The fixture's coordinator zome.
pub const ZOME: &str = "fixture_coordinator";
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// A sandbox, a profile and a place for the credentials.
pub struct Setup {
    pub sandbox: Sandbox,
    pub profile: PathBuf,
    pub credentials: PathBuf,
}

impl Setup {
    pub async fn start() -> Self {
        let sandbox = Sandbox::start().await.expect("a sandbox");
        let credentials = sandbox.path().join("credentials/fixture.json");
        Self {
            sandbox,
            profile: fixture_dir().join("profile.toml"),
            credentials,
        }
    }

    pub fn hctk(&self, args: &[&str]) -> CliOutput {
        let mut all = args.to_vec();
        all.extend(["--credentials", self.credentials.to_str().unwrap()]);
        all.extend(["--profile", self.profile.to_str().unwrap(), "--json"]);
        hctk(&all, &[])
    }

    pub fn admin_command(&self, command: [&str; 2]) -> CliOutput {
        let port = self.sandbox.admin_port().to_string();
        self.hctk(&[command[0], command[1], &port])
    }

    pub fn call(&self, function: &str, payload: &str) -> CliOutput {
        self.hctk(&["grant", "test", ZOME, function, "--payload", payload])
    }

    pub fn load(&self) -> Credentials {
        let profile = Profile::load(&self.profile).unwrap();
        Credentials::load(&self.credentials, &Ctx::new(profile)).unwrap()
    }

    pub fn stored(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(&self.credentials).unwrap()).unwrap()
    }

    pub async fn admin(&self) -> AdminClient {
        AdminClient::connect(self.sandbox.admin_port(), TIMEOUT)
            .await
            .unwrap()
    }

    pub async fn chain(&self) -> ChainState {
        let admin = self.admin().await;
        let cell = admin.cell(APP_ID, ROLE).await.unwrap();
        admin.chain(&cell).await.unwrap()
    }

    pub async fn grants(&self) -> usize {
        let admin = self.admin().await;
        let cell = admin.cell(APP_ID, ROLE).await.unwrap();
        admin.granted_keys(APP_ID, &cell).await.unwrap().len()
    }

    /// Fails if the output holds the key, the capability secret or the token.
    pub fn assert_no_secrets(&self, output: &CliOutput) {
        self.assert_hides_secrets(&output.stdout);
        self.assert_hides_secrets(&output.stderr);
    }

    pub fn assert_hides_secrets(&self, text: &str) {
        assert_hides_secrets(&self.stored(), text);
    }
}

/// Looks for each secret as the credentials file has it and as Rust prints bytes,
/// which is how the conductor's own error text would show it.
pub fn assert_hides_secrets(stored: &Value, text: &str) {
    for field in ["signing_key", "cap_secret", "app_token"] {
        let secret = stored[field].as_str().unwrap();
        assert!(!text.contains(secret), "{field} in the output");
        let bytes = BASE64_STANDARD.decode(secret).unwrap();
        let printed = format!("{:?}", &bytes[..8]);
        let printed = printed.trim_matches(['[', ']']);
        assert!(!text.contains(printed), "{field} in the output, as bytes");
    }
}
