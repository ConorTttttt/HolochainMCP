//! `approval.list` and `approval.show`, and for a person `approval.reject`.

use crate::{Approval, State, Store};
use async_trait::async_trait;
use hctk_ops::{Ctx, Effect, OpMeta, Operation, Registry, ToolError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const LOCAL: Duration = Duration::from_secs(10);
const DEFAULT_LIMIT: u32 = 20;

/// Adds the operations that only read. Safe for a server.
pub fn register(registry: &mut Registry) -> Result<(), ToolError> {
    registry.register(List)?;
    registry.register(Show)
}

/// Adds the operation that ends a record. For the `hctk` command line only.
#[cfg(any(feature = "execute", test))]
pub fn register_reject(registry: &mut Registry) -> Result<(), ToolError> {
    registry.register(Reject)
}

struct List;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListIn {
    /// Only records in this state
    state: Option<State>,
    /// At most this many, newest first [default: 20]
    #[schemars(range(min = 1, max = 100))]
    limit: Option<u32>,
}

#[derive(Serialize, JsonSchema)]
struct ListOut {
    approvals: Vec<Line>,
    /// Whether there are more than `limit`.
    more: bool,
}

#[derive(Serialize, JsonSchema)]
struct Line {
    id: String,
    state: State,
    tool: String,
    created_at: String,
    expires_at: String,
}

#[async_trait]
impl Operation for List {
    type In = ListIn;
    type Out = ListOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "approval.list",
            "List the writes that this profile's tools have prepared, and what became of each.",
            Effect::ReadLocal,
            LOCAL,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: ListIn) -> Result<ListOut, ToolError> {
        let limit = input.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=100).contains(&limit) {
            return Err(ToolError::invalid_input("`limit` must be 1 to 100"));
        }
        let mut found = Store::new(cx)?.list()?;
        found.retain(|approval| input.state.is_none_or(|state| state == approval.state));
        let more = found.len() > limit as usize;
        found.truncate(limit as usize);
        let approvals = found.into_iter().map(|approval| Line {
            id: approval.id,
            state: approval.state,
            tool: approval.tool,
            created_at: approval.created_at,
            expires_at: approval.expires_at,
        });
        Ok(ListOut {
            approvals: approvals.collect(),
            more,
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OneIn {
    /// The approval's id, such as the `approval_id` that a write tool returned
    id: String,
}

struct Show;

#[async_trait]
impl Operation for Show {
    type In = OneIn;
    type Out = Approval;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "approval.show",
            "Show one prepared write: its payload, its state and, once a person has approved \
             it, its outcome.",
            Effect::ReadLocal,
            LOCAL,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: OneIn) -> Result<Approval, ToolError> {
        Store::new(cx)?.get(&input.id)
    }
}

/// It has [`Effect::Write`] so that no server can drop a write that a person expects.
#[cfg(any(feature = "execute", test))]
struct Reject;

#[cfg(any(feature = "execute", test))]
#[async_trait]
impl Operation for Reject {
    type In = OneIn;
    type Out = Approval;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "approval.reject",
            "Refuse a prepared write, so that nobody can approve it later.",
            Effect::Write,
            LOCAL,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: OneIn) -> Result<Approval, ToolError> {
        Store::new(cx)?.reject(&input.id)
    }
}
