//! Reads an account from a conductor or from a recording.

use crate::account::{self, Account, Checkpoint, Reading};
use crate::agreement::Agreement;
use crate::book::{Book, Definitions, Progress, State};
use crate::checkpoint;
use async_trait::async_trait;
use hctk_conductor_client::Session;
use hctk_ops::{Ctx, Effect, ErrorCode, ToolError};
use hctk_profile::Environment;
use hctk_unyt_types::engine::entries::global::lanes::LaneDefinition;
use hctk_unyt_types::engine::entries::{
    ExecutorRules, GlobalDefinition, SmartAgreementExt, UnitDefinitionExt,
};
use hctk_unyt_types::engine::{
    self, ChainStanding, FolderType, History, LaneExt, Ledger, Pagination, Transaction,
    TransactionDetails, WatchStatus,
};
use holo_hash::{ActionHash, ActionHashB64, AgentPubKey, AgentPubKeyB64, AnyDhtHash, DnaHashB64};
use holochain_zome_types::prelude::{ActionData, ChainStatus, GetOptions, Record};
use serde::{de::DeserializeOwned, Serialize};
use std::collections::btree_map::Entry;
use std::fmt::Debug;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const ZOME: &str = "transactor";
const CALL: Duration = Duration::from_secs(20);
/// How many earlier versions of a lane definition to look through.
const VERSIONS: usize = 64;
const RECORDING_LIMIT: u64 = 128 * 1024 * 1024;

/// Where the account comes from. Chosen when a program starts, and never by a caller.
#[derive(Clone)]
pub enum Source {
    Conductor(Arc<Session>),
    Recording(Arc<Book>),
}

/// The input of the zome's own `hdk_get`.
#[derive(Debug, Serialize)]
struct GetInput {
    hash: AnyDhtHash,
    option: GetOptions,
}

impl Source {
    /// Loads a recorded account. Only sandbox profiles may use one, so that it is
    /// never mistaken for a live balance; see [`Source::check`].
    pub fn recording(path: &Path) -> Result<Self, ToolError> {
        let refuse = |problem: String| {
            ToolError::invalid_input(format!("recording {}: {problem}", path.display()))
        };
        let size = std::fs::metadata(path).map_err(|e| refuse(e.to_string()))?;
        if size.len() > RECORDING_LIMIT {
            return Err(refuse(format!("larger than {RECORDING_LIMIT} bytes")));
        }
        let text = std::fs::read_to_string(path).map_err(|e| refuse(e.to_string()))?;
        // By way of a `Value`: a hash read straight from JSON text takes the text itself
        // for its 39 bytes, and fails.
        let book: Book = serde_json::from_str::<serde_json::Value>(&text)
            .and_then(serde_json::from_value)
            .map_err(|e| refuse(e.to_string()))?;
        book.verify().map_err(refuse)?;
        Ok(Self::Recording(Arc::new(book)))
    }

    /// Checks that this profile may use the source, without connecting.
    pub fn check(&self, cx: &Ctx) -> Result<(), ToolError> {
        match self {
            Self::Conductor(session) => session.credentials(cx).map(drop),
            Self::Recording(_) if cx.profile.environment() == Environment::Sandbox => Ok(()),
            Self::Recording(_) => Err(ToolError::new(
                ErrorCode::PolicyDenied,
                "only a sandbox profile may read a recording",
            )),
        }
    }

    pub fn agent(&self, cx: &Ctx) -> Result<AgentPubKeyB64, ToolError> {
        self.check(cx)?;
        Ok(match self {
            Self::Conductor(session) => {
                let credentials = session.credentials(cx)?;
                credentials.cell_id().agent_pubkey().clone().into()
            }
            Self::Recording(book) => book.agent.clone(),
        })
    }

    /// The network of the agent's cell. A recording does not say.
    pub fn network(&self, cx: &Ctx) -> Result<Option<DnaHashB64>, ToolError> {
        self.check(cx)?;
        match self {
            Self::Conductor(session) => {
                let credentials = session.credentials(cx)?;
                Ok(Some(credentials.cell_id().dna_hash().clone().into()))
            }
            Self::Recording(_) => Ok(None),
        }
    }

