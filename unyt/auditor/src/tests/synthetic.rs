//! SYNTHETIC accounts. No conductor ever held them, and nobody signed them. They are for
//! what a local network cannot make in a test: a long history, an account that moved from
//! another network, and records that cannot be read.
//!
//! Each starts from the records of `rejected_commitment/alice.json`, which is real, and
//! repeats its commitment and reclaim with new ledgers. The hashes are genuine, so each
//! record still names the one before it.

use crate::{audit, Kind, Report};
use async_trait::async_trait;
use hctk_ledger::engine::entries::{Commitment, Reclaim};
use hctk_ledger::engine::{
    DeclaredEntryType, History, Ledger, Transaction, TransactionDetails, UnitMap,
};
use hctk_ledger::{
    read, resting, Account, Book, ChainRecord, Checkpoint, Definitions, Head, OpeningStateSummary,
    Reading, RecordType,
};
use hctk_ops::{Ctx, ToolError};
use hctk_profile::Profile;
use holo_hash::{ActionHash, AgentPubKeyB64, DnaHash, EntryHash};
use holochain_zome_types::prelude::{
    ActionData, ActionHashed, Entry, EntryType, Record, RecordEntry, Signature, SignedActionHashed,
    Timestamp,
};
use std::collections::HashMap;

const LABEL: &str = "SYNTHETIC: made up by unyt/auditor/src/tests/synthetic.rs";
/// The genesis records and the first permissions.
const BEGINNING: usize = 7;

struct Synthetic {
    template: Book,
    /// Oldest first, so the index is the position.
    records: Vec<Record>,
    by_id: HashMap<ActionHash, usize>,
    transactions: Vec<(usize, Transaction)>,
    /// In tenths of the base unit.
    balance: i64,
    owed: i64,
    /// What the network says is the newest record.
    head: Option<(u32, ActionHash)>,
}

fn units(tenths: i64) -> UnitMap {
    let sign = if tenths < 0 { "-" } else { "" };
    let text = format!("{sign}{}.{}", tenths.abs() / 10, tenths.abs() % 10);
    UnitMap::from(vec![(0, text.as_str())])
}

impl Synthetic {
    fn new() -> Self {
        let text = include_str!("../../../../fixtures/unyt/rejected_commitment/alice.json");
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        let template: Book = serde_json::from_value(value).unwrap();
        let mut account = Self {
            template,
            records: Vec::new(),
            by_id: HashMap::new(),
            transactions: Vec::new(),
            balance: 0,
            owed: 0,
            head: None,
        };
        for position in 0..BEGINNING {
            let record = account.template_at(position);
            account.keep(record);
        }
        account
    }

    /// Commits to give 10 and takes it back, as often as asked. Each time costs the fee
    /// of 0.1. This is two transactions and four records.
    fn rounds(mut self, rounds: usize) -> Self {
        for _ in 0..rounds {
            (self.balance, self.owed) = (self.balance - 101, self.owed + 1);
            self.transaction(RecordType::Commitment);
            self.link();
            self.balance += 100;
            self.transaction(RecordType::Reclaim);
            self.link();
        }
        self
    }

    fn ledger(&self) -> Ledger {
        let mut ledger = Ledger::empty();
        ledger.balance = units(self.balance);
        ledger.fees_owed = units(self.owed);
        ledger
    }

    fn template_at(&self, position: usize) -> Record {
        let chain = self.template.chain.as_ref().unwrap();
        let found = chain
            .records
            .iter()
            .find(|r| r.position as usize == position);
        found.unwrap().record().unwrap().unwrap()
    }

