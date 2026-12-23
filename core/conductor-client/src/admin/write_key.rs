//! The key that can write, sealed with a passphrase.
//!
//! It has its own grant and its own file, so that the read-only credentials that a
//! server holds never gain a write. The file has no app token: a write borrows the
//! connection details of the read-only credentials, which `token refresh` keeps
//! current.
//!
//! Format 2 also seals the digests of the bundles that the key may be used with, and a
//! second key pair that signs receipts. Their public halves are in the clear, so that
//! they can be read without the passphrase, but only the passphrase proves them.

use crate::credentials::bytes;
use crate::Credentials;
use base64::prelude::{Engine, BASE64_STANDARD};
use ed25519_dalek::{SigningKey, VerifyingKey};
use hctk_ops::{Ctx, ErrorCode, ToolError};
use holochain_client::{CellId, SigningCredentials};
use holochain_zome_types::prelude::CapSecret;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sodoken::{argon2, random::randombytes_buf, secretbox};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const FORMAT: u32 = 2;
/// Enough that a stolen file is not opened by guessing short words in bulk.
const MIN_PASSPHRASE: usize = 8;
/// The signing key, the capability secret and the receipt key, in that order.
const SECRETS: usize = 32 + 64 + 32;

/// Asks the person at the terminal. A server has nobody to ask, and no way to call this.
#[async_trait::async_trait]
pub trait AskPassphrase: Send + Sync {
    /// Shows `review`, then reads a passphrase. `new` asks for it twice.
    async fn ask(&self, review: &str, new: bool) -> Result<Zeroizing<String>, ToolError>;
}

/// A bundle that a write key may be used with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BundlePin {
    /// The app's name, for people. Only the digest is compared.
    pub name: String,
    pub sha256: String,
}

/// Reads a bundle for `grant create_write`. This crate does not know what a bundle is.
pub trait PinBundle: Send + Sync {
    /// Loads the bundle in `directory`, and checks that it is for this profile and DNA.
    fn pin(&self, cx: &Ctx, directory: &Path, dna_hash: &str) -> Result<BundlePin, ToolError>;
}

/// What a new write key is for.
pub(super) struct Scope<'a> {
    pub app_id: &'a str,
    pub cell_id: &'a CellId,
    pub functions: &'a BTreeMap<String, Vec<String>>,
    pub bundles: &'a [BundlePin],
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
    /// The only bundles whose writes may be approved with the key.
    bundles: Vec<BundlePin>,
    /// Public half of the key that signs receipts.
    receipt_key: String,
}

/// Read first, so that a file in another format is named as such and not as damaged.
#[derive(Deserialize)]
struct Probe {
    public: ProbePublic,
}

