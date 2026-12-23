//! What is known about one agent's account, from a conductor or from a recording.

use crate::chain::{Chain, Unread};
use hctk_unyt_types::engine::entries::global::lanes::LaneDefinition;
use hctk_unyt_types::engine::entries::{GlobalDefinition, UnitDefinitionExt};
use hctk_unyt_types::engine::{LaneExt, Ledger, Transaction};
use holo_hash::AgentPubKeyB64;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

/// The layout of a recording. Format 2 adds the raw records of the chain. A file in
/// format 1 has none, so an audit of it cannot tell whether the history is whole.
pub(crate) const FORMAT: u32 = 2;
pub(crate) const FORMATS: std::ops::RangeInclusive<u32> = 1..=FORMAT;

/// One agent's account at one moment.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Book {
    pub format: u32,
    /// Only in an account that was made up for a test, and says so. A recording without
    /// this came from a conductor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthetic: Option<String>,
    pub agent: AgentPubKeyB64,
    pub ledger: Ledger,
    /// Newest first.
    pub history: Vec<Transaction>,
    /// Whether `history` reaches back to the start of the chain. [`Book::unread`] says
    /// whether it left anything out on the way.
    pub complete: bool,
    pub definitions: Arc<Definitions>,
    /// By transaction.
    pub states: BTreeMap<String, State>,
    /// The chain itself. Absent in format 1, and if no record of it could be found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain: Option<Chain>,
}

impl Book {
    /// Every record that belongs in the history and is not there.
    pub fn unread(&self) -> Vec<Unread> {
        let known: HashSet<_> = self.history.iter().map(|tx| &tx.id).collect();
        let chain = self.chain.as_ref();
        chain.map_or_else(Vec::new, |chain| chain.unread(|id| known.contains(id)))
    }

    /// Checks the parts of a file that check themselves.
    pub(crate) fn verify(&self) -> Result<(), String> {
        if !FORMATS.contains(&self.format) {
            return Err(format!(
                "format {} is not one that this version reads, which are {} to {}",
                self.format,
                FORMATS.start(),
                FORMATS.end()
            ));
        }
        match &self.chain {
            Some(_) if self.format < 2 => Err("format 1 has no raw records".to_owned()),
            Some(chain) => chain.verify(),
            None => Ok(()),
        }
    }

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
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definitions {
    pub units: Vec<UnitDefinitionExt>,
    pub lanes: Vec<LaneExt>,
    /// By hash: the ones that the transactions name, not the current one.
    pub global: BTreeMap<String, Arc<GlobalDefinition>>,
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