    fn template_of(&self, kind: RecordType) -> &ChainRecord {
        let chain = self.template.chain.as_ref().unwrap();
        chain.records.iter().find(|r| r.r#type == kind).unwrap()
    }

    fn transaction(&mut self, kind: RecordType) {
        let template = self.template_of(kind);
        let record = template.record().unwrap().unwrap();
        let entry = record.entry().as_option().unwrap();
        let entry = if kind == RecordType::Commitment {
            let mut read = Commitment::try_from(entry).unwrap();
            read.ledger = self.ledger();
            Entry::try_from(&read).unwrap()
        } else {
            let mut read = Reclaim::try_from(entry).unwrap();
            read.ledger = self.ledger();
            Entry::try_from(&read).unwrap()
        };
        let mut history = self.template.history.iter();
        let mut tx = history.find(|tx| tx.id == template.id).unwrap().clone();
        let id = self.append(&record, Some(entry));
        match &mut tx.details {
            TransactionDetails::Commitment { ledger, .. }
            | TransactionDetails::Reclaim { ledger, .. } => *ledger = self.ledger(),
            _ => unreachable!("only these two are used"),
        }
        tx.id = id.into();
        tx.timestamp = self.records.last().unwrap().action().timestamp();
        self.transactions.push((self.records.len() - 1, tx));
    }

    /// A notification, which is no transaction.
    fn link(&mut self) {
        let template = self.template_of(RecordType::Link).record();
        self.append(&template.unwrap().unwrap(), None);
    }

    /// A commitment by its type, with the entry of a reclaim.
    fn garbage(&mut self) {
        let record = |kind| self.template_of(kind).record().unwrap().unwrap();
        let (template, other) = (record(RecordType::Commitment), record(RecordType::Reclaim));
        self.append(&template, other.entry().as_option().cloned());
    }

    /// What an account that moved here starts from.
    fn opening(mut self, tenths: i64) -> Self {
        let dna = |byte| DnaHash::from_raw_32(vec![byte; 32]);
        let mut state = serde_json::json!({
            "opening_balance": {}, "opening_carry_forward_units": {},
            "closing_balance": {}, "closing_carry_forward_units": {},
            "agreement_carry_forward": [],
        });
        let lists = [
            "proposals",
            "commitments",
            "accepts",
            "receipts",
            "rejects",
            "reclaims",
            "spend_links",
        ];
        state["summary_tx"] = lists
            .map(|list| (list, Vec::<u8>::new()))
            .into_iter()
            .collect();
        let payload = serde_json::json!({
            "agent_pubkey": holo_hash::AgentPubKey::from(self.template.agent.clone()),
            "source_dna_hash": dna(1), "target_dna_hash": dna(2),
            "closing_state": state,
            "chain_top": ActionHash::from_raw_32(vec![3; 32]),
        });
        let mut summary: OpeningStateSummary = serde_json::from_value(serde_json::json!({
            "payload": payload,
            "close_action": ActionHash::from_raw_32(vec![4; 32]),
            "notary_signatures": [],
            "global_definition": ActionHash::from_raw_32(vec![5; 32]),
        }))
        .unwrap();
        summary.payload.closing_state.closing_balance = units(tenths);
        // Any record of an entry will do, once it names this type.
        let mut record = self
            .template_of(RecordType::Commitment)
            .record()
            .unwrap()
            .unwrap();
        let mut action = record.action().clone();
        if let ActionData::Create(create) = &mut action.data {
            if let EntryType::App(app) = &mut create.entry_type {
                app.entry_index = OpeningStateSummary::ENTRY_DEF_INDEX;
            }
        }
        record.signed_action = signed(action);
        self.append(&record, Some(Entry::try_from(&summary).unwrap()));
        self
    }

    fn append(&mut self, template: &Record, entry: Option<Entry>) -> ActionHash {
        let last = self.records.last().unwrap();
        let mut action = template.action().clone();
        action.header.prev_action = Some(last.action_address().clone());
        action.header.action_seq = last.action().action_seq() + 1;
        action.header.timestamp =
            Timestamp::from_micros(last.action().timestamp().as_micros() + 1_000_000);
        if let (Some(entry), ActionData::Create(create)) = (&entry, &mut action.data) {
            create.entry_hash = EntryHash::with_data_sync(entry);
        }
        let entry = entry.map_or(RecordEntry::NA, RecordEntry::Present);
        self.keep(Record {
            signed_action: signed(action),
            entry,
        })
    }

    fn keep(&mut self, record: Record) -> ActionHash {
        let id = record.action_address().clone();
        self.head = Some((record.action().action_seq(), id.clone()));
        self.by_id.insert(id.clone(), self.records.len());
        self.records.push(record);
        id
    }

    async fn read(&self, earlier: Option<Book>) -> (Book, Reading) {
        let cx = Ctx::new(Profile::resolve("unyt-1.0").unwrap());
        let (mut book, reading) = read(self, &cx, earlier).await.unwrap();
        book.synthetic = Some(LABEL.to_owned());
        (book, reading)
    }

    async fn audited(&self) -> Report {
        audit(&self.read(None).await.0)
    }
}

fn signed(action: holochain_zome_types::prelude::Action) -> SignedActionHashed {
    let hash = ActionHash::with_data_sync(&action);
    let hashed = ActionHashed::with_pre_hashed(action, hash);
    SignedActionHashed::with_presigned(hashed, Signature([0; 64]))
}

#[async_trait]
impl Account for Synthetic {
    fn agent(&self, _: &Ctx) -> Result<AgentPubKeyB64, ToolError> {
        Ok(self.template.agent.clone())
    }

