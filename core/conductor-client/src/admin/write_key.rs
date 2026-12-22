//! The key that can write, sealed with a passphrase.
//!
//! It has its own grant and its own file, so that the read-only credentials that a
//! server holds never gain a write. The file has no app token: a write borrows the
//! connection details of the read-only credentials, which `token refresh` keeps
//! current.

use crate::credentials::bytes;
use crate::Credentials;
use base64::prelude::{Engine, BASE64_STANDARD};
use ed25519_dalek::SigningKey;
use hctk_ops::{Ctx, ErrorCode, ToolError};
use holochain_client::{CellId, SigningCredentials};
use holochain_zome_types::prelude::CapSecret;
use serde::{Deserialize, Serialize};
use sodoken::{argon2, random::randombytes_buf, secretbox};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const FORMAT: u32 = 1;
/// Enough that a stolen file is not opened by guessing short words in bulk.
const MIN_PASSPHRASE: usize = 8;
/// A 32-byte key and a 64-byte capability secret.
const SECRETS: usize = 96;

/// Asks the person at the terminal. A server has nobody to ask, and no way to call this.
#[async_trait::async_trait]
pub trait AskPassphrase: Send + Sync {
    /// Shows `review`, then reads a passphrase. `new` asks for it twice.
    async fn ask(&self, review: &str, new: bool) -> Result<Zeroizing<String>, ToolError>;
}

/// The file. Everything but `sealed` is public, and is sealed in as well, so that a
/// change to any field makes the passphrase fail.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    public: Public,
    salt: String,
    nonce: String,
    sealed: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Public {
    format: u32,
    profile: String,
    environment: String,
    app_id: String,
    dna_hash: String,
    agent: String,
    /// Every function that the key can call, by zome.
    functions: BTreeMap<String, Vec<String>>,
}

impl Public {
    fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("only strings and numbers")
    }
}

/// Where a profile's write key is kept if no path is given:
/// `$XDG_STATE_HOME/hctk/<environment>/write/<profile>.json`.
pub fn default_write_path(cx: &Ctx) -> Result<PathBuf, ToolError> {
    let root = cx.profile.state_dir().ok_or_else(|| {
        ToolError::invalid_input("neither XDG_STATE_HOME nor HOME is set")
            .with_hint("Pass --write-key.")
    })?;
    Ok(root
        .join("write")
        .join(format!("{}.json", cx.profile.name())))
}

pub(super) fn check_passphrase(passphrase: &str) -> Result<(), ToolError> {
    if passphrase.chars().count() < MIN_PASSPHRASE {
        return Err(ToolError::invalid_input(format!(
            "the passphrase needs at least {MIN_PASSPHRASE} characters"
        )));
    }
    Ok(())
}

/// Seals a new key into the text of its file.
pub(super) fn seal(
    cx: &Ctx,
    app_id: &str,
    cell_id: &CellId,
    functions: &BTreeMap<String, Vec<String>>,
    signing: &SigningCredentials,
    passphrase: &str,
) -> Result<String, ToolError> {
    let public = Public {
        format: FORMAT,
        profile: cx.profile.name().to_owned(),
        environment: cx.profile.environment().as_str().to_owned(),
        app_id: app_id.to_owned(),
        dna_hash: cell_id.dna_hash().to_string(),
        agent: cell_id.agent_pubkey().to_string(),
        functions: functions.clone(),
    };
    let mut plain = Zeroizing::new(Vec::with_capacity(SECRETS));
    plain.extend_from_slice(signing.keypair.as_bytes());
    plain.extend_from_slice(signing.cap_secret.as_ref());
    plain.extend_from_slice(&public.to_bytes());

    let mut salt = [0; argon2::ARGON2_ID_SALTBYTES];
    let mut nonce = [0; secretbox::XSALSA_NONCEBYTES];
    let failed = |_| ToolError::invalid_input("cannot seal the write key");
    randombytes_buf(&mut salt).map_err(failed)?;
    randombytes_buf(&mut nonce).map_err(failed)?;
    let key = stretch(passphrase, &salt).map_err(failed)?;
    let mut sealed = vec![0; plain.len() + secretbox::XSALSA_MACBYTES];
    secretbox::xsalsa_easy(&mut sealed, &nonce, &plain, &key).map_err(failed)?;
    let stored = Stored {
        public,
        salt: BASE64_STANDARD.encode(salt),
        nonce: BASE64_STANDARD.encode(nonce),
        sealed: BASE64_STANDARD.encode(sealed),
    };
    Ok(serde_json::to_string_pretty(&stored).expect("only strings and numbers"))
}

