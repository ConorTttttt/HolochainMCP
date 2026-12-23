//! Reads a whole account: the ledger, every transaction, and the chain that holds them.

use crate::book::{Book, Definitions, FORMAT};
use crate::chain::{Chain, ChainRecord, Head};
use async_trait::async_trait;
use hctk_ops::{Ctx, ErrorCode, ToolError};
use hctk_unyt_types::engine::{History, Ledger, Transaction};
use holo_hash::{ActionHash, AgentPubKeyB64};
use holochain_zome_types::prelude::Record;
use schemars::JsonSchema;
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// How often to start again when the account changes while it is being read.
const ATTEMPTS: usize = 3;
/// How many transactions to ask for at once.
const PAGE: u32 = 50;

/// The reads that an account is put together from. A conductor answers them, and so does
/// a made-up account in a test.
#[async_trait]
pub trait Account: Send + Sync {
    fn agent(&self, cx: &Ctx) -> Result<AgentPubKeyB64, ToolError>;
    async fn ledger(&self, cx: &Ctx) -> Result<Ledger, ToolError>;
    /// One page of history. `before` is a position on the chain.
    async fn page(&self, cx: &Ctx, before: Option<u32>, limit: u32) -> Result<History, ToolError>;
    /// The newest record that the network knows of. `None` if it does not say.
    async fn head(&self, cx: &Ctx) -> Result<Option<(u32, ActionHash)>, ToolError>;
    /// `None` if the conductor cannot find it.
    async fn record(&self, cx: &Ctx, id: &ActionHash) -> Result<Option<Record>, ToolError>;
    /// Adds to `known` what these transactions refer to.
    async fn definitions(
        &self,
        cx: &Ctx,
        transactions: &[&Transaction],
        known: Definitions,
    ) -> Result<Definitions, ToolError>;
}

/// How an account was read. It is about this one reading, and not about the account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Reading {
    pub checkpoint: Checkpoint,
    /// Records fetched from the conductor just now.
    pub records_read: usize,
    /// Records taken from the checkpoint and not fetched again.
    pub records_from_checkpoint: usize,
}

/// Whether a checkpoint was used. It is a cache of what an earlier audit read, and not
/// evidence: `full` reads everything again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Checkpoint {
    /// Older records came from the checkpoint, and only newer ones were read.
    Used,
    /// There is none for this account.
    None,
    /// `full` was given.
    Ignored,
    /// There is one, and it is not a part of the chain as it is now.
    DoesNotFit,
    /// A recording is one file, and is always read whole.
    NotApplicable,
}

/// Reads the account from its newest record back to its first, or back to the newest
/// record of `earlier`, which must be an account that [`resting`] made.
pub async fn read(
    account: &dyn Account,
    cx: &Ctx,
    earlier: Option<Book>,
) -> Result<(Book, Reading), ToolError> {
    for _ in 0..ATTEMPTS {
        let ledger = account.ledger(cx).await?;
        let newest = account.page(cx, None, 1).await?;
        let read = once(account, cx, &ledger, newest, earlier.as_ref()).await?;
        // Otherwise a payment made meanwhile would look like a broken ledger.
        let same = account.ledger(cx).await? == ledger
            && account.page(cx, None, 1).await?.items.iter().all(|tx| {
                let mut history = read.0.history.iter();
                history.any(|known| known.id == tx.id)
            });
        if same {
            return Ok(read);
        }
    }
    Err(ToolError::new(
        ErrorCode::ConductorUnavailable,
        "the account kept changing while it was being read",
    ))
}

