//! The scoped credentials file.
//!
//! It holds two things with different lives. The key and its capability secret match
//! a grant on the agent's source chain, so they outlast a conductor restart. The app
//! authentication token lives in the conductor's memory, so it does not. Refreshing
//! replaces the token and nothing else.

use base64::prelude::{Engine, BASE64_STANDARD};
use ed25519_dalek::SigningKey;
use hctk_ops::{Ctx, ErrorCode, ToolError};
use holo_hash::{AgentPubKey, DnaHash};
use holochain_client::{CellId, ClientAgentSigner, SigningCredentials};
use holochain_zome_types::prelude::CapSecret;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const FORMAT: u32 = 1;

/// A key that can call only the functions that its grant lists.
///
/// There is no admin port here, so a program that has only this cannot widen it.
#[derive(Clone, PartialEq)]
pub struct Credentials {
    pub(crate) profile: String,
    pub(crate) environment: String,
    pub(crate) app_id: String,
    pub(crate) app_port: u16,
    pub(crate) cell_id: CellId,
    pub(crate) functions: BTreeMap<String, Vec<String>>,
    pub(crate) signing_key: SigningKey,
    pub(crate) cap_secret: CapSecret,
    pub(crate) app_token: Vec<u8>,
}

/// Leaves out the key, the secret and the token.
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("profile", &self.profile)
            .field("environment", &self.environment)
            .field("app_id", &self.app_id)
            .field("app_port", &self.app_port)
            .field("cell_id", &self.cell_id)
            .field("functions", &self.functions)
            .finish_non_exhaustive()
    }
}

/// The file. Private, so that nothing else can serialise the secrets, and without
/// `Debug`, so that nothing can print them.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    format: u32,
    profile: String,
    environment: String,
    app_id: String,
    app_port: u16,
    dna_hash: String,
    agent: String,
    functions: BTreeMap<String, Vec<String>>,
    signing_key: String,
    cap_secret: String,
    app_token: String,
}

