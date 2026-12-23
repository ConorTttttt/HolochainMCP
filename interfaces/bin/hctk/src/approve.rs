//! `hctk approve`: the only place that sends a write.

use async_trait::async_trait;
use hctk_approval::{sha256, Approval, Chain, State, Store};
use hctk_cli_host::visible;
use hctk_conductor_client::admin::{default_write_path, AskPassphrase, WriteKey};
use hctk_conductor_client::{AppClient, Session};
use hctk_happ_manifest::{Bundle, Prepared, Tool};
use hctk_ops::{Ctx, Effect, ErrorCode, OpMeta, Operation, ToolError};
use hctk_profile::Environment;
use holochain_client::ExternIO;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const CONNECT: Duration = Duration::from_secs(20);
/// Longer than a person may take to answer and a call may last. This limit must never
/// be the one that ends a write.
const ATTENDED: Duration = Duration::from_secs(15 * 60);

pub struct Approve(pub Arc<dyn AskPassphrase>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveIn {
    /// The approval's id, which the write tool returned
    id: String,
    /// The read-only credentials file, if not in the default place
    credentials: Option<String>,
    /// The sealed write key, if not in the default place
    write_key: Option<String>,
}

#[async_trait]
impl Operation for Approve {
    type In = ApproveIn;
    type Out = Approval;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "approve",
            "Show a prepared write in full, ask for the write key's passphrase, and send it. \
             Each approval works once. Never on a live profile.",
            Effect::Write,
            ATTENDED,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: ApproveIn) -> Result<Approval, ToolError> {
        if cx.profile.environment() == Environment::Live {
            return Err(ToolError::new(
                ErrorCode::PolicyDenied,
                "hctk writes nothing on a live profile",
            ));
        }
        let store = Store::new(cx)?;
        let shown = store.review(&input.id)?;
        let (bundle, tool, prepared) = matching(&shown)?;
        bundle.check_profile(cx)?;

        let reader = Session::new(input.credentials.map(PathBuf::from)).credentials(cx)?;
        bundle.check_cell(&reader)?;
        let cell = reader.cell_id();
        if cell.dna_hash().to_string() != shown.dna_hash
            || cell.agent_pubkey().to_string() != shown.agent
        {
            return Err(ToolError::new(
                ErrorCode::DnaHashMismatch,
                format!("approval `{}` is for another cell", shown.id),
            )
            .with_hint("The app or its agent changed. Prepare the write again."));
        }
        let path = match input.write_key {
            Some(path) => path.into(),
            None => default_write_path(cx)?,
        };
        let key = WriteKey::load(&path, cx, &reader)?;
        // Before the passphrase. The digests in a record have no key, so a forged one can be
        // perfectly consistent, and only this says which bundles a person chose.
        if !key.pins(bundle.sha256()) {
            return Err(ToolError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "the write key was not made for the bundle in {} (SHA-256 {}), so nothing \
                     was sent",
                    bundle.directory().display(),
                    bundle.sha256()
                ),
            )
            .with_hint(
                "If you built this bundle and trust it, run `hctk grant create_write` with \
                 --replace, and --bundle for each bundle that you use.",
            ));
        }
        let granted = key.functions().get(tool.zome());
        if !granted.is_some_and(|functions| functions.iter().any(|f| f == tool.function())) {
            return Err(ToolError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "the write key was not granted {}.{}",
                    tool.zome(),
                    tool.function()
                ),
            )
            .with_hint(
                "Add it to [grant.write_functions], and run `hctk grant create_write` with \
                 --replace.",
            ));
        }

        let passphrase = self
            .0
            .ask(&review(&shown, bundle.directory()), false)
            .await?;
        let (writer, receipt_key) = key.unlock(reader, &passphrase)?;
        // Before the claim, so that a conductor that is down does not use it up.
        let app = AppClient::connect(&writer, CONNECT).await?;
        let receipts = store.open_receipts(receipt_key)?;
        eprintln!("{}", summary(receipts.chain()));
        let claim = store.claim(&shown, &prepared.encoded, receipts)?;

        let payload = ExternIO::from(prepared.encoded);
        let sent = app
            .call_raw(
                tool.zome(),
                tool.function(),
                Effect::Write,
                payload,
                tool.timeout(),
            )
            .await;
        let (state, outcome, error) = match sent {
            Ok(output) => {
                // The write happened, whether or not its answer can be read. An error
                // here would invite somebody to send it again.
                let outcome = match tool.read_output(&output) {
                    Ok(value) => json!({ "output": value }),
                    Err(error) => json!({ "unreadable_output": error.message }),
                };
                (State::Executed, outcome, None)
            }
            Err(error) => {
                let error = unsure(error);
                let state = match error.code {
                    ErrorCode::OutcomeUnknown => State::OutcomeUnknown,
                    _ => State::Failed,
                };
                let outcome = json!({ "code": error.code, "message": error.message });
                (state, outcome, Some(error))
            }
        };
        let saved = claim.finish(state, outcome);
        match (error, saved) {
            (Some(error), _) => Err(error.with_context("approval", shown.id)),
            (None, Ok(approval)) => Ok(approval),
            (None, Err(error)) => Err(ToolError::new(
                ErrorCode::OutcomeUnknown,
                format!(
                    "the write succeeded, but its record was not saved: {}",
                    error.message
                ),
            )
            .with_hint("Do not send it again.")
            .with_context("approval", shown.id)),
        }
    }
}