#[derive(Deserialize)]
struct ProbePublic {
    format: u32,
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
    scope: &Scope<'_>,
    signing: &SigningCredentials,
    passphrase: &str,
) -> Result<String, ToolError> {
    let failed = |_| ToolError::invalid_input("cannot seal the write key");
    let mut seed = Zeroizing::new([0; 32]);
    randombytes_buf(&mut *seed).map_err(failed)?;
    let receipt_key = SigningKey::from_bytes(&seed);
    let public = Public {
        format: FORMAT,
        profile: cx.profile.name().to_owned(),
        environment: cx.profile.environment().as_str().to_owned(),
        app_id: scope.app_id.to_owned(),
        dna_hash: scope.cell_id.dna_hash().to_string(),
        agent: scope.cell_id.agent_pubkey().to_string(),
        functions: scope.functions.clone(),
        bundles: scope.bundles.to_vec(),
        receipt_key: BASE64_STANDARD.encode(receipt_key.verifying_key().as_bytes()),
    };
    let clear = public.to_bytes();
    // Whole from the start, because a buffer that grows leaves its old copy behind.
    let mut plain = Zeroizing::new(Vec::with_capacity(SECRETS + clear.len()));
    plain.extend_from_slice(signing.keypair.as_bytes());
    plain.extend_from_slice(signing.cap_secret.as_ref());
    plain.extend_from_slice(&*seed);
    plain.extend_from_slice(&clear);

    let mut salt = [0; argon2::ARGON2_ID_SALTBYTES];
    let mut nonce = [0; secretbox::XSALSA_NONCEBYTES];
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
        let key = Self::read(path, cx)?;
        let (public, cell) = (&key.0.public, reader.cell_id());
        if public.dna_hash != cell.dna_hash().to_string()
            || public.agent != cell.agent_pubkey().to_string()
        {
            return Err(ToolError::new(
                ErrorCode::DnaHashMismatch,
                format!("the write key in {} is for another cell", path.display()),
            )
            .with_hint("Run `hctk grant create_write` with --replace."));
        }
        Ok(key)
    }

    /// Reads the file, and checks that it belongs to this profile. Enough to look at
    /// receipts, which needs no cell.
    pub fn read(path: &Path, cx: &Ctx) -> Result<Self, ToolError> {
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
        let damaged = |e: serde_json::Error| {
            ToolError::invalid_input(format!("{shown} is damaged at line {}", e.line()))
        };
        let probe: Probe = serde_json::from_str(&text).map_err(damaged)?;
        let format = probe.public.format;
        if format != FORMAT {
            return Err(ToolError::invalid_input(format!(
                "{shown} has format {format}, and this version of hctk uses format {FORMAT}"
            ))
            .with_hint(
                "Run `hctk grant create_write` with --replace, and --bundle for each bundle \
                 that it is for. That commits one more grant.",
            ));
        }
        let stored: Stored = serde_json::from_str(&text).map_err(damaged)?;
        let (public, profile) = (&stored.public, &cx.profile);
        if public.profile != profile.name() || public.environment != profile.environment().as_str()
        {
            return Err(ToolError::new(
                ErrorCode::EnvironmentMismatch,
                format!("the write key in {shown} belongs to another profile"),
            ));
        }
        Ok(Self(stored))
    }

    /// The functions that the grant was asked for, by zome.
    pub fn functions(&self) -> &BTreeMap<String, Vec<String>> {
        &self.0.public.functions
    }

    /// Whether writes of the bundle with this digest may be approved with the key. A
    /// changed file can say yes here, but then [`WriteKey::unlock`] refuses it.
    pub fn pins(&self, bundle_sha256: &str) -> bool {
        let bundles = &self.0.public.bundles;
        bundles.iter().any(|pin| pin.sha256 == bundle_sha256)
    }

    /// The public key of the receipts, as the file has it. Until the passphrase has
    /// opened the file, whoever can write to it can have replaced this.
    pub fn receipt_key(&self) -> Result<VerifyingKey, ToolError> {
        bytes("receipt_key", &self.0.public.receipt_key)
            .ok()
            .and_then(|key| VerifyingKey::from_bytes(&key).ok())
            .ok_or_else(|| ToolError::invalid_input("the write key has a bad `receipt_key`"))
    }

    /// Checks the passphrase, and so every public field, without using the key.
    pub fn authenticate(&self, passphrase: &str) -> Result<(), ToolError> {
        self.open(passphrase).map(|_| ())
    }

    /// Opens the key, and joins it to the connection details of `reader`. Also returns
    /// the key that signs receipts.
    pub fn unlock(
        self,
        reader: Credentials,
        passphrase: &str,
    ) -> Result<(Credentials, SigningKey), ToolError> {
        let secrets = self.open(passphrase)?;
        let (signing_key, rest) = secrets.split_at(32);
        let (cap_secret, receipt_key) = rest.split_at(64);
        let writer = Credentials {
            functions: self.0.public.functions,
            signing_key: SigningKey::try_from(signing_key).map_err(|_| refused())?,
            cap_secret: CapSecret::try_from(cap_secret.to_vec()).map_err(|_| refused())?,
            ..reader
        };
        let receipt_key = SigningKey::try_from(receipt_key).map_err(|_| refused())?;
        Ok((writer, receipt_key))
    }

    /// The secrets, if the passphrase fits and no public field was changed.
    fn open(&self, passphrase: &str) -> Result<Zeroizing<Vec<u8>>, ToolError> {
        let Stored {
            public,
            salt,
            nonce,
            sealed,
        } = &self.0;
        let damaged = |reason| ToolError::invalid_input(format!("the write key has a {reason}"));
        let salt = bytes("salt", salt).map_err(damaged)?;
        let nonce = bytes("nonce", nonce).map_err(damaged)?;
        let sealed = BASE64_STANDARD
            .decode(sealed)
            .ok()
            .filter(|sealed| sealed.len() >= SECRETS + secretbox::XSALSA_MACBYTES)
            .ok_or_else(|| damaged("bad `sealed`".to_owned()))?;
        let key = stretch(passphrase, &salt).map_err(|_| refused())?;
        let mut plain = Zeroizing::new(vec![0; sealed.len() - secretbox::XSALSA_MACBYTES]);
        secretbox::xsalsa_open_easy(&mut plain, &sealed, &nonce, &key).map_err(|_| refused())?;
        if plain[SECRETS..] != public.to_bytes() {
            return Err(refused());
        }
        plain.truncate(SECRETS);
        Ok(plain)
    }
}

