//! A chain of signed receipts, one for each write that a person approved.
//!
//! The key that signs them is sealed in the write key, so only somebody with the
//! passphrase can add one. Each receipt covers the digest of the one before. A receipt
//! that was changed, moved or taken out of the middle therefore breaks the chain, and an
//! approval that has a receipt cannot be used again, whatever its own record says.
//!
//! **Limit:** nothing here can tell that receipts are missing from the end, or that the
//! whole file is. `hctk approve` prints the length and the last entry, so that a person
//! can. Preventing it takes a directory that the assistant's user cannot write to.

use crate::store::cannot;
use crate::{sha256, Approval, Store};
use base64::prelude::{Engine, BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hctk_ops::{ErrorCode, ToolError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fs::{DirBuilder, File};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Signed in front of each receipt, so that a signature fits nothing else, and so that a
/// later format cannot be taken for this one.
const DOMAIN: &[u8] = b"hctk approval receipt, format 1\n";
const EXTENSION: &str = "jsonl";

/// One line of the chain. Has the digests of an approval, and not its payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    /// Its place in the chain, from 1.
    pub number: u64,
    /// Digest of the whole line before this one, or 64 zeros in the first.
    pub previous_sha256: String,
    /// When it was signed, just before the write was sent.
    pub at: String,
    /// The approval's id.
    pub approval: String,
    pub environment: String,
    pub profile: String,
    pub dna_hash: String,
    pub agent: String,
    pub tool: String,
    pub payload_sha256: String,
    pub bundle_sha256: String,
    pub record_sha256: String,
    /// Over every field above.
    signature: String,
}

impl Receipt {
    fn message(&self) -> Vec<u8> {
        let unsigned = Self {
            signature: String::new(),
            ..self.clone()
        };
        [DOMAIN, unsigned.to_line().as_bytes()].concat()
    }

    /// The only way to write this receipt, so that one meaning has one digest.
    fn to_line(&self) -> String {
        serde_json::to_string(self).expect("only strings and a number")
    }

    fn is_signed_by(&self, key: &VerifyingKey) -> bool {
        let signature = BASE64_STANDARD.decode(&self.signature).ok();
        let signature = signature.and_then(|bytes| Signature::from_slice(&bytes).ok());
        signature.is_some_and(|signature| key.verify_strict(&self.message(), &signature).is_ok())
    }
}

/// Receipts that all fit their key and each other.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chain(Vec<Receipt>);

impl Chain {
    /// Checks every line. The error names the first entry that does not fit.
    fn parse(text: &str, key: &VerifyingKey) -> Result<Self, ToolError> {
        let mut chain = Self::default();
        for (index, line) in text.split_inclusive('\n').enumerate() {
            let place = index as u64 + 1;
            // The position only: a parse error can quote the line.
            let receipt: Receipt =
                serde_json::from_str(line).map_err(|_| broken(place, None, "cannot be read"))?;
            let broken = |how: &str| broken(place, Some(&receipt.approval), how);
            if line != format!("{}\n", receipt.to_line()) || !receipt.is_signed_by(key) {
                return Err(broken("was changed, or signed with another key"));
            }
            if receipt.number != place {
                return Err(broken(&format!(
                    "is receipt {}, so one was moved or taken out",
                    receipt.number
                )));
            }
            if receipt.previous_sha256 != chain.head() {
                return Err(broken("does not follow from the one before it"));
            }
            if chain.find(&receipt.approval).is_some() {
                return Err(broken("is for an approval that already has a receipt"));
            }
            chain.0.push(receipt);
        }
        Ok(chain)
    }

    /// Digest of the last line, which the next receipt must hold.
    fn head(&self) -> String {
        let last = self.0.last();
        last.map_or("0".repeat(64), |last| sha256(last.to_line().as_bytes()))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn last(&self) -> Option<&Receipt> {
        self.0.last()
    }

    fn find(&self, approval: &str) -> Option<&Receipt> {
        self.0.iter().find(|receipt| receipt.approval == approval)
    }
}

fn broken(place: u64, approval: Option<&str>, how: &str) -> ToolError {
    // Whoever changed the file chose this text, so show it only if it is an id.
    let approval = approval.filter(|id| crate::store::is_id(id));
    let approval = approval.map_or(String::new(), |id| format!(" ({id})"));
    ToolError::new(
        ErrorCode::ApprovalDigestMismatch,
        format!("the receipt chain is broken: entry {place}{approval} {how}"),
    )
    .with_hint(
        "Nothing was sent. Find out who can write to the state directory. A new write key, \
         from `hctk grant create_write` with --replace, starts a new chain.",
    )
}

/// The chain of an open write key, locked until this is dropped.
#[must_use = "holds the lock on the receipts"]
pub struct Receipts {
    key: SigningKey,
    chain: Chain,
    path: PathBuf,
    file: File,
    /// The files of earlier write keys.
    earlier: Vec<PathBuf>,
}

impl Receipts {
    pub fn chain(&self) -> &Chain {
        &self.chain
    }

    /// Refuses an approval that has a receipt from this write key or an earlier one.
    pub(crate) fn check_unused(&self, id: &str) -> Result<(), ToolError> {
        let used = |receipt: String| {
            ToolError::new(
                ErrorCode::ApprovalRequired,
                format!("approval `{id}` was already used: it has {receipt}"),
            )
            .with_hint("Each approval works once. Prepare the write again to get a new one.")
        };
        if let Some(receipt) = self.chain.find(id) {
            return Err(used(format!(
                "receipt {}, from {}",
                receipt.number, receipt.at
            )));
        }
        // Nothing vouches for these any more, so any mention of the id is enough.
        for path in &self.earlier {
            let bytes = std::fs::read(path).map_err(|e| cannot("read", path, &e))?;
            if bytes.windows(id.len()).any(|part| part == id.as_bytes()) {
                return Err(used("a receipt from an earlier write key".to_owned()));
            }
        }
        Ok(())
    }

    /// Signs a receipt and puts it on the disk.
    pub(crate) fn append(&mut self, approval: &Approval, at: String) -> Result<(), ToolError> {
        let mut receipt = Receipt {
            number: self.chain.len() as u64 + 1,
            previous_sha256: self.chain.head(),
            at,
            approval: approval.id.clone(),
            environment: approval.environment.clone(),
            profile: approval.profile.clone(),
            dna_hash: approval.dna_hash.clone(),
            agent: approval.agent.clone(),
            tool: approval.tool.clone(),
            payload_sha256: approval.payload_sha256.clone(),
            bundle_sha256: approval.bundle_sha256.clone(),
            record_sha256: approval.record_sha256.clone(),
            signature: String::new(),
        };
        let signature = self.key.sign(&receipt.message());
        receipt.signature = BASE64_STANDARD.encode(signature.to_bytes());
        let line = format!("{}\n", receipt.to_line());
        let written = self.file.write_all(line.as_bytes());
        written
            .and_then(|()| self.file.sync_all())
            .map_err(|e| cannot("write", &self.path, &e))?;
        self.chain.0.push(receipt);
        Ok(())
    }
}

impl Store {
    fn receipts_directory(&self) -> PathBuf {
        self.root().join("receipts")
    }

    /// A file for each write key, so that a new key starts a new chain.
    pub fn receipts_file(&self, key: &VerifyingKey) -> PathBuf {
        let name = BASE64_URL_SAFE_NO_PAD.encode(key.as_bytes());
        self.receipts_directory()
            .join(format!("{name}.{EXTENSION}"))
    }

    /// The chains of other write keys.
    pub fn earlier_receipts(&self, key: &VerifyingKey) -> Result<Vec<PathBuf>, ToolError> {
        let directory = self.receipts_directory();
        let failed = |e| cannot("read", &directory, &e);
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(failed(e)),
        };
        let current = self.receipts_file(key);
        let mut found = Vec::new();
        for entry in entries {
            let path = entry.map_err(failed)?.path();
            if path != current && path.extension().is_some_and(|e| e == EXTENSION) {
                found.push(path);
            }
        }
        found.sort_unstable();
        Ok(found)
    }

    /// Reads and checks the chain that belongs to `key`.
    pub fn read_receipts(&self, key: &VerifyingKey) -> Result<Chain, ToolError> {
        let path = self.receipts_file(key);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Chain::default()),
            Err(e) => return Err(cannot("read", &path, &e)),
        };
        // So that it never sees half of a receipt that another program is writing.
        file.lock_shared().map_err(|e| cannot("lock", &path, &e))?;
        Chain::parse(&read(&mut file, &path)?, key)
    }

    /// Locks and checks the chain that belongs to `key`, in order to add to it.
    pub fn open_receipts(&self, key: SigningKey) -> Result<Receipts, ToolError> {
        let directory = self.receipts_directory();
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .map_err(|e| cannot("create", &directory, &e))?;
        let public = key.verifying_key();
        let path = self.receipts_file(&public);
        let mut file = File::options()
            .create(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| cannot("open", &path, &e))?;
        file.lock().map_err(|e| cannot("lock", &path, &e))?;
        let chain = Chain::parse(&read(&mut file, &path)?, &public)?;
        Ok(Receipts {
            earlier: self.earlier_receipts(&public)?,
            key,
            chain,
            path,
            file,
        })
    }
}

fn read(file: &mut File, path: &Path) -> Result<String, ToolError> {
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| cannot("read", path, &e))?;
    Ok(text)
}

#[cfg(test)]
mod tests;
