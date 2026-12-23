//! Turns conductor errors into the toolkit's own.

use hctk_ops::{Effect, ErrorCode, ToolError};
use holochain_client::ConductorApiError;
use holochain_conductor_api::ExternalApiWireError as Wire;
use holochain_websocket::WebsocketError;
use std::time::Duration;

/// Maps an error met while doing `action`, a phrase such as "calling notes.list".
///
/// `effect` is what the request could have changed. A write that gets no answer has
/// an unknown outcome, and a read that gets none can be sent again.
pub fn conductor_error(error: ConductorApiError, effect: Effect, action: &str) -> ToolError {
    match error {
        ConductorApiError::ExternalApiWireError(wire) => wire_error(wire, effect, action),
        ConductorApiError::WebsocketError(WebsocketError::Timeout(_)) => {
            unanswered(effect, action, ErrorCode::RequestTimeout, "timed out")
        }
        ConductorApiError::WebsocketError(WebsocketError::Deserialize(e)) => ToolError::new(
            ErrorCode::DecodeError,
            format!("cannot read the conductor's reply while {action}: {e}"),
        ),
        ConductorApiError::WebsocketError(e) => unanswered(
            effect,
            action,
            ErrorCode::ConductorUnavailable,
            &e.to_string(),
        ),
        ConductorApiError::IoError(e) => unanswered(
            effect,
            action,
            ErrorCode::ConductorUnavailable,
            &e.to_string(),
        ),
        // These fail before anything is sent.
        e @ (ConductorApiError::FreshNonceError(_)
        | ConductorApiError::SignZomeCallError(_)
        | ConductorApiError::CellNotFound
        | ConductorApiError::AppNotFound) => {
            ToolError::invalid_input(format!("{e}, while {action}"))
        }
    }
}

/// The deadline for a request passed on this side of the socket.
pub(crate) fn timed_out(effect: Effect, action: &str, limit: Duration) -> ToolError {
    unanswered(
        effect,
        action,
        ErrorCode::RequestTimeout,
        &format!("no answer within {limit:?}"),
    )
}

fn unanswered(effect: Effect, action: &str, code: ErrorCode, reason: &str) -> ToolError {
    if effect == Effect::Write {
        return ToolError::new(
            ErrorCode::OutcomeUnknown,
            format!("lost the conductor while {action}, which may have taken effect: {reason}"),
        )
        .with_hint("Read the chain to find the outcome. Do not send it again.");
    }
    ToolError::new(
        code,
        format!("no answer from the conductor while {action}: {reason}"),
    )
}

fn wire_error(error: Wire, effect: Effect, action: &str) -> ToolError {
    match error {
        // Never repeat the conductor's text for these two. It prints the caller's
        // capability secret, or its signature, in full.
        Wire::ZomeCallUnauthorized(text) => {
            let (reason, hint) = refusal(&text);
            ToolError::new(
                ErrorCode::ZomeCallUnauthorised,
                format!("the conductor refused this key while {action}"),
            )
            .with_hint(hint)
            .with_context("reason", reason)
        }
        Wire::ZomeCallAuthenticationFailed(_) => ToolError::new(
            ErrorCode::ZomeCallUnauthorised,
            format!("the conductor rejected the signature while {action}"),
        )
        .with_hint("The credentials file may be damaged. Create a new grant.")
        .with_context("reason", "BadSignature"),
        Wire::Deserialization(text) => ToolError::new(
            ErrorCode::DecodeError,
            format!("the conductor could not read the request while {action}: {text}"),
        ),
        Wire::InternalError(text) if chain_is_busy(&text) => {
            unanswered(effect, action, ErrorCode::RequestTimeout, &text)
        }
        // A write is left to the general case, because nothing may send it again.
        Wire::InternalError(text) if effect != Effect::Write && cell_is_starting(&text) => {
            ToolError::new(
                ErrorCode::ConductorUnavailable,
                format!("the conductor is still starting this cell, so it refused {action}"),
            )
            .with_hint("Try again in a moment.")
            .with_context("reason", CELL_STARTING)
        }
        Wire::InternalError(text)
        | Wire::RibosomeError(text)
        | Wire::DnaReadError(text)
        | Wire::CountersigningSessionError(text) => ToolError::new(
            ErrorCode::ZomeError,
            format!("the conductor reported an error while {action}: {text}"),
        ),
    }
}

/// The conductor gave up on its own source chain. The commit may have landed.
fn chain_is_busy(text: &str) -> bool {
    ham::is_source_chain_pressure(&anyhow::anyhow!(text.to_owned()))
}

const CELL_STARTING: &str = "cell_starting";

/// After a restart, the conductor opens its ports before it starts the cells. It refuses a
/// call in between without running it.
fn cell_is_starting(text: &str) -> bool {
    let debug = text.contains("CellNotRunning(") && text.contains("NotStarted)");
    debug || text.contains("the cell has not finished starting")
}