    async fn ledger(&self, _: &Ctx) -> Result<Ledger, ToolError> {
        Ok(Synthetic::ledger(self))
    }

    /// In blocks of positions, as Unyt does it.
    async fn page(&self, _: &Ctx, before: Option<u32>, limit: u32) -> Result<History, ToolError> {
        let high = before.map_or(self.records.len(), |before| before as usize);
        let low = high.saturating_sub(limit.max(20) as usize);
        let from = self.transactions.partition_point(|(at, _)| *at < low);
        let to = self.transactions.partition_point(|(at, _)| *at < high);
        let here = self.transactions[from..to].iter().rev();
        Ok(History {
            items: here.map(|(_, tx)| tx.clone()).collect(),
            low_boundary: low as u32,
            end_of_chain: low == 0,
        })
    }

    async fn head(&self, _: &Ctx) -> Result<Option<(u32, ActionHash)>, ToolError> {
        Ok(self.head.clone())
    }

    async fn record(&self, _: &Ctx, id: &ActionHash) -> Result<Option<Record>, ToolError> {
        Ok(self.by_id.get(id).map(|at| self.records[*at].clone()))
    }

    async fn definitions(
        &self,
        _: &Ctx,
        _: &[&Transaction],
        _: Definitions,
    ) -> Result<Definitions, ToolError> {
        Ok(Definitions::clone(&self.template.definitions))
    }
}

/// What a checkpoint file does to an account.
fn saved(book: &Book) -> Book {
    let kept = resting(book).expect("a whole account can be kept");
    let value = serde_json::to_value(&kept).unwrap();
    serde_json::from_value(value).unwrap()
}

#[tokio::test]
async fn five_thousand_transactions_are_audited_to_the_start_and_then_only_the_new_ones() {
    let account = Synthetic::new().rounds(2_500);
    let (book, reading) = account.read(None).await;
    let first = audit(&book);
    assert_eq!(first.findings, []);
    assert_eq!(first.not_checked, Vec::<String>::new());
    assert!(first.complete);
    assert_eq!(first.transactions_checked, 5_000);
    assert_eq!(reading.checkpoint, Checkpoint::None);
    assert_eq!(reading.records_read, BEGINNING + 10_000);

    // Nothing is new.
    let (again, reading) = account.read(Some(saved(&book))).await;
    assert_eq!(audit(&again), first);
    assert_eq!(
        (reading.checkpoint, reading.records_read),
        (Checkpoint::Used, 0)
    );
    assert_eq!(reading.records_from_checkpoint, BEGINNING + 10_000);

    // Three more rounds, read with the checkpoint and without it.
    let account = account.rounds(3);
    let (with, reading) = account.read(Some(saved(&book))).await;
    assert_eq!(
        (reading.checkpoint, reading.records_read),
        (Checkpoint::Used, 12)
    );
    let with = audit(&with);
    assert_eq!(with, account.audited().await);
    assert_eq!((with.findings.len(), with.transactions_checked), (0, 5_006));
}

/// Any peer can say which record is the newest, and one can be behind the one that was asked
/// before. The two newest records here are no transactions, so only the network names them.
#[tokio::test]
async fn a_peer_that_is_behind_neither_breaks_an_audit_nor_shortens_the_checkpoint() {
    let mut account = Synthetic::new().rounds(2);
    account.link();
    let all = account.records.len();
    let (book, reading) = account.read(None).await;
    assert_eq!(reading.records_read, all);
    let (checkpoint, first) = (saved(&book), audit(&book));
    let kept = |book: &Book| saved(book).chain.unwrap().records;

    let behind = account.records[all - 2].action_address().clone();
    let position = all as u32 - 2;
    account.head = Some((position, behind));

    // Read in full, the account ends at the head that this peer reports.
    let (full, reading) = account.read(None).await;
    assert_eq!(reading.records_read, all - 1);
    let report = audit(&full);
    assert_eq!(report.chain_head, Some(Head::Seen { position }));
    assert!(report.complete, "{report:?}");
    assert_eq!((&report.findings, &report.unread), (&vec![], &vec![]));
    assert_eq!(report.transactions_checked, first.transactions_checked);

    // The checkpoint knows more than this peer, and keeps it.
    let (with, reading) = account.read(Some(checkpoint.clone())).await;
    assert_eq!(
        (reading.checkpoint, reading.records_read),
        (Checkpoint::Used, 0)
    );
    assert_eq!(reading.records_from_checkpoint, all);
    assert_eq!(audit(&with), report);
    assert_eq!(kept(&with), checkpoint.chain.clone().unwrap().records);

    // Also when there is a new transaction, which the conductor itself knows of.
    let head = account.head.clone();
    let mut account = account.rounds(1);
    account.head = head;
    let (with, reading) = account.read(Some(checkpoint)).await;
    assert_eq!(
        (reading.checkpoint, reading.records_read),
        (Checkpoint::Used, 3)
    );
    assert_eq!(kept(&with).len(), all + 3);
    let report = audit(&with);
    assert!(report.complete && report.findings.is_empty(), "{report:?}");
}

/// Then only the record that the network names shows that a checkpoint is of this chain.
#[tokio::test]
async fn a_checkpoint_is_known_by_the_head_if_the_newest_page_has_no_transaction() {
    let account = |balance, rounds, links| {
        let mut account = Synthetic::new();
        account.balance = balance;
        let mut account = account.rounds(rounds);
        (0..links).for_each(|_| account.link());
        account
    };
    // An account without any transaction, and one whose last was long ago.
    for (rounds, links, length) in [(0, 1, 8), (2, 30, 45)] {
        let mut ours = account(0, rounds, links);
        let (book, reading) = ours.read(None).await;
        assert_eq!((reading.records_read, book.complete), (length, true));
        let records = |book: &Book| saved(book).chain.unwrap().records;
        let kept = records(&book);

        // An up-to-date peer, and then one that is a record behind.
        for position in [length - 1, length - 2] {
            let id = ours.records[position].action_address().clone();
            ours.head = Some((position as u32, id));
            let (with, reading) = ours.read(Some(saved(&book))).await;
            let used = (reading.checkpoint, reading.records_read);
            assert_eq!(used, (Checkpoint::Used, 0));
            assert_eq!(reading.records_from_checkpoint, length);
            assert_eq!(records(&with), kept, "the checkpoint changed");
        }
    }

    // The network names a record that nobody here has, at a position that the checkpoint
    // has. Only the hash tells them apart.
    let (mut ours, other) = (account(0, 2, 30), account(1_000, 2, 30));
    let (book, _) = ours.read(None).await;
    let (named, top) = (other.head.unwrap(), ours.head.unwrap());
    assert_eq!(named.0, top.0);
    assert_ne!(named.1, top.1);
    ours.head = Some(named);
    let (with, reading) = ours.read(Some(saved(&book))).await;
    assert_eq!(reading.checkpoint, Checkpoint::DoesNotFit);
    assert_eq!(reading.records_from_checkpoint, 0);
    assert!(
        resting(&with).is_none(),
        "this would replace the checkpoint"
    );
}

#[tokio::test]
async fn a_checkpoint_of_another_chain_is_not_used() {
    let (other, _) = Synthetic::new().opening(5).rounds(4).read(None).await;
    let account = Synthetic::new().rounds(4);
    let (book, reading) = account.read(Some(saved(&other))).await;
    assert_eq!(reading.checkpoint, Checkpoint::DoesNotFit);
    assert_eq!(reading.records_from_checkpoint, 0);
    assert_eq!(audit(&book), account.audited().await);
}

#[tokio::test]
async fn a_checkpoint_is_not_kept_while_a_record_is_unread() {
    let mut account = Synthetic::new().rounds(2);
    account.garbage();
    assert!(resting(&account.read(None).await.0).is_none());
}

#[tokio::test]
async fn a_record_that_cannot_be_decoded_is_named() {
    let mut account = Synthetic::new().rounds(2);
    let at = account.records.len();
    account.garbage();
    let account = account.rounds(2);
    let id = account.records[at].action_address().to_string();

    // As a recording, so through a file as well.
    let (book, _) = account.read(None).await;
    let file = std::env::temp_dir().join(format!("hctk-synthetic-{}.json", std::process::id()));
    std::fs::write(&file, serde_json::to_string(&book).unwrap()).unwrap();
    let source = hctk_ledger::Source::recording(&file);
    std::fs::remove_file(&file).unwrap();
    let cx = Ctx::new(Profile::resolve("unyt-1.0").unwrap());
    let (book, _) = source.unwrap().book(&cx, false).await.unwrap();

    let report = audit(&book);
    assert!(!report.complete);
    assert_eq!(report.findings, []);
    let [unread] = &report.unread[..] else {
        panic!("{:?}", report.unread)
    };
    assert_eq!(unread.record, id);
    assert_eq!(unread.position as usize, at);
    assert_eq!(unread.r#type, RecordType::Commitment);
    assert!(unread.reason.contains("decoded") && !unread.newer_than_history);
    assert!(report.not_checked.iter().any(|note| note.contains(&id)));
}

#[tokio::test]
async fn a_missing_record_ends_the_audit_there() {
    let mut account = Synthetic::new().rounds(6);
    let at = BEGINNING + 9;
    account.by_id.remove(account.records[at].action_address());
    let report = account.audited().await;
    assert!(!report.complete);
    assert_eq!(report.findings, []);
    assert_eq!(report.unread[0].position as usize, at);
    assert_eq!(report.unread[0].r#type, RecordType::Missing);
}

#[tokio::test]
async fn the_newest_record_of_the_chain_is_compared_with_the_history() {
    // A transaction that Unyt's history does not show yet.
    let mut account = Synthetic::new().rounds(3);
    account.transactions.truncate(4);
    let report = account.audited().await;
    assert!(!report.complete);
    let newer: Vec<_> = report.unread.iter().map(|r| r.newer_than_history).collect();
    assert_eq!(newer, [true, true]);
    assert_eq!(report.findings, []);

    // The network is behind, or says nothing. Neither is an error.
    let mut account = Synthetic::new().rounds(3);
    let behind = BEGINNING + 5;
    let hash = account.records[behind].action_address().clone();
    account.head = Some((behind as u32, hash));
    let report = account.audited().await;
    assert_eq!(
        report.chain_head,
        Some(Head::Seen {
            position: behind as u32
        })
    );
    assert!(report.complete && report.findings.is_empty());
    account.head = None;
    let report = account.audited().await;
    assert_eq!(report.chain_head, Some(Head::Absent));
    assert!(report.complete && report.findings.is_empty());
}

#[tokio::test]
async fn an_account_that_moved_starts_from_its_closing_balance() {
    let moved = |stated: i64| {
        let mut account = Synthetic::new().opening(stated);
        account.balance = 2_500;
        account.rounds(3)
    };
    let report = moved(2_500).audited().await;
    assert_eq!(report.findings, []);
    assert!(report.complete);
    let opening = report.opening.as_ref().unwrap();
    assert_eq!(opening.position as usize, BEGINNING);
    assert_eq!(serde_json::to_value(&opening.balance).unwrap()["0"], "250");
    assert!(report
        .not_checked
        .iter()
        .any(|note| note.contains("notary signatures")));

    let report = moved(3_000).audited().await;
    let [finding] = &report.findings[..] else {
        panic!("{:?}", report.findings)
    };
    assert_eq!(
        (finding.kind, finding.field),
        (Kind::BrokenBalance, "balance")
    );
    assert_eq!(finding.expected.as_deref(), Some("289.9"));
    assert_eq!(finding.recorded, "239.9");
}