/// One answer for a wrong passphrase and for a changed file. The seal cannot tell them
/// apart.
fn refused() -> ToolError {
    ToolError::new(
        ErrorCode::PolicyDenied,
        "the passphrase does not open the write key",
    )
    .with_hint("Nothing was sent. An approval that was pending still is.")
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
        let scope = Scope {
            app_id: "fixture",
            cell_id: reader.cell_id(),
            functions: &functions,
            bundles: &[BundlePin {
                name: "notes".to_owned(),
                sha256: "ab".repeat(32),
            }],
        };
        seal(&cx(), &scope, &signing, PASSPHRASE).unwrap()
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
        let (key, receipts) = open(PASSPHRASE).unwrap();
        // The clear half of the receipt key belongs to the sealed half.
        let sealed = load(&text).unwrap();
        assert_eq!(sealed.receipt_key().unwrap(), receipts.verifying_key());
        sealed.authenticate(PASSPHRASE).unwrap();
        assert!(!text.contains(&BASE64_STANDARD.encode(receipts.as_bytes())));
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

        // Another bundle, or another key for the receipts, reads well and does not open.
        let text = sealed();
        let other = load(&text.replace(&"ab".repeat(32), &"cd".repeat(32))).unwrap();
        assert!(other.pins(&"cd".repeat(32)) && !other.pins(&"ab".repeat(32)));
        assert_eq!(
            other.authenticate(PASSPHRASE).unwrap_err().code,
            ErrorCode::PolicyDenied
        );
        let mut file: serde_json::Value = serde_json::from_str(&text).unwrap();
        let forged = SigningKey::from_bytes(&[1; 32]).verifying_key();
        file["public"]["receipt_key"] = BASE64_STANDARD.encode(forged.as_bytes()).into();
        let other = load(&file.to_string()).unwrap();
        assert_eq!(other.receipt_key().unwrap(), forged);
        assert_eq!(
            other.authenticate(PASSPHRASE).unwrap_err().code,
            ErrorCode::PolicyDenied
        );

        let dna = sample().cell_id().dna_hash().to_string();
        let other = holo_hash::DnaHash::from_raw_32(vec![9; 32]).to_string();
        let error = load(&sealed().replace(&dna, &other)).err().unwrap();
        assert_eq!(error.code, ErrorCode::DnaHashMismatch);
        let error = load(&sealed().replace("sandbox", "live")).err().unwrap();
        assert_eq!(error.code, ErrorCode::EnvironmentMismatch);
    }

    #[test]
    fn a_key_from_phase_1_is_named_as_such() {
        // The fields of format 1, with no bundles and no receipt key.
        let mut old: serde_json::Value = serde_json::from_str(&sealed()).unwrap();
        old["public"]["format"] = 1.into();
        old["public"].as_object_mut().unwrap().remove("bundles");
        old["public"].as_object_mut().unwrap().remove("receipt_key");
        let error = load(&old.to_string()).err().unwrap();
        assert!(error.message.contains("has format 1"), "{error}");
        assert!(error.hint.unwrap().contains("--bundle"));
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
