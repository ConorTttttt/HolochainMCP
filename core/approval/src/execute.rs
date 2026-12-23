//! Using an approval up. For the `hctk` command line only.

use crate::store::cannot;
use crate::{rfc3339, sha256, Approval, Receipts, State, Store};
use chrono::Utc;
use hctk_ops::{ErrorCode, ToolError};
use serde_json::{json, Value};
use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::fs::OpenOptionsExt;

/// The right to send one write, once.
#[must_use = "a claimed approval stays `executing` until it is finished"]
#[derive(Debug)]
pub struct Claim {
    store: Store,
    approval: Approval,
}

impl Store {
    /// Reads a record that a person could approve now, or says why they cannot.
    pub fn review(&self, id: &str) -> Result<Approval, ToolError> {
        let mut approval = self.read(id)?;
        if approval.digest() != approval.record_sha256 {
            return Err(changed(id, "was changed after it was prepared"));
        }
        let used = self.file(id, "used")?;
        match approval.state {
            State::Executing | State::OutcomeUnknown => {
                return Err(ToolError::new(
                    ErrorCode::OutcomeUnknown,
                    format!("approval `{id}` was already sent, and may have taken effect"),
                )
                .with_hint("Read the chain to find the outcome. Do not send it again."));
            }
            // A record put back to `pending` still has its marker.
            State::Pending if used.exists() => return Err(spent(id, "used")),
            State::Pending => {}
            done => return Err(spent(id, done.as_str())),
        }
        if approval.has_expired(Utc::now()) {
            self.mark(id)?;
            approval.state = State::Expired;
            self.save(&approval)?;
            return Err(ToolError::new(
                ErrorCode::ApprovalExpired,
                format!("approval `{id}` expired at {}", approval.expires_at),
            )
            .with_hint("Prepare it again."));
        }
        Ok(approval)
    }

    /// Takes the one right to send what `shown` describes.
    ///
    /// `shown` is what the person saw, and `encoded` the bytes about to be sent. The
    /// record is read again, so a change made since then is caught. `receipts` is the
    /// checked chain of the open write key. It gains a receipt before this returns, so
    /// nothing can be sent without one, and it stays locked until then.
    pub fn claim(
        &self,
        shown: &Approval,
        encoded: &[u8],
        mut receipts: Receipts,
    ) -> Result<Claim, ToolError> {
        let id = &shown.id;
        let mut approval = self.review(id)?;
        if approval != *shown {
            return Err(changed(id, "changed while it was being reviewed"));
        }
        if sha256(encoded) != approval.payload_sha256 {
            return Err(changed(id, "does not have the payload that was prepared"));
        }
        // Holds even if the record and its marker were put back as they were.
        receipts.check_unused(id)?;
        self.mark(id)?;
        approval.state = State::Executing;
        self.save(&approval)?;
        let claim = Claim {
            store: self.clone(),
            approval,
        };
        match receipts.append(&claim.approval, rfc3339(Utc::now())) {
            Ok(()) => Ok(claim),
            Err(error) => {
                // The marker is spent, but `executing` would say that it may have been sent.
                let outcome = json!({ "code": error.code, "message": "not sent: no receipt" });
                claim.finish(State::Failed, outcome)?;
                Err(error.with_hint("Nothing was sent. Prepare the write again."))
            }
        }
    }

    /// Ends a pending record without sending it.
    pub fn reject(&self, id: &str) -> Result<Approval, ToolError> {
        let mut approval = self.review(id)?;
        self.mark(id)?;
        approval.state = State::Rejected;
        self.save(&approval)?;
        Ok(approval)
    }

    /// Leaves a marker that only one caller can create, and that nothing removes.
    fn mark(&self, id: &str) -> Result<(), ToolError> {
        let path = self.file(id, "used")?;
        let created = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .and_then(|file| file.sync_all());
        created.map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => spent(id, "used"),
            _ => cannot("write", &path, &e),
        })
    }
}

impl Claim {
    /// Records what came of the write.
    pub fn finish(mut self, state: State, outcome: Value) -> Result<Approval, ToolError> {
        self.approval.state = state;
        self.approval.untrusted_outcome = Some(outcome);
        self.store.save(&self.approval)?;
        Ok(self.approval)
    }
}

fn spent(id: &str, how: &str) -> ToolError {
    ToolError::new(
        ErrorCode::ApprovalRequired,
        format!("approval `{id}` was already {how}, and each works once"),
    )
    .with_hint("Prepare the write again to get a new approval.")
}

fn changed(id: &str, how: &str) -> ToolError {
    ToolError::new(
        ErrorCode::ApprovalDigestMismatch,
        format!("approval `{id}` {how}, so nothing was sent"),
    )
    .with_hint("Prepare the write again.")
}