/// Where a profile's credentials are kept if no path is given:
/// `$XDG_STATE_HOME/hctk/<environment>/<profile>.json`.
pub fn default_path(cx: &Ctx) -> Result<PathBuf, ToolError> {
    let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let state = set("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(set("HOME")?).join(".local/state")))
        .ok_or_else(|| {
            ToolError::invalid_input("neither XDG_STATE_HOME nor HOME is set")
                .with_hint("Pass --credentials.")
        })?;
    Ok(state
        .join("hctk")
        .join(cx.profile.environment().as_str())
        .join(format!("{}.json", cx.profile.name())))
}

impl Credentials {
    /// Reads a file, and refuses one that others can read or that belongs to another
    /// profile, environment or DNA.
    pub fn load(path: &Path, cx: &Ctx) -> Result<Self, ToolError> {
        let shown = path.display();
        let cannot = |e: std::io::Error| {
            let error = ToolError::invalid_input(format!("cannot read credentials {shown}: {e}"));
            match e.kind() {
                std::io::ErrorKind::NotFound => error.with_hint(
                    "A person must run `hctk grant create` once, with the conductor's admin port.",
                ),
                _ => error,
            }
        };
        let mut file = File::open(path).map_err(cannot)?;
        // Checked on the open file, so that it cannot be swapped in between.
        let mode = file.metadata().map_err(cannot)?.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(ToolError::new(
                ErrorCode::PolicyDenied,
                format!("credentials {shown} have mode {mode:04o}, so other users can use them"),
            )
            .with_hint(format!(
                "Run `chmod 600 {shown}`. If anyone may have read it, create a new grant."
            )));
        }
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(cannot)?;
        let credentials = Self::from_json(&text).map_err(|reason| {
            ToolError::invalid_input(format!("credentials {shown} are damaged: {reason}"))
        })?;
        credentials.check(cx)?;
        Ok(credentials)
    }

    fn check(&self, cx: &Ctx) -> Result<(), ToolError> {
        let profile = &cx.profile;
        let environment = profile.environment().as_str();
        if self.profile != profile.name() || self.environment != environment {
            return Err(ToolError::new(
                ErrorCode::EnvironmentMismatch,
                format!(
                    "these credentials are for profile `{}` ({}), not `{}` ({environment})",
                    self.profile,
                    self.environment,
                    profile.name()
                ),
            ));
        }
        check_dna(cx, &self.cell_id)
    }

    /// Errors name a field and never its value.
    fn from_json(text: &str) -> Result<Self, String> {
        // `serde_json` errors can quote the input, so keep the position only.
        let stored: Stored = serde_json::from_str(text)
            .map_err(|e| format!("unexpected content at line {}", e.line()))?;
        if stored.format != FORMAT {
            return Err(format!("format {} is not supported", stored.format));
        }
        let dna = DnaHash::try_from(stored.dna_hash).map_err(|_| "bad `dna_hash`")?;
        let agent = AgentPubKey::try_from(stored.agent).map_err(|_| "bad `agent`")?;
        Ok(Self {
            profile: stored.profile,
            environment: stored.environment,
            app_id: stored.app_id,
            app_port: stored.app_port,
            cell_id: CellId::new(dna, agent),
            functions: stored.functions,
            signing_key: SigningKey::from_bytes(&bytes("signing_key", &stored.signing_key)?),
            cap_secret: CapSecret::from(bytes("cap_secret", &stored.cap_secret)?),
            app_token: BASE64_STANDARD
                .decode(&stored.app_token)
                .map_err(|_| "bad `app_token`")?,
        })
    }

    #[cfg(any(feature = "admin", test))]
    pub(crate) fn to_json(&self) -> String {
        let stored = Stored {
            format: FORMAT,
            profile: self.profile.clone(),
            environment: self.environment.clone(),
            app_id: self.app_id.clone(),
            app_port: self.app_port,
            dna_hash: self.cell_id.dna_hash().to_string(),
            agent: self.cell_id.agent_pubkey().to_string(),
            functions: self.functions.clone(),
            signing_key: BASE64_STANDARD.encode(self.signing_key.as_bytes()),
            cap_secret: BASE64_STANDARD.encode(self.cap_secret.as_ref()),
            app_token: BASE64_STANDARD.encode(&self.app_token),
        };
        serde_json::to_string_pretty(&stored).expect("only strings and numbers")
    }

    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    pub fn app_port(&self) -> u16 {
        self.app_port
    }

    pub fn cell_id(&self) -> &CellId {
        &self.cell_id
    }

    /// The functions that the grant was asked for, by zome. The conductor decides
    /// from the grant itself and not from this list.
    pub fn functions(&self) -> &BTreeMap<String, Vec<String>> {
        &self.functions
    }

    /// The public half of the scoped key.
    pub fn signing_agent(&self) -> AgentPubKey {
        AgentPubKey::from_raw_32(self.signing_key.verifying_key().as_bytes().to_vec())
    }

    pub(crate) fn signer(&self) -> ClientAgentSigner {
        let signer = ClientAgentSigner::new();
        signer.add_credentials(
            self.cell_id.clone(),
            SigningCredentials {
                signing_agent_key: self.signing_agent(),
                keypair: self.signing_key.clone(),
                cap_secret: self.cap_secret,
            },
        );
        signer
    }
}

/// Refuses a cell whose DNA is not the one that the profile names, if it names one.
pub(crate) fn check_dna(cx: &Ctx, cell_id: &CellId) -> Result<(), ToolError> {
    let expected = cx.profile.unyt.as_ref().and_then(|u| u.dna_hash.as_deref());
    let found = cell_id.dna_hash().to_string();
    match expected {
        Some(expected) if expected != found => Err(ToolError::new(
            ErrorCode::DnaHashMismatch,
            format!("the cell runs DNA {found}, but the profile names {expected}"),
        )),
        _ => Ok(()),
    }
}

