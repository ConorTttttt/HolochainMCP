//! The records of an agent's own chain, as Holochain stores them.
//!
//! Unyt's `get_history` passes over any record that it cannot turn into a transaction, and
//! says nothing about it. The records here come from walking the chain itself, so the two
//! can be compared. Each record names the hash of the one before it, so a walk that
//! reaches the first record has missed none.

use base64::{engine::general_purpose::STANDARD, Engine};
use hctk_unyt_types::engine::entries::{
    Accept, Commitment, DeclaredEntryType, Proposal, Receipt, Reclaim, Reject,
};
use hctk_unyt_types::engine::{Ledger, LinkTypes, UnitMap, RAVE};
use hctk_unyt_types::{OpeningStateSummary, ParkedData, ParkedSpendData};
use holo_hash::{ActionHash, ActionHashB64, EntryHash};
use holochain_zome_types::prelude::{
    Action, ActionData, Entry, EntryType, EntryVisibility, ExternIO, LinkType, Record, RecordEntry,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What a record is, by what its author declared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordType {
    Proposal,
    Commitment,
    Accept,
    Receipt,
    Reject,
    Reclaim,
    Rave,
    Parked,
    ParkedSpend,
    /// What an account that moved from an earlier network starts from.
    OpeningStateSummary,
    ClosingStateSummary,
    /// The records that begin every chain.
    Genesis,
    /// Lets a key call functions, or keeps such a permission.
    Capability,
    /// A template, agreement, definition, table or document.
    Definition,
    /// Any link but a parked one: a notification, an index or a tag.
    Link,
    DeletedLink,
    Deletion,
    /// Opens or closes the chain itself.
    Migration,
    /// The record could not be fetched.
    Missing,
    /// A type that this version of the toolkit does not know.
    Unknown,
}

impl RecordType {
    /// Whether `get_history` should have returned it.
    pub fn is_transaction(self) -> bool {
        matches!(
            self,
            Self::Proposal
                | Self::Commitment
                | Self::Accept
                | Self::Receipt
                | Self::Reject
                | Self::Reclaim
                | Self::Rave
                | Self::Parked
                | Self::ParkedSpend
        )
    }

    pub fn of(action: &Action) -> Self {
        match &action.data {
            ActionData::Dna(_)
            | ActionData::AgentValidationPkg(_)
            | ActionData::InitZomesComplete(_) => Self::Genesis,
            ActionData::OpenChain(_) | ActionData::CloseChain(_) => Self::Migration,
            ActionData::Delete(_) => Self::Deletion,
            ActionData::DeleteLink(_) => Self::DeletedLink,
            ActionData::CreateLink(link) if link.zome_index.0 == 0 => link_type(link.link_type),
            ActionData::CreateLink(_) => Self::Unknown,
            ActionData::Create(_) | ActionData::Update(_) => entry_type(action),
        }
    }
}

fn link_type(declared: LinkType) -> RecordType {
    // The conductor numbers link types by their order in Unyt's own list.
    match LinkTypes::iter().nth(declared.0.into()) {
        Some(LinkTypes::ParkedData) => RecordType::Parked,
        Some(LinkTypes::ParkedSpendCredit | LinkTypes::ParkedSpendBalance) => {
            RecordType::ParkedSpend
        }
        Some(_) => RecordType::Link,
        None => RecordType::Unknown,
    }
}

/// How many entry types Unyt declares, the two for migration last.
const ENTRY_TYPES: u8 = OpeningStateSummary::ENTRY_DEF_INDEX.0 + 1;

fn entry_type(action: &Action) -> RecordType {
    let app = match action.entry_type() {
        Some(EntryType::AgentPubKey) => return RecordType::Genesis,
        Some(EntryType::CapGrant | EntryType::CapClaim) => return RecordType::Capability,
        Some(EntryType::App(app)) => app,
        None => return RecordType::Unknown,
    };
    let index = app.entry_index;
    let known: [(_, RecordType); 9] = [
        (Proposal::ENTRY_DEF_INDEX, RecordType::Proposal),
        (Commitment::ENTRY_DEF_INDEX, RecordType::Commitment),
        (Accept::ENTRY_DEF_INDEX, RecordType::Accept),
        (Receipt::ENTRY_DEF_INDEX, RecordType::Receipt),
        (Reject::ENTRY_DEF_INDEX, RecordType::Reject),
        (Reclaim::ENTRY_DEF_INDEX, RecordType::Reclaim),
        (RAVE::ENTRY_DEF_INDEX, RecordType::Rave),
        (CLOSING, RecordType::ClosingStateSummary),
        (
            OpeningStateSummary::ENTRY_DEF_INDEX,
            RecordType::OpeningStateSummary,
        ),
    ];
    if app.zome_index.0 != 0 || index.0 >= ENTRY_TYPES {
        return RecordType::Unknown;
    }
    let found = known.iter().find(|(declared, _)| *declared == index);
    found.map_or(RecordType::Definition, |(_, found)| *found)
}

const CLOSING: holochain_zome_types::prelude::EntryDefIndex =
    hctk_unyt_types::engine::entries::migration::close::ClosingStateSummary::ENTRY_DEF_INDEX;

/// One record of the chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChainRecord {
    pub id: ActionHashB64,
    /// Counted from the first record, which is 0.
    pub position: u32,
    pub r#type: RecordType,
    /// The record as Holochain encodes it, in base64. Absent in a checkpoint, for a
    /// record that was read in full, and always for one that could not be fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

/// What a record says, without asking the network for anything that it refers to.
#[derive(Clone, Debug)]
pub enum Content {
    /// It carries its author's ledger.
    Ledger {
        /// Absent if the record only refers to its amount.
        amount: Option<UnitMap>,
        fee: UnitMap,
        ledger: Box<Ledger>,
    },
    Opening(Box<OpeningStateSummary>),
    /// It carries no ledger.
    Other,
}

impl ChainRecord {
    /// Keeps a record that the chain holds at its `id`. The entry of a private record is
    /// left out: it can hold the secret of a capability.
    pub fn new(mut record: Record) -> Result<Self, String> {
        let action = record.action();
        let private = action
            .entry_type()
            .is_some_and(|kind| *kind.visibility() == EntryVisibility::Private);
        if private {
            record.entry = RecordEntry::Hidden;
        }
        let raw = ExternIO::encode(&record).map_err(|e| e.to_string())?;
        Ok(Self {
            id: record.action_address().clone().into(),
            position: record.action().action_seq(),
            r#type: RecordType::of(record.action()),
            raw: Some(STANDARD.encode(raw.0)),
        })
    }

    pub(crate) fn missing(id: ActionHash, position: u32) -> Self {
        Self {
            id: id.into(),
            position,
            r#type: RecordType::Missing,
            raw: None,
        }
    }

    pub fn record(&self) -> Result<Option<Record>, String> {
        let Some(raw) = &self.raw else {
            return Ok(None);
        };
        let bytes = STANDARD.decode(raw).map_err(|e| e.to_string())?;
        let record = ExternIO(bytes).decode().map_err(|e| e.to_string())?;
        Ok(Some(record))
    }

    /// Checks that the raw record has the hash, position and type written beside it.
    /// Returns the hash of the record before it.
    pub(crate) fn verify(&self) -> Result<Option<ActionHash>, String> {
        let Some(record) = self.record()? else {
            return Ok(None);
        };
        let action = record.action();
        if ActionHash::with_data_sync(action) != ActionHash::from(self.id.clone()) {
            return Err("its content does not have this hash".to_owned());
        }
        if let (RecordEntry::Present(entry), Some(hash)) = (record.entry(), action.entry_hash()) {
            if EntryHash::with_data_sync(entry) != *hash {
                return Err("its entry does not have the hash that the record names".to_owned());
            }
        }
        if action.action_seq() != self.position || RecordType::of(action) != self.r#type {
            return Err("its position or type is not the one written beside it".to_owned());
        }
        Ok(action.prev_action().cloned())
    }

    /// Reads the record as the type that its author declared. `None` if there is no raw
    /// record to read.
    pub fn content(&self) -> Result<Option<Content>, String> {
        let Some(record) = self.record()? else {
            return Ok(None);
        };
        content(self.r#type, &record).map(Some)
    }
}

fn content(kind: RecordType, record: &Record) -> Result<Content, String> {
    if let ActionData::CreateLink(link) = &record.action().data {
        let tag = || ExternIO(link.tag.0.clone());
        return match kind {
            RecordType::ParkedSpend => {
                let spend: ParkedSpendData = tag().decode().map_err(|e| e.to_string())?;
                Ok(Content::Ledger {
                    amount: Some(spend.amount),
                    fee: spend.fee,
                    ledger: Box::new(Ledger {
                        balance: spend.new_balance,
                        carry_forward_units: spend.carry_forward_units,
                        fees_owed: spend.fees_owed,
                        proposed_balance: spend.proposed_balance,
                    }),
                })
            }
            RecordType::Parked => {
                let _: (ParkedData, bool) = tag().decode().map_err(|e| e.to_string())?;
                Ok(Content::Other)
            }
            _ => Ok(Content::Other),
        };
    }
    let entry = match record.entry() {
        RecordEntry::Present(entry) => entry,
        _ if kind.is_transaction() || kind == RecordType::OpeningStateSummary => {
            return Err("its entry is missing".to_owned());
        }
        _ => return Ok(Content::Other),
    };
    let carried = |amount: Option<UnitMap>, fee: UnitMap, ledger: Ledger| Content::Ledger {
        amount,
        fee,
        ledger: Box::new(ledger),
    };
    Ok(match kind {
        RecordType::Proposal => {
            let read: Proposal = decode(entry)?;
            carried(Some(read.proposed_amount), read.fee, read.ledger)
        }
        RecordType::Commitment => {
            let read: Commitment = decode(entry)?;
            carried(Some(read.committed_amount), read.fee, read.ledger)
        }
        RecordType::Accept => {
            let read: Accept = decode(entry)?;
            carried(Some(read.accepted_amount), read.fee, read.ledger)
        }
        RecordType::Receipt => {
            let read: Receipt = decode(entry)?;
            carried(Some(read.receipt_amount), UnitMap::new(), read.ledger)
        }
        RecordType::Reject => {
            let read: Reject = decode(entry)?;
            carried(None, UnitMap::new(), read.ledger)
        }
        RecordType::Reclaim => {
            let read: Reclaim = decode(entry)?;
            carried(None, UnitMap::new(), read.ledger)
        }
        RecordType::Rave => {
            let _: RAVE = decode(entry)?;
            Content::Other
        }
        RecordType::OpeningStateSummary => Content::Opening(Box::new(decode(entry)?)),
        _ => Content::Other,
    })
}

fn decode<T>(entry: &Entry) -> Result<T, String>
where
    T: for<'a> TryFrom<&'a Entry>,
    for<'a> <T as TryFrom<&'a Entry>>::Error: std::fmt::Debug,
{
    T::try_from(entry).map_err(|e| {
        let text = format!("{e:?}");
        text.chars().take(200).collect()
    })
}

/// The chain of one account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chain {
    /// Newest first.
    pub records: Vec<ChainRecord>,
    /// Whether the walk reached the first record.
    pub from_start: bool,
    pub head: Head,
}

