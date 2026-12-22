//! What is known about one agent's account, from a conductor or from a recording.

use hctk_unyt_types::engine::entries::global::lanes::LaneDefinition;
use hctk_unyt_types::engine::entries::{GlobalDefinition, UnitDefinitionExt};
use hctk_unyt_types::engine::{LaneExt, Ledger, Transaction};
use holo_hash::AgentPubKeyB64;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

/// The layout of a recording. Raise it when an older file can no longer be read.
pub(crate) const FORMAT: u32 = 1;

/// One agent's account at one moment.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Book {
    pub format: u32,
    pub agent: AgentPubKeyB64,
    pub ledger: Ledger,
    /// Newest first.
    pub history: Vec<Transaction>,
    /// Whether `history` reaches back to the start of the chain.
    pub complete: bool,
    pub definitions: Arc<Definitions>,
    /// By transaction.
    pub states: BTreeMap<String, State>,
}

impl Book {
    /// A transaction in the history, or one that led to it.
    pub fn transaction(&self, id: &str) -> Option<&Transaction> {
        find(&self.history, id)
    }
}

fn find<'a>(transactions: &'a [Transaction], id: &str) -> Option<&'a Transaction> {
    let here = transactions.iter().find(|tx| tx.id.to_string() == id);
    here.or_else(|| transactions.iter().find_map(|tx| find(&tx.history, id)))
}

/// What the transactions refer to. One that could not be read is absent.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definitions {
    pub units: Vec<UnitDefinitionExt>,
    pub lanes: Vec<LaneExt>,
    /// By hash: the ones that the transactions name, not the current one.
    pub global: BTreeMap<String, GlobalDefinition>,
    /// By hash, as above.
    pub lane: BTreeMap<String, LaneDefinition>,
    /// The lane that each of those definitions belongs to.
    pub lane_of: BTreeMap<String, String>,
    /// Who collects the fees, by agreement. `None` means that anyone may.
    pub collectors: BTreeMap<String, Option<AgentPubKeyB64>>,
}

impl Definitions {
    pub fn unit(&self, index: &str) -> Option<&UnitDefinitionExt> {
        self.units
            .iter()
            .find(|unit| unit.index.to_string() == index)
    }

    /// The lane that a definition belongs to, if it is known.
    pub fn lane_with(&self, definition: &str) -> Option<&LaneExt> {
        let id = self.lane_of.get(definition)?;
        self.lanes
            .iter()
            .find(|lane| lane.basic_properties.id.to_string() == *id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Progress {
    Completed,
    /// Somebody has to act; see `waiting_for`.
    Waiting,
    /// The agreement can still be executed.
    AgreementActive,
    AgreementExecuted,
    TransferringOut,
    AwaitingCoupon,
    /// The network has proof that the other agent broke the rules.
    CounterpartyWarranted,
    /// Unyt could not tell.
    Unknown,
}

/// How far a transaction has got.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub progress: Progress,
    /// The agents who have to act next.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_for: Vec<String>,
}
