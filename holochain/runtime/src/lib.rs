//! Tool 2: read-only inspection of one app in a running conductor.
//!
//! Every operation uses a [`Session`], which holds a scoped key and an app token and
//! has no way to reach the admin interface. The conductor decides what the key may
//! call. The app token alone opens more than that, so this crate must only ever make
//! the requests that [`hctk_conductor_client::AppClient`] offers.

mod app;
mod call;
mod network;

use async_trait::async_trait;
use hctk_conductor_client::Session;
use hctk_ops::{Ctx, Effect, OpMeta, Operation, Registry, ToolError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// For a whole operation, which may have to connect first.
const OPERATION: Duration = Duration::from_secs(45);

/// Adds `runtime.access`, `runtime.app`, `runtime.call`, `runtime.network` and
/// `runtime.peers`.
pub fn register(registry: &mut Registry, session: Arc<Session>) -> Result<(), ToolError> {
    registry.register(Access(session.clone()))?;
    registry.register(app::App(session.clone()))?;
    registry.register(call::Call(session.clone()))?;
    registry.register(network::Network(session.clone()))?;
    registry.register(network::Peers(session))
}

/// For operations that take no input.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Nothing {}

struct Access(Arc<Session>);

#[derive(Serialize, JsonSchema)]
struct AccessOut {
    app_id: String,
    app_port: u16,
    /// The DNA of the one cell that `runtime.call` calls.
    dna_hash: String,
    /// The agent whose cell it is.
    agent: String,
    /// The functions that the key was granted, by zome. The conductor refuses others.
    functions: BTreeMap<String, Vec<String>>,
}

#[async_trait]
impl Operation for Access {
    type In = Nothing;
    type Out = AccessOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "runtime.access",
            "Show which app and cell this profile's credentials are for, and which zome \
             functions they can call. Reads the credentials file only, so it works while the \
             conductor is down.",
            Effect::ReadLocal,
            Duration::from_secs(10),
        );
        META
    }

    async fn run(&self, cx: &Ctx, _: Nothing) -> Result<AccessOut, ToolError> {
        let credentials = self.0.credentials(cx)?;
        let cell = credentials.cell_id();
        Ok(AccessOut {
            app_id: credentials.app_id().to_owned(),
            app_port: credentials.app_port(),
            dna_hash: cell.dna_hash().to_string(),
            agent: cell.agent_pubkey().to_string(),
            functions: credentials.functions().clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_operation_reads_and_is_allowed_over_mcp() {
        let mut registry = Registry::new();
        register(&mut registry, Arc::new(Session::new(None))).unwrap();
        let effects: Vec<(String, Effect)> = registry
            .iter()
            .map(|op| (op.meta().name.to_string(), op.meta().effect))
            .collect();
        let expected = [
            ("runtime.access", Effect::ReadLocal),
            ("runtime.app", Effect::ReadNetwork),
            ("runtime.call", Effect::ReadNetwork),
            ("runtime.network", Effect::ReadNetwork),
            ("runtime.peers", Effect::ReadNetwork),
        ]
        .map(|(name, effect)| (name.to_owned(), effect));
        assert_eq!(effects, expected);
        assert!(registry.for_mcp().is_ok());
    }
}