/// The newest record that the network knows of. It can be behind the agent's own
/// conductor, which is not an error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", tag = "status", deny_unknown_fields)]
pub enum Head {
    /// The network and the conductor agree on the chain as far as `position`.
    Seen { position: u32 },
    /// The network did not say. Newer records than those here would not be noticed.
    Absent,
    /// The network names a record that is not on this chain, or one that cannot be read.
    Elsewhere { position: u32 },
}

/// The decoder's own message can quote the record, so it is left out.
const UNDECODABLE: &str = "it cannot be decoded as the type that its author declared";

/// A record that the history leaves out, or that nothing could read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Unread {
    pub record: String,
    /// Counted from the first record of the chain, which is 0.
    pub position: u32,
    pub r#type: RecordType,
    /// Whether it is newer than the newest transaction in the history.
    pub newer_than_history: bool,
    pub reason: String,
}

impl Chain {
    /// Checks every raw record, and that each names the one before it.
    pub(crate) fn verify(&self) -> Result<(), String> {
        let mut expected: Option<(u32, ActionHash)> = None;
        for record in &self.records {
            let wrong = |problem: &str| Err(format!("record {}: {problem}", record.id));
            let id = ActionHash::from(record.id.clone());
            if let Some((position, hash)) = expected.take() {
                if record.position != position || id != hash {
                    return wrong("is not the one that the record after it names");
                }
            }
            let before = match record.verify() {
                Ok(before) => before,
                Err(problem) => return wrong(&problem),
            };
            expected = record.position.checked_sub(1).zip(before);
        }
        let starts = self.records.last().is_some_and(|first| first.position == 0);
        if self.from_start != starts {
            return Err("the chain does not say truly whether it reaches the start".to_owned());
        }
        Ok(())
    }