fn bytes<const N: usize>(field: &str, text: &str) -> Result<[u8; N], String> {
    BASE64_STANDARD
        .decode(text)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| format!("bad `{field}`"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hctk_profile::Profile;

    pub(crate) fn cx() -> Ctx {
        let text = include_str!("../../../profiles/unyt-1.0.toml");
        Ctx::new(Profile::parse(text).expect("shipped profile"))
    }

    pub(crate) fn sample() -> Credentials {
        Credentials {
            profile: "unyt-1.0".into(),
            environment: "sandbox".into(),
            app_id: "fixture".into(),
            app_port: 9001,
            cell_id: CellId::new(
                DnaHash::from_raw_32(vec![1; 32]),
                AgentPubKey::from_raw_32(vec![2; 32]),
            ),
            functions: BTreeMap::from([("notes".into(), vec!["list".into()])]),
            signing_key: SigningKey::from_bytes(&[201; 32]),
            cap_secret: CapSecret::from([202; 64]),
            app_token: vec![203; 16],
        }
    }

    fn write(mode: u32, text: &str) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), text).unwrap();
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        file
    }

    #[test]
    fn a_file_round_trips() {
        let before = sample();
        let file = write(0o600, &before.to_json());
        let after = Credentials::load(file.path(), &cx()).unwrap();
        assert_eq!(after.to_json(), before.to_json());
        assert_eq!(after.signing_agent(), before.signing_agent());
        let provenance =
            holochain_client::AgentSigner::get_provenance(&after.signer(), after.cell_id());
        assert_eq!(provenance, Some(before.signing_agent()));
    }

    #[test]
    fn the_file_and_the_type_name_nothing_admin() {
        assert!(!sample().to_json().contains("admin"));
        assert!(!format!("{:?}", sample()).contains("admin"));
    }

    #[test]
    fn debug_output_and_errors_hide_the_secrets() {
        let shown = format!("{:?}", sample());
        for byte in ["201", "202", "203"] {
            assert!(!shown.contains(byte), "{shown}");
        }
        let secret = BASE64_STANDARD.encode([202; 64]);
        assert!(sample().to_json().contains(&secret));
        for damaged in [
            sample()
                .to_json()
                .replace("\"cap_secret\"", "\"cap_secre\""),
            sample().to_json().replace(&secret, &secret[4..]),
        ] {
            let file = write(0o600, &damaged);
            let error = Credentials::load(file.path(), &cx()).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidInput);
            assert!(!error.message.contains(&secret[4..20]), "{error}");
        }
    }

    #[test]
    fn a_file_that_others_can_read_is_refused() {
        for mode in [0o640, 0o604, 0o620, 0o644] {
            let file = write(mode, &sample().to_json());
            let error = Credentials::load(file.path(), &cx()).unwrap_err();
            assert_eq!(error.code, ErrorCode::PolicyDenied, "{mode:o}");
        }
    }

    #[test]
    fn credentials_do_not_cross_profiles_or_environments() {
        for (field, value) in [("unyt-1.0", "other"), ("sandbox", "live")] {
            let file = write(0o600, &sample().to_json().replace(field, value));
            let error = Credentials::load(file.path(), &cx()).unwrap_err();
            assert_eq!(error.code, ErrorCode::EnvironmentMismatch);
        }
    }

    #[test]
    fn another_dna_is_refused() {
        let other = DnaHash::from_raw_32(vec![9; 32]);
        let text = include_str!("../../../profiles/unyt-1.0.toml")
            .replace("[unyt]", &format!("[unyt]\ndna_hash = \"{other}\""));
        let file = write(0o600, &sample().to_json());
        let error = Credentials::load(file.path(), &Ctx::new(Profile::parse(&text).unwrap()));
        assert_eq!(error.unwrap_err().code, ErrorCode::DnaHashMismatch);
    }
}