type BoxKey = Zeroizing<[u8; secretbox::XSALSA_KEYBYTES]>;

fn stretch(passphrase: &str, salt: &[u8; argon2::ARGON2_ID_SALTBYTES]) -> std::io::Result<BoxKey> {
    let mut key = BoxKey::default();
    argon2::blocking_argon2id(
        &mut *key,
        passphrase.as_bytes(),
        salt,
        argon2::ARGON2_ID_OPSLIMIT_MODERATE,
        argon2::ARGON2_ID_MEMLIMIT_MODERATE,
    )?;
    Ok(key)
}

/// A write key that is still sealed. Holds nothing secret in the clear.
pub struct WriteKey(Stored);

impl WriteKey {
    /// Reads the file, and checks that it is for the cell of `reader`.
    pub fn load(path: &Path, cx: &Ctx, reader: &Credentials) -> Result<Self, ToolError> {
        let shown = path.display();
        let mut file = crate::credentials::open_private(path).map_err(|error| {
            if path.exists() {
                return error;
            }
            error.with_hint("A person must run `hctk grant create_write` once.")
        })?;
        let mut text = String::new();
        file.read_to_string(&mut text)
            .map_err(|e| ToolError::invalid_input(format!("cannot read {shown}: {e}")))?;
        let stored: Stored = serde_json::from_str(&text).map_err(|e| {
            ToolError::invalid_input(format!("{shown} is damaged at line {}", e.line()))
        })?;
        let public = &stored.public;
        if public.format != FORMAT {
            return Err(ToolError::invalid_input(format!(
                "{shown} has format {}, which is not supported",
                public.format
            )));
        }
        let profile = &cx.profile;
        if public.profile != profile.name() || public.environment != profile.environment().as_str()
        {
            return Err(ToolError::new(
                ErrorCode::EnvironmentMismatch,
                format!("the write key in {shown} belongs to another profile"),
            ));
        }
        let cell = reader.cell_id();
        if public.dna_hash != cell.dna_hash().to_string()
            || public.agent != cell.agent_pubkey().to_string()
        {
            return Err(ToolError::new(
                ErrorCode::DnaHashMismatch,
                format!("the write key in {shown} is for another cell"),
            )
            .with_hint("Run `hctk grant create_write` with --replace."));
        }
        Ok(Self(stored))
    }

    /// The functions that the grant was asked for, by zome.
    pub fn functions(&self) -> &BTreeMap<String, Vec<String>> {
        &self.0.public.functions
    }

