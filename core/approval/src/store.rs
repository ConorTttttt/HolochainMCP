//! The directory of records: `$XDG_STATE_HOME/hctk/<environment>/approvals`.

use crate::{rfc3339, sha256, Approval, State};
use chrono::{DateTime, Utc};
use hctk_ops::{Ctx, ErrorCode, ToolError};
use serde_json::{json, Value};
use std::fs::{DirBuilder, File};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const PREFIX: &str = "apr_";
/// 48 bits of time and 80 of chance, five bits to a character.
const ID_CHARS: usize = 26;
/// Crockford's alphabet, which leaves out letters that look like digits.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const AUDIT_LOG: &str = "audit.jsonl";

/// What a write tool asks a person for.
#[derive(Clone, Debug)]
pub struct Request {
    pub dna_hash: String,
    pub agent: String,
    pub tool: String,
    pub zome: String,
    pub function: String,
    pub payload: Value,
    /// The MessagePack form of `payload`.
    pub encoded: Vec<u8>,
    pub bundle: String,
    pub bundle_sha256: String,
}

/// The approval records of one profile.
#[derive(Clone, Debug)]
pub struct Store {
    environment: String,
    profile: String,
    /// Holds the audit log, and `approvals/`.
    root: PathBuf,
    lifetime: std::time::Duration,
}

impl Store {
    pub fn new(cx: &Ctx) -> Result<Self, ToolError> {
        let root = cx.profile.state_dir().ok_or_else(|| {
            ToolError::invalid_input("neither XDG_STATE_HOME nor HOME is set")
                .with_hint("Approval records are kept under one of them.")
        })?;
        Ok(Self::at(cx, root))
    }

    pub(crate) fn at(cx: &Ctx, root: PathBuf) -> Self {
        Self {
            environment: cx.profile.environment().as_str().to_owned(),
            profile: cx.profile.name().to_owned(),
            root,
            lifetime: cx.profile.approval_lifetime(),
        }
    }

    /// Writes a pending record. Nothing else happens until a person approves it.
    pub fn create(&self, request: Request) -> Result<Approval, ToolError> {
        let now = Utc::now();
        let mut approval = Approval {
            id: new_id(now)?,
            environment: self.environment.clone(),
            profile: self.profile.clone(),
            dna_hash: request.dna_hash,
            agent: request.agent,
            tool: request.tool,
            zome: request.zome,
            function: request.function,
            payload: request.payload,
            payload_sha256: sha256(&request.encoded),
            bundle: request.bundle,
            bundle_sha256: request.bundle_sha256,
            created_at: rfc3339(now),
            expires_at: rfc3339(now + self.lifetime),
            record_sha256: String::new(),
            state: State::Pending,
            untrusted_outcome: None,
        };
        approval.record_sha256 = approval.digest();
        self.save(&approval)?;
        Ok(approval)
    }

    /// Reads one record of this profile.
    pub fn get(&self, id: &str) -> Result<Approval, ToolError> {
        let mut approval = self.read(id)?;
        if approval.state == State::Pending && approval.has_expired(Utc::now()) {
            approval.state = State::Expired;
        }
        Ok(approval)
    }

    /// As it is on disk, where an expired record may still say `pending`.
    pub(crate) fn read(&self, id: &str) -> Result<Approval, ToolError> {
        let path = self.file(id, "json")?;
        let text = std::fs::read_to_string(&path).map_err(|e| match e.kind() {
            ErrorKind::NotFound => ToolError::invalid_input(format!(
                "no approval `{id}` in the {} environment",
                self.environment
            ))
            .with_hint("Check the id, and that --profile is the one that prepared it."),
            _ => cannot("read", &path, &e),
        })?;
        // The position only: a parse error can quote the payload.
        let approval: Approval = serde_json::from_str(&text).map_err(|e| {
            ToolError::new(
                ErrorCode::ApprovalDigestMismatch,
                format!("approval `{id}` is damaged at line {}", e.line()),
            )
            .with_hint("Prepare it again.")
        })?;
        if approval.id != id {
            return Err(ToolError::new(
                ErrorCode::ApprovalDigestMismatch,
                format!("the file of approval `{id}` holds another record"),
            )
            .with_hint("Prepare it again."));
        }
        if approval.environment != self.environment || approval.profile != self.profile {
            return Err(ToolError::new(
                ErrorCode::EnvironmentMismatch,
                format!("approval `{id}` belongs to another profile"),
            )
            .with_hint("Use the profile that prepared it."));
        }
        Ok(approval)
    }