    pub async fn ledger(&self, cx: &Ctx) -> Result<Ledger, ToolError> {
        self.check(cx)?;
        match self {
            Self::Conductor(session) => Live(session).ledger(cx).await,
            Self::Recording(book) => Ok(book.ledger.clone()),
        }
    }

    pub async fn units(&self, cx: &Ctx) -> Result<Vec<UnitDefinitionExt>, ToolError> {
        self.check(cx)?;
        match self {
            Self::Conductor(session) => call(session, cx, "get_global_units_details", ()).await,
            Self::Recording(book) => Ok(book.definitions.units.clone()),
        }
    }

    pub async fn lanes(&self, cx: &Ctx) -> Result<Vec<LaneExt>, ToolError> {
        self.check(cx)?;
        match self {
            Self::Conductor(session) => call(session, cx, "get_all_lane", ()).await,
            Self::Recording(book) => Ok(book.definitions.lanes.clone()),
        }
    }

    /// One page of history, newest first. Unyt reads the chain in blocks, so a page
    /// can hold more than `limit`.
    pub async fn history(
        &self,
        cx: &Ctx,
        before: Option<u32>,
        limit: u32,
    ) -> Result<History, ToolError> {
        self.check(cx)?;
        let mut page: History = match self {
            Self::Conductor(session) => Live(session).page(cx, before, limit).await?,
            Self::Recording(book) => recorded_page(book, before, limit),
        };
        // Unyt appends parked spends after the entries of the same block.
        page.items.sort_by_key(|tx| std::cmp::Reverse(tx.timestamp));
        Ok(page)
    }

    pub async fn transaction(&self, cx: &Ctx, id: &ActionHash) -> Result<Transaction, ToolError> {
        self.check(cx)?;
        match self {
            Self::Conductor(session) => call(session, cx, "get_transaction", id.clone()).await,
            Self::Recording(book) => {
                let found = book.transaction(&id.to_string()).cloned();
                found.ok_or_else(|| {
                    ToolError::invalid_input(format!("the recording has no transaction {id}"))
                })
            }
        }
    }

    /// How far a transaction has got. The other agent's part of the answer comes from
    /// the network, so it can be a little behind.
    pub async fn state(&self, cx: &Ctx, id: &ActionHash) -> Result<State, ToolError> {
        self.check(cx)?;
        let unknown = State {
            progress: Progress::Unknown,
            waiting_for: Vec::new(),
        };
        match self {
            Self::Conductor(session) => {
                let state: engine::State = match call(session, cx, "get_status", id.clone()).await {
                    Ok(state) => state,
                    Err(e) if e.code == ErrorCode::ZomeError => return Ok(unknown),
                    Err(e) => return Err(e),
                };
                Ok(progress(state.status))
            }
            Self::Recording(book) => {
                Ok(book.states.get(&id.to_string()).cloned().unwrap_or(unknown))
            }
        }
    }

    /// Everything that these transactions refer to, as they named it.
    pub async fn definitions(
        &self,
        cx: &Ctx,
        transactions: &[Transaction],
    ) -> Result<Arc<Definitions>, ToolError> {
        self.check(cx)?;
        let session = match self {
            Self::Conductor(session) => session,
            Self::Recording(book) => return Ok(book.definitions.clone()),
        };
        let transactions: Vec<&Transaction> = transactions.iter().collect();
        let live = Live(session);
        let found = live.definitions(cx, &transactions, Definitions::default());
        Ok(Arc::new(found.await?))
    }