    /// Opens the key, and joins it to the connection details of `reader`.
    pub fn unlock(self, reader: Credentials, passphrase: &str) -> Result<Credentials, ToolError> {
        let Stored {
            public,
            salt,
            nonce,
            sealed,
        } = self.0;
        let damaged = |reason| ToolError::invalid_input(format!("the write key has a {reason}"));
        let salt = bytes("salt", &salt).map_err(damaged)?;
        let nonce = bytes("nonce", &nonce).map_err(damaged)?;
        let sealed = BASE64_STANDARD
            .decode(&sealed)
            .ok()
            .filter(|sealed| sealed.len() >= SECRETS + secretbox::XSALSA_MACBYTES)
            .ok_or_else(|| damaged("bad `sealed`".to_owned()))?;
        // One answer for a wrong passphrase and for a changed file. The seal cannot
        // tell them apart.
        let refused = || {
            ToolError::new(
                ErrorCode::PolicyDenied,
                "the passphrase does not open the write key",
            )
            .with_hint("Nothing was sent, and the approval is still pending.")
        };
        let key = stretch(passphrase, &salt).map_err(|_| refused())?;
        let mut plain = Zeroizing::new(vec![0; sealed.len() - secretbox::XSALSA_MACBYTES]);
        secretbox::xsalsa_open_easy(&mut plain, &sealed, &nonce, &key).map_err(|_| refused())?;
        let (secrets, sealed_public) = plain.split_at(SECRETS);
        if sealed_public != public.to_bytes() {
            return Err(refused());
        }
        let (signing_key, cap_secret) = secrets.split_at(32);
        Ok(Credentials {
            functions: public.functions,
            signing_key: SigningKey::try_from(signing_key).map_err(|_| refused())?,
            cap_secret: CapSecret::try_from(cap_secret.to_vec()).map_err(|_| refused())?,
            ..reader
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::tests::{cx, sample};
    use std::os::unix::fs::PermissionsExt;

    const PASSPHRASE: &str = "correct horse";

    fn sealed() -> String {
        let reader = sample();
        let signing = SigningCredentials {
            signing_agent_key: reader.signing_agent(),
            keypair: SigningKey::from_bytes(&[211; 32]),
            cap_secret: CapSecret::from([212; 64]),
        };
        let functions = BTreeMap::from([("notes".to_owned(), vec!["create_note".to_owned()])]);
        seal(
            &cx(),
            "fixture",
            reader.cell_id(),
            &functions,
            &signing,
            PASSPHRASE,
        )
        .unwrap()
    }

    fn load(text: &str) -> Result<WriteKey, ToolError> {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), text).unwrap();
        WriteKey::load(file.path(), &cx(), &sample())
    }

    #[test]
    fn only_the_passphrase_opens_the_key() {
        let text = sealed();
        for secret in [vec![211; 32], vec![212; 64]] {
            assert!(!text.contains(&BASE64_STANDARD.encode(secret)));
        }
        let open = |passphrase| load(&text).unwrap().unlock(sample(), passphrase);
        let key = open(PASSPHRASE).unwrap();
        assert_eq!(key.signing_key.as_bytes(), &[211; 32]);
        assert_eq!(key.cap_secret, CapSecret::from([212; 64]));
        // The connection is still the reader's.
        assert_eq!(key.app_token, sample().app_token);
        let error = open("correct horsf").unwrap_err();
        assert_eq!(error.code, ErrorCode::PolicyDenied);
        assert!(!error.to_json().to_string().contains("horsf"));
    }

    #[test]
    fn a_changed_file_does_not_open() {
        let wider = sealed().replace("create_note", "delete_note");
        let error = load(&wider).unwrap().unlock(sample(), PASSPHRASE);
        assert_eq!(error.unwrap_err().code, ErrorCode::PolicyDenied);

        let dna = sample().cell_id().dna_hash().to_string();
        let other = holo_hash::DnaHash::from_raw_32(vec![9; 32]).to_string();
        let error = load(&sealed().replace(&dna, &other)).err().unwrap();
        assert_eq!(error.code, ErrorCode::DnaHashMismatch);
        let error = load(&sealed().replace("sandbox", "live")).err().unwrap();
        assert_eq!(error.code, ErrorCode::EnvironmentMismatch);
    }

    #[test]
    fn a_loose_or_missing_file_is_refused() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), sealed()).unwrap();
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o640)).unwrap();
        let error = WriteKey::load(file.path(), &cx(), &sample()).err().unwrap();
        assert_eq!(error.code, ErrorCode::PolicyDenied);
        let error = WriteKey::load(Path::new("/nonexistent"), &cx(), &sample());
        assert!(error.err().unwrap().hint.unwrap().contains("create_write"));
        assert!(check_passphrase("short").is_err());
    }
}