async fn once(
    account: &dyn Account,
    cx: &Ctx,
    ledger: &Ledger,
    newest: History,
    earlier: Option<&Book>,
) -> Result<(Book, Reading), ToolError> {
    let head = account.head(cx).await?;
    let mut walk = Walk::from_newest(account, cx, &newest, head.as_ref(), earlier).await?;
    let mut checkpoint = Checkpoint::None;
    let mut wasted = 0;
    let mut earlier = earlier;
    if earlier.is_some() {
        checkpoint = Checkpoint::Used;
        if !walk.fits {
            wasted = walk.fetched;
            (checkpoint, earlier) = (Checkpoint::DoesNotFit, None);
            walk = Walk::from_newest(account, cx, &newest, head.as_ref(), None).await?;
        }
    }
    let reading = Reading {
        checkpoint,
        records_read: walk.fetched + wasted,
        records_from_checkpoint: earlier.map_or(0, |book| records(book).len()),
    };
    let chain = walk.chain(head, earlier);

    // Read back as far as the checkpoint, or to the start.
    let known_to = earlier.and_then(|book| records(book).first().map(|top| top.position));
    let mut history = newest.items;
    let mut before = (!newest.end_of_chain).then_some(newest.low_boundary);
    let mut reached_start = newest.end_of_chain;
    while let Some(boundary) = before.filter(|low| known_to.is_none_or(|known| *low > known)) {
        let page = account.page(cx, Some(boundary), PAGE).await?;
        history.extend(page.items);
        reached_start = page.end_of_chain;
        // A boundary that does not move would loop for ever.
        before = (!page.end_of_chain && page.low_boundary < boundary).then_some(page.low_boundary);
    }
    let mut definitions = Definitions::default();
    if let Some(earlier) = earlier {
        history.extend(earlier.history.iter().cloned());
        definitions = Definitions::clone(&earlier.definitions);
        reached_start = earlier.complete;
    }
    let mut seen = HashSet::new();
    history.retain(|tx| seen.insert(tx.id.clone()));
    if let Some(chain) = &chain {
        in_chain_order(&mut history, chain);
    } else {
        history.sort_by_key(|tx| Reverse(tx.timestamp));
    }
    let new: Vec<&Transaction> = history.iter().collect();
    let definitions = account.definitions(cx, &new, definitions).await?;
    let book = Book {
        format: FORMAT,
        synthetic: None,
        agent: account.agent(cx)?,
        ledger: ledger.clone(),
        complete: reached_start && chain.as_ref().is_some_and(|chain| chain.from_start),
        definitions: Arc::new(definitions),
        history,
        states: BTreeMap::new(),
        chain,
    };
    Ok((book, reading))
}

/// Newest first, by place on the chain. The times in transactions are their authors' own,
/// and two can be the same.
fn in_chain_order(history: &mut [Transaction], chain: &Chain) {
    let places: HashMap<_, _> = chain.records.iter().map(|r| (&r.id, r.position)).collect();
    // One that is not on the chain that was read is older than the walk could reach.
    history.sort_by_key(|tx| Reverse((places.get(&tx.id).copied(), tx.timestamp)));
}

fn records(book: &Book) -> &[ChainRecord] {
    book.chain.as_ref().map_or(&[], |chain| &chain.records)
}

struct Walk<'a> {
    account: &'a dyn Account,
    /// The records of the checkpoint, and the newest of them.
    earlier: HashSet<ActionHash>,
    top: Option<ActionHash>,
    /// By position. A second record at one position is a fork, and is not kept.
    found: BTreeMap<u32, ChainRecord>,
    ids: HashSet<ActionHash>,
    /// Whether what was found, if anything, leads back to the top of the checkpoint.
    fits: bool,
    fetched: usize,
}