    /// The whole account, and how it was read. `full` ignores the checkpoint.
    pub async fn book(&self, cx: &Ctx, full: bool) -> Result<(Arc<Book>, Reading), ToolError> {
        self.check(cx)?;
        let session = match self {
            Self::Conductor(session) => session,
            Self::Recording(book) => {
                let reading = Reading {
                    checkpoint: Checkpoint::NotApplicable,
                    records_read: 0,
                    records_from_checkpoint: 0,
                };
                return Ok((book.clone(), reading));
            }
        };
        let network = session.credentials(cx)?.cell_id().dna_hash().clone().into();
        let agent = self.agent(cx)?;
        let earlier = if full {
            None
        } else {
            checkpoint::load(cx, &network, &agent)
        };
        let (book, mut reading) = account::read(&Live(session), cx, earlier).await?;
        if full {
            reading.checkpoint = Checkpoint::Ignored;
        }
        Ok((Arc::new(book), reading))
    }

    /// Saves a checkpoint of an account in which an audit found nothing wrong. The raw
    /// records are not kept, so a fault in one of them could not be found again.
    pub fn keep(&self, cx: &Ctx, book: &Book) -> Result<(), ToolError> {
        let Self::Conductor(session) = self else {
            return Ok(());
        };
        let Some(resting) = account::resting(book) else {
            return Ok(());
        };
        let network = session.credentials(cx)?.cell_id().dna_hash().clone().into();
        // Without one, the next audit is only slower.
        if let Err(error) = checkpoint::save(cx, &network, &resting) {
            tracing::warn!("cannot save a checkpoint: {error}");
        }
        Ok(())
    }
}

/// An account that a conductor answers for.
struct Live<'a>(&'a Session);