/// Whether this error means that the same read will work in a moment.
pub(crate) fn is_starting(error: &ToolError) -> bool {
    let reason = error.context.get("reason");
    reason.is_some_and(|reason| reason == CELL_STARTING)
}

/// The reason in an unauthorised reply, and what to do about it.
fn refusal(text: &str) -> (&'static str, &'static str) {
    if text.contains("BadCapGrant") {
        (
            "BadCapGrant",
            "The grant does not list this function, or it was revoked. The key can only read.",
        )
    } else if text.contains("BadNonce") {
        (
            "BadNonce",
            "The call was a repeat or had expired. Check that the clocks agree.",
        )
    } else if text.contains("BlockedProvenance") {
        ("BlockedProvenance", "The conductor has blocked this key.")
    } else {
        (
            "Unknown",
            "The conductor gave a reason that hctk does not know.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const READ: Effect = Effect::ReadNetwork;

    fn wire(error: Wire, effect: Effect) -> ToolError {
        let error = ConductorApiError::ExternalApiWireError(error);
        conductor_error(error, effect, "calling notes.create")
    }

    #[test]
    fn a_refused_grant_is_unauthorised_and_does_not_repeat_the_secret() {
        // The text that holochain 0.7 sends, with its byte-by-byte secret.
        let text = "Call was not authorized with reason BadCapGrant, cap secret \
                    Some([201, 202, 203]) to call the function create in zome notes";
        for effect in [READ, Effect::Write] {
            let error = wire(Wire::ZomeCallUnauthorized(text.into()), effect);
            assert_eq!(error.code, ErrorCode::ZomeCallUnauthorised);
            assert_eq!(error.exit_code(), 6);
            assert_eq!(error.context["reason"], "BadCapGrant");
            assert!(!error.to_json().to_string().contains("201"), "{error:?}");
        }
        let text = "Authentication failure. Bad signature [201, 202] by provenance x.";
        let error = wire(Wire::ZomeCallAuthenticationFailed(text.into()), READ);
        assert_eq!(error.exit_code(), 6);
        assert!(!error.to_json().to_string().contains("201"), "{error:?}");
    }

    #[test]
    fn a_lost_connection_is_retryable_for_reads_and_unknown_for_writes() {
        let closed = || {
            let close = WebsocketError::Close("ConnectionClosed".into());
            ConductorApiError::WebsocketError(close)
        };
        let refused = || std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        for error in [closed(), refused().into()] {
            let error = conductor_error(error, READ, "reading");
            assert_eq!(error.code, ErrorCode::ConductorUnavailable);
            assert_eq!(error.exit_code(), 4);
        }
        let error = conductor_error(closed(), Effect::Write, "granting");
        assert_eq!(error.code, ErrorCode::OutcomeUnknown);
        assert_eq!(error.exit_code(), 8);
    }

    #[tokio::test]
    async fn a_timeout_is_not_a_lost_connection() {
        let elapsed = || async {
            let never = std::future::pending::<()>();
            let elapsed = tokio::time::timeout(Duration::ZERO, never).await;
            ConductorApiError::WebsocketError(elapsed.unwrap_err().into())
        };
        let read = conductor_error(elapsed().await, READ, "reading");
        assert_eq!(read.code, ErrorCode::RequestTimeout);
        assert_eq!(read.exit_code(), 5);
        let write = conductor_error(elapsed().await, Effect::Write, "granting");
        assert_eq!(write.code, ErrorCode::OutcomeUnknown);
    }

    #[test]
    fn a_cell_that_is_starting_is_worth_waiting_for_unless_it_was_a_write() {
        // The text that holochain 0.7.2 sent.
        let call = "Conductor returned an error while using a ConductorApi: CellNotRunning(\
                    CellId(DnaHash(uhC0k), AgentPubKey(uhCAk))";
        let starting = || Wire::InternalError(format!("{call}, NotStarted)"));
        let error = wire(starting(), READ);
        assert_eq!(error.code, ErrorCode::ConductorUnavailable);
        assert_eq!(error.retry, hctk_ops::Retry::AfterBackoff);
        assert!(is_starting(&error));
        assert!(!is_starting(&wire(starting(), Effect::Write)));
        // Waiting does not help here.
        let disabled = Wire::InternalError(format!("{call}, CloneCellDisabled)"));
        assert_eq!(wire(disabled, READ).code, ErrorCode::ZomeError);
    }

    #[test]
    fn zome_and_chain_errors_are_told_apart() {
        let zome = wire(Wire::RibosomeError("guest failed".into()), Effect::Write);
        assert_eq!(zome.code, ErrorCode::ZomeError);
        let busy = || Wire::InternalError("Source chain error: deadline has elapsed".into());
        assert_eq!(wire(busy(), READ).code, ErrorCode::RequestTimeout);
        assert_eq!(wire(busy(), Effect::Write).code, ErrorCode::OutcomeUnknown);
        let input = wire(Wire::Deserialization("bad".into()), READ);
        assert_eq!(input.code, ErrorCode::DecodeError);
    }
}