    /// What the account opened with, if it moved from an earlier network.
    pub fn opening(&self) -> Option<(&ChainRecord, OpeningStateSummary)> {
        let found = self
            .records
            .iter()
            .find(|record| record.r#type == RecordType::OpeningStateSummary)?;
        match found.content() {
            Ok(Some(Content::Opening(summary))) => Some((found, *summary)),
            _ => None,
        }
    }

    /// Everything that an audit of `history` would miss. `known` says whether the history
    /// holds a transaction.
    pub(crate) fn unread(&self, known: impl Fn(&ActionHashB64) -> bool) -> Vec<Unread> {
        let newest = self.records.iter().find(|record| known(&record.id));
        let newest = newest.map(|record| record.position);
        let mut unread = Vec::new();
        for record in &self.records {
            let reason = match record.r#type {
                RecordType::Missing => "the conductor could not find it".to_owned(),
                RecordType::Unknown => {
                    "this version of the toolkit does not know its type".to_owned()
                }
                kind if kind.is_transaction() && !known(&record.id) => match record.content() {
                    Err(_) => UNDECODABLE.to_owned(),
                    Ok(_) => "Unyt's history leaves it out, though it can be decoded: something \
                              that it refers to may not have arrived"
                        .to_owned(),
                },
                RecordType::OpeningStateSummary => match record.content() {
                    Err(_) => UNDECODABLE.to_owned(),
                    Ok(_) => continue,
                },
                _ => continue,
            };
            unread.push(Unread {
                record: record.id.to_string(),
                position: record.position,
                r#type: record.r#type,
                newer_than_history: newest.is_none_or(|newest| record.position > newest),
                reason,
            });
        }
        unread
    }
}
