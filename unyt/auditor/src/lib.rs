//! Tool 3, second half: checks an agent's Unyt account, and explains a transaction.
//!
//! The checks recompute every figure from the definitions that each transaction named.
//! Explanations come from fixed templates, so no model writes a figure.

mod audit;
mod explain;
mod fee;
#[cfg(test)]
mod tests;

pub use audit::{audit, Finding, Kind, Opening, Report};

use async_trait::async_trait;
use hctk_ledger::{Origin, Reading, Source};
use hctk_ops::{Ctx, Effect, OpMeta, Operation, Registry, ToolError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Adds `unyt.audit` and `unyt.explain`.
pub fn register(registry: &mut Registry, source: Source) -> Result<(), ToolError> {
    registry.register(Audit(source.clone()))?;
    registry.register(explain::Explain(source))
}

struct Audit(Source);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AuditIn {
    /// Read the whole account again, and ignore the checkpoint that an earlier audit left
    #[serde(default)]
    full: bool,
}

#[derive(Serialize, JsonSchema)]
struct AuditOut {
    source: Origin,
    agent: String,
    /// How the account was read, and whether from a checkpoint.
    reading: Reading,
    #[serde(flatten)]
    report: Report,
}

#[async_trait]
impl Operation for Audit {
    type In = AuditIn;
    type Out = AuditOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "unyt.audit",
            "Recompute this agent's Unyt history back to the start of its chain: each amount and \
             fee, that each balance follows from the one before, and that every unit is defined. \
             Lists what does not agree, every record it could not read, and what it could not \
             check. A later audit reads only new records, unless `full` is given.",
            Effect::ReadNetwork,
            Duration::from_secs(600),
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: AuditIn) -> Result<AuditOut, ToolError> {
        let (book, reading) = self.0.book(cx, input.full).await?;
        let report = audit(&book);
        if report.findings.is_empty() {
            self.0.keep(cx, &book)?;
        }
        Ok(AuditOut {
            source: (&self.0).into(),
            agent: book.agent.to_string(),
            reading,
            report,
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExplainIn {
    /// The transaction's ID, from `unyt.history`
    transaction: String,
}
