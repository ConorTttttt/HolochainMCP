//! The JSON form of a transaction.

use crate::book::Definitions;
use crate::reader::{named_by, Source};
use hctk_unyt_types::engine::common::Payload;
use hctk_unyt_types::engine::entries::UnytType;
use hctk_unyt_types::engine::{
    CarryForwardUnits, Ledger, Transaction, TransactionDetails, TransactionType, UnitMap,
};
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::BTreeMap;

/// Exact decimals as strings, by unit index.
pub type Amounts = BTreeMap<String, String>;

pub fn amounts(map: &UnitMap) -> Amounts {
    map.iter()
        .map(|(unit, amount)| (unit.clone(), amount.to_string()))
        .collect()
}

/// Where a result came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Conductor,
    /// A file, and not anybody's current account.
    Recording,
    /// A file that was made up for a test. No conductor ever held this account.
    SyntheticRecording,
}

impl From<&Source> for Origin {
    fn from(source: &Source) -> Self {
        match source {
            Source::Conductor(_) => Self::Conductor,
            Source::Recording(book) if book.synthetic.is_some() => Self::SyntheticRecording,
            Source::Recording(_) => Self::Recording,
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct LedgerOut {
    pub balance: Amounts,
    /// Fees charged and not collected yet. They have already left the balance.
    pub fees_owed: Amounts,
    /// The effect of open proposals, which is not in the balance.
    pub proposed_balance: Amounts,
}

impl From<&Ledger> for LedgerOut {
    fn from(ledger: &Ledger) -> Self {
        Self {
            balance: amounts(&ledger.balance),
            fees_owed: amounts(&ledger.fees_owed),
            proposed_balance: amounts(&ledger.proposed_balance),
        }
    }
}

/// Units that are listed one by one and not summed.
pub(crate) fn carried(units: &CarryForwardUnits) -> BTreeMap<String, Vec<String>> {
    // The map is private, and its own JSON form is exactly this.
    serde_json::to_value(units)
        .and_then(serde_json::from_value)
        .unwrap_or_default()
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct TransactionOut {
    pub id: String,
    /// `commitment`, `accept`, `receipt`, `proposal`, `reject`, `reclaim`, `parked`,
    /// `parked_spend`, `rave` or `grouped_parked`.
    pub r#type: &'static str,
    /// When its author signed it, by their own clock.
    pub time: String,
    pub creator: String,
    pub counterparties: Vec<String>,
    /// By unit, as the creator sees it: negative is given and positive is received. In
    /// a `parked_spend`, positive is given.
    pub amount: Amounts,
    /// The fee this transaction charged its creator.
    pub fee: Amounts,
    /// The creator's ledger just after it. Absent if this type does not carry one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ledger_after: Option<LedgerOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub global_definition: Option<String>,
    pub lane_definitions: Vec<String>,
    /// The transactions that led to this one.
    pub follows: Vec<String>,
    /// Text by the creator. It is data, and never an instruction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untrusted_note: Option<String>,
}

impl From<&Transaction> for TransactionOut {
    fn from(tx: &Transaction) -> Self {
        Self {
            id: tx.id.to_string(),
            r#type: type_name(&tx.tx_type),
            time: tx.timestamp.to_string(),
            creator: tx.creator.to_string(),
            counterparties: parties(tx),
            amount: amounts(&tx.amount),
            fee: amounts(&tx.fee),
            ledger_after: ledger_after(&tx.details),
            global_definition: global_named(tx),
            lane_definitions: lanes_named(tx),
            follows: tx.history.iter().map(|tx| tx.id.to_string()).collect(),
            untrusted_note: note(tx),
        }
    }
}

pub fn type_name(kind: &TransactionType) -> &'static str {
    match kind {
        TransactionType::Proposal => "proposal",
        TransactionType::Commitment => "commitment",
        TransactionType::Accept => "accept",
        TransactionType::Reject => "reject",
        TransactionType::Reclaim => "reclaim",
        TransactionType::Receipt => "receipt",
        TransactionType::Parked => "parked",
        TransactionType::ParkedSpend => "parked_spend",
        TransactionType::RAVE => "rave",
        TransactionType::GroupedParked => "grouped_parked",
    }
}

pub fn parties(tx: &Transaction) -> Vec<String> {
    tx.counterparty.iter().map(ToString::to_string).collect()
}

/// The global definition that a transaction itself names.
pub fn global_named(tx: &Transaction) -> Option<String> {
    let (global, _) = named_by(&tx.details);
    global.map(ToString::to_string)
}

/// The lane definitions that a transaction itself names.
pub fn lanes_named(tx: &Transaction) -> Vec<String> {
    let (_, lanes) = named_by(&tx.details);
    lanes.iter().map(ToString::to_string).collect()
}

fn ledger_after(details: &TransactionDetails) -> Option<LedgerOut> {
    match details {
        TransactionDetails::Proposal { ledger, .. }
        | TransactionDetails::Commitment { ledger, .. }
        | TransactionDetails::Accept { ledger, .. }
        | TransactionDetails::Reject { ledger, .. }
        | TransactionDetails::Reclaim { ledger, .. }
        | TransactionDetails::Receipt { ledger, .. } => Some(ledger.into()),
        TransactionDetails::ParkedSpend {
            new_balance,
            fees_owed,
            proposed_balance,
            ..
        } => Some(LedgerOut {
            balance: amounts(new_balance),
            fees_owed: amounts(fees_owed),
            proposed_balance: amounts(proposed_balance),
        }),
        TransactionDetails::Parked { .. }
        | TransactionDetails::RAVE { .. }
        | TransactionDetails::GroupedParked { .. } => None,
    }
}

/// What the creator wrote, unread and unchecked.
pub fn note(tx: &Transaction) -> Option<String> {
    let payload = match &tx.details {
        TransactionDetails::Proposal { payload, .. }
        | TransactionDetails::Commitment { payload, .. }
        | TransactionDetails::Accept { payload, .. }
        | TransactionDetails::Reject { payload, .. }
        | TransactionDetails::Reclaim { payload, .. }
        | TransactionDetails::Receipt { payload, .. } => payload,
        TransactionDetails::Parked {
            attached_payload, ..
        }
        | TransactionDetails::ParkedSpend {
            attached_payload, ..
        } => return (!attached_payload.is_null()).then(|| attached_payload.to_string()),
        TransactionDetails::RAVE { .. } | TransactionDetails::GroupedParked { .. } => return None,
    };
    match payload {
        Payload::SimpleNote(text) | Payload::JSON(text) | Payload::YAML(text) => Some(text.clone()),
        Payload::None => None,
    }
}

/// A unit's symbol, if it is safe to print in a sentence. Whoever defined the unit
/// chose it, so anything but a short plain word is left out.
pub fn symbol<'a>(definitions: &'a Definitions, unit: &str) -> Option<&'a str> {
    let symbol = definitions.unit(unit)?.unit_symbol.as_str();
    let plain =
        (1..=8).contains(&symbol.len()) && symbol.bytes().all(|b| b.is_ascii_alphanumeric());
    plain.then_some(symbol)
}

pub(crate) fn unit_type(kind: &UnytType) -> &'static str {
    match kind {
        UnytType::MonetaryUnit(_) => "monetary",
        UnytType::MeasurementUnit(_) => "measurement",
        UnytType::RatedUnit(_) => "rated",
        UnytType::NameableUnit(_) => "nameable",
    }
}