impl<'a> Walk<'a> {
    async fn from_newest(
        account: &'a dyn Account,
        cx: &Ctx,
        newest: &History,
        head: Option<&(u32, ActionHash)>,
        earlier: Option<&Book>,
    ) -> Result<Walk<'a>, ToolError> {
        let earlier: Vec<ActionHash> = earlier.map_or_else(Vec::new, |book| {
            let ids = records(book).iter().map(|record| record.id.clone());
            ids.map(Into::into).collect()
        });
        let mut walk = Self {
            account,
            top: earlier.first().cloned(),
            earlier: earlier.into_iter().collect(),
            found: BTreeMap::new(),
            ids: HashSet::new(),
            fits: false,
            fetched: 0,
        };
        // The conductor's own newest transactions first: the network can be behind.
        for tx in &newest.items {
            walk.back_from(cx, tx.id.clone().into()).await?;
        }
        if let Some((_, hash)) = head {
            walk.back_from(cx, hash.clone()).await?;
        }
        // Nothing is newer than the checkpoint.
        let known = |tx: &Transaction| walk.earlier.contains(&tx.id.clone().into());
        // The newest page can be without a transaction. Then only the network names a record.
        let head_known = head.is_some_and(|(_, hash)| walk.earlier.contains(hash));
        walk.fits |= walk.found.is_empty() && (head_known || newest.items.iter().any(known));
        Ok(walk)
    }

    /// Follows the hashes back from `from` until a record that is already here.
    async fn back_from(&mut self, cx: &Ctx, from: ActionHash) -> Result<(), ToolError> {
        if self.ids.contains(&from) || self.earlier.contains(&from) {
            return Ok(());
        }
        let lowest = self.found.keys().next().copied();
        let mut segment = Vec::new();
        let mut joined = false;
        // The position is not known until the first record says it.
        let mut next = Some((from, None));
        while let Some((id, position)) = next.take() {
            if self.top.as_ref() == Some(&id) {
                (self.fits, joined) = (true, true);
                break;
            }
            if self.ids.contains(&id) {
                joined = true;
                break;
            }
            let Some(record) = self.account.record(cx, &id).await? else {
                if let Some(position) = position {
                    segment.push(ChainRecord::missing(id, position));
                }
                break;
            };
            self.fetched += 1;
            if *record.action_address() != id {
                return Err(ToolError::new(
                    ErrorCode::DecodeError,
                    "the conductor returned another record than the one asked for",
                ));
            }
            let position = record.action().action_seq();
            // Below everything here, and never met: another branch of the chain.
            if lowest.is_some_and(|lowest| position < lowest) {
                break;
            }
            let before = record.action().prev_action().cloned();
            next = before.map(|before| (before, position.checked_sub(1)));
            let kept = ChainRecord::new(record).and_then(|record| {
                record.verify()?;
                Ok(record)
            });
            segment.push(kept.map_err(|problem| {
                ToolError::new(
                    ErrorCode::DecodeError,
                    format!("cannot use record {id} of the chain: {problem}"),
                )
            })?);
        }
        if joined || lowest.is_none() {
            for record in segment {
                self.ids.insert(record.id.clone().into());
                self.found.entry(record.position).or_insert(record);
            }
        }
        Ok(())
    }

    fn chain(self, head: Option<(u32, ActionHash)>, earlier: Option<&Book>) -> Option<Chain> {
        let mut chain: Vec<ChainRecord> = self.found.into_values().rev().collect();
        chain.extend(earlier.map_or(&[][..], records).iter().cloned());
        let last = chain.last()?;
        let from_start = last.position == 0;
        let head = match head {
            None => Head::Absent,
            Some((position, hash)) => {
                let here = chain
                    .iter()
                    .any(|r| r.position == position && ActionHash::from(r.id.clone()) == hash);
                if here {
                    Head::Seen { position }
                } else {
                    Head::Elsewhere { position }
                }
            }
        };
        Some(Chain {
            records: chain,
            from_start,
            head,
        })
    }
}

/// What to keep for the next reading, or `None` if this one should not be built on: a
/// record that is missing now can arrive later. Raw records that were read in full are
/// left out, except for what the account opened with.
pub fn resting(book: &Book) -> Option<Book> {
    let chain = book.chain.as_ref()?;
    if !book.complete || !book.unread().is_empty() {
        return None;
    }
    let mut kept = book.clone();
    let mut chain = chain.clone();
    for record in &mut chain.records {
        if record.r#type != crate::chain::RecordType::OpeningStateSummary {
            record.raw = None;
        }
    }
    kept.chain = Some(chain);
    Some(kept)
}
