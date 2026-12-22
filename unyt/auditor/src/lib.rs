//! Tool 3, second half: checks an agent's Unyt account, and explains a transaction.
//!
//! The checks recompute every figure from the definitions that each transaction named.
//! Explanations come from fixed templates, so no model writes a figure.

mod audit;
mod explain;
mod fee;
#[cfg(test)]
mod tests;

pub use audit::{audit, Finding, Kind, Report};

use async_trait::async_trait;
use hctk_ledger::{Nothing, Origin, Source};
use hctk_ops::{Ctx, Effect, OpMeta, Operation, Registry, ToolError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// How many transactions an audit reads. An older account is audited in part, and the
/// result says so.
const AUDITED: usize = 1_000;

/// Adds `unyt.audit` and `unyt.explain`.
pub fn register(registry: &mut Registry, source: Source) -> Result<(), ToolError> {
    registry.register(Audit(source.clone()))?;
    registry.register(explain::Explain(source))
}

struct Audit(Source);

#[derive(Serialize, JsonSchema)]
struct AuditOut {
    source: Origin,
    agent: String,
    #[serde(flatten)]
    report: Report,
}

#[async_trait]
impl Operation for Audit {
    type In = Nothing;
    type Out = AuditOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "unyt.audit",
            "Recompute this agent's Unyt history: each fee, that each balance follows from the \
             one before, and that every unit is defined. Lists what does not agree, and what it \
             could not check.",
            Effect::ReadNetwork,
            Duration::from_secs(120),
        );
        META
    }

    async fn run(&self, cx: &Ctx, _: Nothing) -> Result<AuditOut, ToolError> {
        let book = self.0.book(cx, AUDITED).await?;
        Ok(AuditOut {
            source: (&self.0).into(),
            agent: book.agent.to_string(),
            report: audit(&book),
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ExplainIn {
    /// The transaction's ID, from `unyt.history`
    transaction: String,
}