    /// Every readable record of this profile, newest first.
    pub fn list(&self) -> Result<Vec<Approval>, ToolError> {
        let directory = self.records();
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(cannot("read", &directory, &e)),
        };
        let mut found: Vec<Approval> = entries
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().into_string().ok()?;
                self.get(name.strip_suffix(".json")?).ok()
            })
            .collect();
        // An id starts with its time.
        found.sort_unstable_by(|a, b| b.id.cmp(&a.id));
        Ok(found)
    }

    /// Replaces a record, and logs its state. The log comes first, so that nothing
    /// happens without a trace.
    pub(crate) fn save(&self, approval: &Approval) -> Result<(), ToolError> {
        let directory = self.records();
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)
            .map_err(|e| cannot("create", &directory, &e))?;
        self.log(approval)?;
        let path = self.file(&approval.id, "json")?;
        let write = || {
            // `tempfile` creates the file with mode 0600, whatever the umask.
            let mut file = NamedTempFile::new_in(&directory)?;
            file.write_all(&serde_json::to_vec_pretty(approval)?)?;
            file.as_file().sync_all()?;
            file.persist(&path)?;
            std::io::Result::Ok(())
        };
        write().map_err(|e| cannot("write", &path, &e))
    }

    /// Adds one line to the audit log. It has the digests and not the payload.
    fn log(&self, approval: &Approval) -> Result<(), ToolError> {
        let line = json!({
            "at": rfc3339(Utc::now()),
            "approval": approval.id,
            "state": approval.state,
            "profile": approval.profile,
            "tool": approval.tool,
            "dna_hash": approval.dna_hash,
            "agent": approval.agent,
            "payload_sha256": approval.payload_sha256,
        });
        let path = self.root.join(AUDIT_LOG);
        let append = || {
            let mut file = File::options()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&path)?;
            // In one write, so that two programs cannot mix their lines.
            file.write_all(format!("{line}\n").as_bytes())?;
            file.sync_all()
        };
        append().map_err(|e| cannot("write", &path, &e))
    }

    #[cfg(any(feature = "execute", test))]
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    fn records(&self) -> PathBuf {
        self.root.join("approvals")
    }

    /// Refuses an id that could name a file elsewhere.
    pub(crate) fn file(&self, id: &str, extension: &str) -> Result<PathBuf, ToolError> {
        if !is_id(id) {
            return Err(ToolError::invalid_input(format!(
                "expected an approval id: `{PREFIX}` and {ID_CHARS} letters and digits"
            )));
        }
        Ok(self.records().join(format!("{id}.{extension}")))
    }
}

pub(crate) fn is_id(text: &str) -> bool {
    text.strip_prefix(PREFIX)
        .is_some_and(|rest| rest.len() == ID_CHARS && rest.bytes().all(|b| ALPHABET.contains(&b)))
}

fn new_id(now: DateTime<Utc>) -> Result<String, ToolError> {
    let mut random = [0; 16];
    getrandom::fill(&mut random[6..])
        .map_err(|e| ToolError::invalid_input(format!("the system gave no randomness: {e}")))?;
    let time = u128::from(now.timestamp_millis().unsigned_abs()) << 80;
    let number = u128::from_be_bytes(random) | time;
    let characters = (0..ID_CHARS).rev().map(|place| {
        let index = (number >> (5 * place)) & 31;
        char::from(ALPHABET[index as usize])
    });
    Ok(PREFIX.chars().chain(characters).collect())
}

pub(crate) fn cannot(action: &str, path: &Path, error: &std::io::Error) -> ToolError {
    ToolError::invalid_input(format!("cannot {action} {}: {error}", path.display()))
}