/// An answer that cannot be read says nothing about whether the write landed.
fn unsure(error: ToolError) -> ToolError {
    if error.code != ErrorCode::DecodeError {
        return error;
    }
    ToolError::new(ErrorCode::OutcomeUnknown, error.message)
        .with_hint("Read the chain to find the outcome. Do not send it again.")
}

/// Finds the tool that prepared a record, and encodes its payload again. Anything that
/// differs from the time it was prepared ends here, before a person is asked.
fn matching(shown: &Approval) -> Result<(Bundle, Tool, Prepared), ToolError> {
    let differs = |what: &str| {
        ToolError::new(
            ErrorCode::ApprovalDigestMismatch,
            format!("approval `{}`: {what}, so nothing was sent", shown.id),
        )
        .with_hint("Prepare the write again.")
    };
    let bundle = Bundle::load(Path::new(&shown.bundle))?;
    if bundle.sha256() != shown.bundle_sha256 {
        return Err(differs("its bundle was built again since"));
    }
    let tool = bundle.tool(&shown.tool).filter(|tool| {
        tool.writes()
            && tool.name() == shown.tool
            && tool.zome() == shown.zome
            && tool.function() == shown.function
    });
    let tool = tool
        .cloned()
        .ok_or_else(|| differs("its bundle has no such write"))?;
    let prepared = tool.prepare(&shown.payload).ok().filter(|prepared| {
        prepared.input == shown.payload && sha256(&prepared.encoded) == shown.payload_sha256
    });
    let prepared = prepared.ok_or_else(|| differs("its payload was changed"))?;
    Ok((bundle, tool, prepared))
}

/// What a person can compare with their own memory. Receipts that are missing from the end
/// leave no other trace.
fn summary(chain: &Chain) -> String {
    match chain.last() {
        None => "Receipts: none yet for this write key.".to_owned(),
        Some(last) => format!(
            "Receipts: {}, all valid. The last is for {} ({}), at {}.",
            chain.len(),
            visible(&last.approval),
            visible(&last.tool),
            visible(&last.at),
        ),
    }
}

/// Everything that a person needs to decide. An assistant may have written the payload,
/// so nothing in it may move the cursor or hide.
fn review(shown: &Approval, bundle: &Path) -> String {
    let payload = format!("{:#}", sorted(&shown.payload));
    let payload: Vec<String> = payload
        .lines()
        .map(|line| format!("    {}", visible(line)))
        .collect();
    format!(
        "Approval {}\n  tool:        {}\n  calls:       {}.{}\n  environment: {} (profile {})\n  \
         DNA:         {}\n  agent:       {}\n  expires:     {}\n  bundle:      {}\n  bundle SHA-256:  {}\n  \
         payload SHA-256: {}\n  \
         payload:\n{}\n\nThe passphrase sends this write, which stays on the agent's source \
         chain for ever.",
        shown.id,
        shown.tool,
        shown.zome,
        shown.function,
        shown.environment,
        shown.profile,
        shown.dna_hash,
        shown.agent,
        shown.expires_at,
        visible(&bundle.display().to_string()),
        shown.bundle_sha256,
        shown.payload_sha256,
        payload.join("\n"),
    )
}

/// The same order each time, whatever else is in the build.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut fields: Vec<_> = fields.iter().collect();
            fields.sort_unstable_by_key(|(name, _)| *name);
            let fields = fields.into_iter();
            Value::Object(fields.map(|(k, v)| (k.clone(), sorted(v))).collect())
        }
        Value::Array(items) => items.iter().map(sorted).collect(),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_review_shows_the_whole_payload_and_hides_nothing() {
        let shown: Approval = serde_json::from_value(json!({
            "id": "apr_X", "environment": "sandbox", "profile": "p", "dna_hash": "uhC0k",
            "agent": "uhCAk", "tool": "notes.create_note", "zome": "notes",
            "function": "create_note",
            "payload": { "body": "a\u{1b}[2Kb\u{202e}c\u{200b}\nd", "title": "x".repeat(5000) },
            "payload_sha256": "00", "bundle": "/b", "bundle_sha256": "11",
            "created_at": "now", "expires_at": "later", "record_sha256": "22",
            "state": "pending",
        }))
        .unwrap();
        let text = review(&shown, Path::new("/tmp/b\u{1b}[2K\nundle"));
        assert!(text.contains(&"x".repeat(5000)));
        assert!(!text.chars().any(|c| c.is_control() && c != '\n'), "{text}");
        assert!(text.contains("\\u{202e}c\\u{200b}\\nd"), "{text}");
        assert!(text.contains("/tmp/b\\u{1b}[2K\\u{a}undle"), "{text}");
        assert!(text.contains("bundle SHA-256:  11"), "{text}");
        assert!(text.contains("notes.create_note") && text.contains("later"));
    }

    #[test]
    fn an_unreadable_answer_is_not_a_failure() {
        let error = unsure(ToolError::new(ErrorCode::DecodeError, "garbled"));
        assert_eq!(error.code, ErrorCode::OutcomeUnknown);
        let error = unsure(ToolError::new(ErrorCode::ZomeError, "refused"));
        assert_eq!(error.code, ErrorCode::ZomeError);
    }
}
