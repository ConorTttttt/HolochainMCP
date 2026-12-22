//! The documentation operations.

use crate::{IndexHandle, SearchOutput, Source, SymbolKind};
use async_trait::async_trait;
use hctk_ops::{Ctx, Effect, OpMeta, Operation, Registry, ToolError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(10);
/// The most matches that one lookup returns.
const MAX_MATCHES: usize = 50;

/// Adds `docs.lookup`, `docs.search` and `docs.sources`.
pub fn register(registry: &mut Registry, index: Arc<IndexHandle>) -> Result<(), ToolError> {
    registry.register(Lookup(index.clone()))?;
    registry.register(Search(index.clone()))?;
    registry.register(Sources(index))
}

struct Lookup(Arc<IndexHandle>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LookupIn {
    /// Exact name, such as `Action::author`, `hdk::prelude::create_entry` or `get_ledger`
    symbol: String,
    /// Only look in this source, such as `hdk` or `unyt-app`
    source: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct LookupOut {
    /// Every symbol with exactly this name.
    matches: Vec<SymbolOut>,
    /// How many there are in all. More than `matches` holds if the list was cut.
    total: usize,
}

#[derive(Serialize, JsonSchema)]
struct SymbolOut {
    path: String,
    kind: SymbolKind,
    source: String,
    /// Crate version, or full commit hash.
    version: String,
    module: String,
    file: String,
    line: u32,
    signature: String,
    doc: String,
    /// Condition that must hold for the symbol to exist, such as a crate feature.
    #[serde(skip_serializing_if = "Option::is_none")]
    cfg: Option<String>,
}

#[async_trait]
impl Operation for Lookup {
    type In = LookupIn;
    type Out = LookupOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "docs.lookup",
            "Look up a Holochain or Unyt symbol by exact name in the pinned sources. \
             Returns its signature, documentation, version and source line. A name that \
             the pinned version does not have is an error, with the replacement if known.",
            Effect::ReadLocal,
            TIMEOUT,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: LookupIn) -> Result<LookupOut, ToolError> {
        let index = self.0.get(&cx.profile)?;
        let found = index.lookup(&input.symbol, input.source.as_deref())?;
        let total = found.len();
        let matches = found
            .into_iter()
            .take(MAX_MATCHES)
            .map(|symbol| SymbolOut {
                path: symbol.path.clone(),
                kind: symbol.kind,
                version: index.version_of(&symbol.source),
                source: symbol.source.clone(),
                module: symbol.module.clone(),
                file: symbol.file.clone(),
                line: symbol.line,
                signature: symbol.signature.clone(),
                doc: symbol.doc.clone(),
                cfg: symbol.cfg.clone(),
            })
            .collect();
        Ok(LookupOut { matches, total })
    }
}

struct Search(Arc<IndexHandle>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SearchIn {
    /// Words to look for, such as `scoped capability grant`
    query: String,
    /// Most hits to return
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 50))]
    limit: usize,
}

fn default_limit() -> usize {
    10
}

#[async_trait]
impl Operation for Search {
    type In = SearchIn;
    type Out = SearchOutput;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "docs.search",
            "Search the pinned Holochain and Unyt documentation by words, including the \
             Smart Agreement rules. Hits are related entries, best first, and not confirmed \
             answers. Use docs.lookup to check an exact name.",
            Effect::ReadLocal,
            TIMEOUT,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: SearchIn) -> Result<SearchOutput, ToolError> {
        if !(1..=50).contains(&input.limit) {
            return Err(ToolError::invalid_input("`limit` must be from 1 to 50"));
        }
        self.0.get(&cx.profile)?.search(&input.query, input.limit)
    }
}

struct Sources(Arc<IndexHandle>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SourcesIn {}

#[derive(Serialize, JsonSchema)]
struct SourcesOut {
    sources: Vec<Source>,
}

#[async_trait]
impl Operation for Sources {
    type In = SourcesIn;
    type Out = SourcesOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "docs.sources",
            "List the exact crate versions and commits that the documentation index was \
             built from.",
            Effect::ReadLocal,
            TIMEOUT,
        );
        META
    }

    async fn run(&self, cx: &Ctx, _: SourcesIn) -> Result<SourcesOut, ToolError> {
        Ok(SourcesOut {
            sources: self.0.get(&cx.profile)?.sources.clone(),
        })
    }
}