#[async_trait]
impl Account for Live<'_> {
    fn agent(&self, cx: &Ctx) -> Result<AgentPubKeyB64, ToolError> {
        let credentials = self.0.credentials(cx)?;
        Ok(credentials.cell_id().agent_pubkey().clone().into())
    }

    async fn ledger(&self, cx: &Ctx) -> Result<Ledger, ToolError> {
        call(self.0, cx, "get_ledger", ()).await
    }

    async fn page(&self, cx: &Ctx, before: Option<u32>, limit: u32) -> Result<History, ToolError> {
        let input = || Pagination {
            high_boundary: before,
            per_page: limit,
        };
        call_with(self.0, cx, "get_history", input).await
    }

    async fn head(&self, cx: &Ctx) -> Result<Option<(u32, ActionHash)>, ToolError> {
        let agent: AgentPubKey = self.agent(cx)?.into();
        let standing: ChainStanding = match call(self.0, cx, "get_chain_standing", agent).await {
            Ok(standing) => standing,
            // The network did not answer. That is not a fault of the account.
            Err(e) if e.code == ErrorCode::ZomeError => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(match standing.status {
            ChainStatus::Valid(head) => Some((head.action_seq, head.hash)),
            _ => None,
        })
    }

    /// The agent's own conductor holds its chain, so it is asked first. The network is
    /// asked for what it does not have.
    async fn record(&self, cx: &Ctx, id: &ActionHash) -> Result<Option<Record>, ToolError> {
        for option in [GetOptions::local, GetOptions::network] {
            let input = || GetInput {
                hash: id.clone().into(),
                option: option(),
            };
            let found: Option<Record> = call_with(self.0, cx, "hdk_get", input).await?;
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    async fn definitions(
        &self,
        cx: &Ctx,
        transactions: &[&Transaction],
        known: Definitions,
    ) -> Result<Definitions, ToolError> {
        let session = self.0;
        let mut found = Definitions {
            units: call(session, cx, "get_global_units_details", ()).await?,
            lanes: call(session, cx, "get_all_lane", ()).await?,
            ..known
        };
        let mut globals = Vec::new();
        let mut lanes = Vec::new();
        for tx in transactions {
            named(tx, &mut globals, &mut lanes);
        }
        globals.retain(|hash| !found.global.contains_key(&hash.to_string()));
        for hash in globals {
            let Some(record) = record(session, cx, &hash).await? else {
                continue;
            };
            let Ok(definition) = GlobalDefinition::try_from(&record) else {
                continue;
            };
            let fee = &definition.system_rave_agreements.compute_transaction_fee;
            let agreement = fee.agreement.clone();
            if let Entry::Vacant(slot) = found.collectors.entry(agreement.to_string()) {
                let id: ActionHash = agreement.clone().into();
                match call::<_, SmartAgreementExt>(session, cx, "get_smart_agreement", id).await {
                    Ok(read) => {
                        let collector = match read.executor_rules {
                            ExecutorRules::AuthorizedExecutor(agent) => Some(agent),
                            ExecutorRules::Any => None,
                        };
                        slot.insert(collector);
                    }
                    Err(e) if e.code == ErrorCode::ZomeError => {}
                    Err(e) => return Err(e),
                }
            }
            found.global.insert(hash.to_string(), Arc::new(definition));
        }
        for lane in &found.lanes {
            if let Some(current) = &lane.definition {
                let id = lane.basic_properties.id.to_string();
                found
                    .lane_of
                    .insert(current.definition_hash.to_string(), id);
            }
        }
        for hash in &lanes {
            if found.lane.contains_key(&hash.to_string()) {
                continue;
            }
            let Some(record) = record(session, cx, hash).await? else {
                continue;
            };
            if let Ok(definition) = LaneDefinition::try_from(&record) {
                found.lane.insert(hash.to_string(), definition);
            }
        }
        if lanes
            .iter()
            .any(|hash| !found.lane_of.contains_key(&hash.to_string()))
        {
            older_versions(session, cx, &mut found).await?;
        }
        Ok(found)
    }
}

async fn call<I, O>(session: &Session, cx: &Ctx, function: &str, input: I) -> Result<O, ToolError>
where
    I: Serialize + Debug + Clone,
    O: DeserializeOwned + Debug,
{
    call_with(session, cx, function, || input.clone()).await
}

/// For an input that cannot be cloned. A read may be sent twice.
async fn call_with<I, O>(
    session: &Session,
    cx: &Ctx,
    function: &str,
    input: impl Fn() -> I,
) -> Result<O, ToolError>
where
    I: Serialize + Debug,
    O: DeserializeOwned + Debug,
{
    let request = |client: hctk_conductor_client::AppClient| {
        let input = input();
        async move {
            client
                .call(ZOME, function, Effect::ReadNetwork, input, CALL)
                .await
        }
    };
    session.read(cx, request).await
}

async fn record(
    session: &Session,
    cx: &Ctx,
    hash: &ActionHashB64,
) -> Result<Option<Record>, ToolError> {
    let input = || GetInput {
        hash: ActionHash::from(hash.clone()).into(),
        option: GetOptions::default(),
    };
    call_with(session, cx, "hdk_get", input).await
}

/// Finds the lanes of replaced definitions. Each version is an update of the one
/// before, so walk back from the current one.
async fn older_versions(
    session: &Session,
    cx: &Ctx,
    found: &mut Definitions,
) -> Result<(), ToolError> {
    for lane in &found.lanes {
        let Some(current) = &lane.definition else {
            continue;
        };
        let mut hash = current.definition_hash.clone();
        for _ in 0..VERSIONS {
            let Some(record) = record(session, cx, &hash).await? else {
                break;
            };
            let ActionData::Update(update) = &record.action().data else {
                break;
            };
            hash = update.original_action_address.clone().into();
            let id = lane.basic_properties.id.to_string();
            found.lane_of.insert(hash.to_string(), id);
        }
    }
    Ok(())
}

/// The definitions that a transaction and those before it name, each once.
fn named(tx: &Transaction, globals: &mut Vec<ActionHashB64>, lanes: &mut Vec<ActionHashB64>) {
    let (global, by_lane) = named_by(&tx.details);
    if let Some(hash) = global.filter(|hash| !globals.contains(hash)) {
        globals.push(hash.clone());
    }
    for hash in by_lane {
        if !lanes.contains(hash) {
            lanes.push(hash.clone());
        }
    }
    for earlier in &tx.history {
        named(earlier, globals, lanes);
    }
}

/// The global definition and the lane definitions that one transaction names.
pub(crate) fn named_by(details: &TransactionDetails) -> (Option<&ActionHashB64>, &[ActionHashB64]) {
    match details {
        TransactionDetails::Proposal {
            global_definition,
            lane_definitions,
            ..
        }
        | TransactionDetails::Commitment {
            global_definition,
            lane_definitions,
            ..
        }
        | TransactionDetails::Accept {
            global_definition,
            lane_definitions,
            ..
        }
        | TransactionDetails::ParkedSpend {
            global_definition,
            lane_definitions,
            ..
        }
        | TransactionDetails::RAVE {
            global_definition,
            lane_definitions,
            ..
        } => (Some(global_definition), lane_definitions),
        TransactionDetails::Reject { .. }
        | TransactionDetails::Reclaim { .. }
        | TransactionDetails::Receipt { .. }
        | TransactionDetails::Parked { .. }
        | TransactionDetails::GroupedParked { .. } => (None, &[]),
    }
}

fn progress(status: WatchStatus) -> State {
    let mut waiting_for = Vec::new();
    let progress = match status {
        WatchStatus::Completed => Progress::Completed,
        WatchStatus::OutstandingActionBy(agents) => {
            waiting_for = agents.iter().map(ToString::to_string).collect();
            Progress::Waiting
        }
        WatchStatus::ActiveAgreement => Progress::AgreementActive,
        WatchStatus::RAVEExecuted(_) => Progress::AgreementExecuted,
        WatchStatus::TransferringOut => Progress::TransferringOut,
        WatchStatus::AwaitingCoupon => Progress::AwaitingCoupon,
        WatchStatus::WarrantFound(_) => Progress::CounterpartyWarranted,
    };
    State {
        progress,
        waiting_for,
    }
}

/// A page of a recording. The boundary counts transactions from the oldest.
fn recorded_page(book: &Book, before: Option<u32>, limit: u32) -> History {
    let total = book.history.len();
    let high = before.map_or(total, |before| total.min(before as usize));
    let low = high.saturating_sub(limit as usize);
    History {
        items: book.history[total - high..total - low].to_vec(),
        low_boundary: low as u32,
        end_of_chain: low == 0,
    }
}

/// The input of `get_all_smart_agreements`.
#[derive(Clone, Debug, Serialize)]
struct Folder {
    input: FolderType,
}

/// Uses only functions that the scoped key may call, which is why it does not ask Unyt for
/// all versions of one agreement.
pub(crate) async fn agreement(
    session: &Session,
    cx: &Ctx,
    id: &ActionHash,
) -> Result<Agreement, ToolError> {
    let mut found = Vec::new();
    for input in [FolderType::Public, FolderType::System, FolderType::Lane] {
        let input = Folder { input };
        let folder: Vec<Vec<SmartAgreementExt>> =
            call(session, cx, "get_all_smart_agreements", input).await?;
        let named = |versions: &Vec<SmartAgreementExt>| {
            versions
                .iter()
                .any(|v| ActionHash::from(v.id.clone()) == *id)
        };
        // One with tags of two kinds is in two folders.
        found.extend(folder.into_iter().filter(named).flatten());
    }
    let listed = !found.is_empty();
    if !listed {
        let mut next = Some(id.clone());
        for _ in 0..VERSIONS {
            let Some(id) = next.take() else {
                break;
            };
            found.push(call(session, cx, "get_smart_agreement", id.clone()).await?);
            let record = record(session, cx, &id.into()).await?;
            next = record.and_then(|record| match &record.action().data {
                ActionData::Update(update) => Some(update.original_action_address.clone()),
                _ => None,
            });
        }
    }
    found.sort_by_key(|version: &SmartAgreementExt| std::cmp::Reverse(version.published_at));
    let mut seen = std::collections::HashSet::new();
    found.retain(|version| seen.insert(version.id.clone()));
    let newest = &found[0];
    let template: ActionHash = newest.code_template_id.clone().into();
    let template = call(session, cx, "get_code_template", template).await?;
    let newest: ActionHash = newest.id.clone().into();
    let status: engine::State = call(session, cx, "get_status", newest).await?;
    Ok(Agreement {
        has_run: matches!(status.status, WatchStatus::Completed),
        versions: found,
        listed,
        template,
    })
}
