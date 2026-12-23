//! The checks. Pure functions over a [`Book`], so a recording and a live account go
//! through the same code.
//!
//! The rules for `proposed_balance`, and for what each type of transaction does to a
//! ledger, are ported from `Ledger` and `TxStateManager` in Unyt's `rave_engine` 0.16.0,
//! which run only inside a zome. Copyright (c) 2024-2026 Unyt Accounting Software, LTD,
//! under the MIT licence in `LICENSE-rave_engine`.

use crate::fee::{self, Fee};
use hctk_ledger::engine::entries::{PaymentSource, RejectHash, UnytType};
use hctk_ledger::engine::{CarryForwardUnits, Ledger, Transaction, TransactionDetails, UnitMap};
use hctk_ledger::{
    amounts, type_name, Amounts, Book, Chain, ChainRecord, Content, Definitions, Head, Unread,
    ZFuel,
};
use holo_hash::ActionHashB64;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The fee is not what the named global definition charges.
    WrongFee,
    /// The amount is not that of the transaction it answers, or not what the ledger moved.
    WrongAmount,
    /// A ledger does not follow from the one before it.
    BrokenBalance,
    /// A unit is not defined where the transaction says it is.
    UnknownUnit,
    /// The history does not say what the record on the chain says.
    RecordDiffers,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Finding {
    pub kind: Kind,
    /// Absent when the current ledger is what does not follow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transaction: Option<String>,
    pub unit: String,
    /// `balance`, `fees_owed`, `proposed_balance`, `fee` or `amount`.
    pub field: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    pub recorded: String,
    pub message: String,
}

/// What an account that moved from an earlier network started with here.
#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Opening {
    pub record: String,
    pub position: u32,
    pub balance: Amounts,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Report {
    /// Everything that does not agree. Empty if nothing was found.
    pub findings: Vec<Finding>,
    pub transactions_checked: usize,
    /// Whether the audit reached the start of the chain and could read every record that
    /// belongs in it.
    pub complete: bool,
    /// Every record that Unyt's history leaves out or that could not be read. Ordinary
    /// records that are no transaction, such as a notification, are not listed.
    pub unread: Vec<Unread>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opening: Option<Opening>,
    /// The newest record that the network knows of. If it is `absent`, newer records may
    /// exist. The network can be behind this conductor, and that is not an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain_head: Option<Head>,
    /// What the audit could not check, and why. No findings means little for these.
    pub not_checked: Vec<String>,
}

/// The part of a ledger that a transaction moves.
#[derive(Clone, Debug)]
struct Totals {
    balance: UnitMap,
    fees_owed: UnitMap,
    proposed: UnitMap,
}

impl From<&Ledger> for Totals {
    fn from(ledger: &Ledger) -> Self {
        Self {
            balance: ledger.balance.clone(),
            fees_owed: ledger.fees_owed.clone(),
            proposed: ledger.proposed_balance.clone(),
        }
    }
}

/// The ledger that the next transaction builds on.
#[derive(Clone, Debug)]
struct Before {
    recorded: Totals,
    /// What it should have been. It differs from `recorded` where a finding says so. The
    /// next ledger may follow from either, and then the mistake is reported only once.
    right: Totals,
}

impl From<Totals> for Before {
    fn from(totals: Totals) -> Self {
        Self {
            recorded: totals.clone(),
            right: totals,
        }
    }
}

/// What a transaction states about itself.
struct Stated {
    amount: UnitMap,
    fee: UnitMap,
    after: Option<Totals>,
}

pub fn audit(book: &Book) -> Report {
    let chain = book.chain.as_ref();
    let unread = book.unread();
    let mut copies = HashMap::new();
    for tx in &book.history {
        collect(&tx.history, &mut copies);
    }
    let records = chain.map_or(&[][..], |chain| &chain.records);
    let mut audit = Audit {
        book,
        records: records.iter().map(|record| (&record.id, record)).collect(),
        copies,
        findings: Vec::new(),
        notes: BTreeSet::new(),
    };
    let checked = audit.run(&unread);
    Report {
        findings: audit.findings,
        transactions_checked: checked,
        complete: book.complete && unread.is_empty(),
        unread,
        opening: chain.and_then(Chain::opening).map(|(record, summary)| {
            let ledger = Ledger::from(summary);
            Opening {
                record: record.id.to_string(),
                position: record.position,
                balance: amounts(&ledger.balance),
            }
        }),
        chain_head: chain.map(|chain| chain.head.clone()),
        not_checked: audit.notes.into_iter().collect(),
    }
}

/// The amounts of the transactions that others quote, by their hash.
fn collect<'a>(quoted: &'a [Transaction], copies: &mut HashMap<&'a ActionHashB64, &'a UnitMap>) {
    for tx in quoted {
        copies.entry(&tx.id).or_insert(&tx.amount);
        collect(&tx.history, copies);
    }
}

struct Audit<'a> {
    book: &'a Book,
    records: HashMap<&'a ActionHashB64, &'a ChainRecord>,
    copies: HashMap<&'a ActionHashB64, &'a UnitMap>,
    findings: Vec<Finding>,
    notes: BTreeSet<String>,
}

/// One step through the account, oldest first.
enum Step<'a> {
    Transaction(&'a Transaction),
    Unread(&'a Unread),
}

impl<'a> Audit<'a> {
    fn run(&mut self, unread: &[Unread]) -> usize {
        let mut checked = 0;
        let mut before = self.opening();
        // An account without raw records may have moved from another network.
        let mut sure = self.book.chain.is_some();
        for step in self.steps(unread) {
            let tx = match step {
                Step::Transaction(tx) => tx,
                Step::Unread(record) => {
                    if let Some(after) = self.ledger_of_unread(record) {
                        before = after;
                    }
                    continue;
                }
            };
            checked += 1;
            let undefined = self.check_units(tx);
            let stated = self.stated(tx);
            if undefined {
                self.notes.insert(format!(
                    "the amount, fee and ledger of {}, because it has a unit that is not defined",
                    describe(tx)
                ));
                // The next ledger can still follow from the one that this left.
                let after = stated.after.map(|after| Some(after.into()));
                before = after.unwrap_or(before);
                continue;
            }
            let Some(after) = &stated.after else {
                self.check_without_ledger(tx, &stated);
                continue;
            };
            let from = match &before {
                Some(before) => before.clone(),
                // Nothing to follow on from, so only what stands alone can be checked.
                None => {
                    self.check_without_ledger(tx, &stated);
                    before = Some(after.clone().into());
                    sure = true;
                    continue;
                }
            };
            let (wrong, right) = self.explain(&from, tx, &stated, after);
            let unsure = |finding: &Finding| finding.kind == Kind::BrokenBalance && !sure;
            if wrong.iter().any(unsure) {
                self.notes.insert(format!(
                    "the opening balance: {} does not start from an empty ledger, as when an \
                     account moves from an earlier network",
                    describe(tx)
                ));
                before = Some(after.clone().into());
            } else {
                self.findings.extend(wrong);
                before = Some(Before {
                    recorded: after.clone(),
                    right,
                });
            }
            sure = true;
        }
        self.check_current(before);
        self.note_the_rest();
        checked
    }

    /// Oldest first. The place on the chain decides, if it is known.
    fn steps<'b>(&self, unread: &'b [Unread]) -> Vec<Step<'b>>
    where
        'a: 'b,
    {
        let own = self.book.history.iter().rev();
        let own = own.filter(|tx| tx.creator == self.book.agent);
        let Some(chain) = &self.book.chain else {
            let mut own: Vec<&Transaction> = own.collect();
            // Stable, so transactions with the same time keep the chain's order.
            own.sort_by_key(|tx| tx.timestamp);
            return own.into_iter().map(Step::Transaction).collect();
        };
        let places: HashMap<_, _> = chain.records.iter().map(|r| (&r.id, r.position)).collect();
        let mut steps: Vec<(Option<u32>, Step)> = own
            .map(|tx| (places.get(&tx.id).copied(), Step::Transaction(tx)))
            .collect();
        steps.extend(unread.iter().map(|r| (Some(r.position), Step::Unread(r))));
        steps.sort_by_key(|(place, _)| *place);
        steps.into_iter().map(|(_, step)| step).collect()
    }

    /// The ledger that the account starts from. `None` if that is not known.
    fn opening(&mut self) -> Option<Before> {
        if !self.book.complete {
            return None;
        }
        let opening = self.book.chain.as_ref().and_then(Chain::opening);
        let ledger = match opening {
            None => Ledger::empty(),
            Some((record, summary)) => {
                self.notes.insert(format!(
                    "the notary signatures of the opening balance {}, and the earlier network \
                     that it came from",
                    record.id
                ));
                Ledger::from(summary)
            }
        };
        Some(Totals::from(&ledger).into())
    }

    /// The outer `None` means that the record cannot have changed the ledger. The inner one
    /// means that nobody knows what it changed.
    fn ledger_of_unread(&mut self, unread: &Unread) -> Option<Option<Before>> {
        let chain = self.book.chain.as_ref()?;
        let record = chain
            .records
            .iter()
            .find(|r| r.position == unread.position)?;
        let known = match record.content() {
            Ok(Some(Content::Ledger { ledger, .. })) => Some(Totals::from(&*ledger).into()),
            Ok(Some(Content::Other)) if unread.r#type.is_transaction() => return None,
            _ => None,
        };
        self.notes.insert(format!(
            "whether the ledger in record {} at position {} follows from the one before it",
            unread.record, unread.position
        ));
        Some(known)
    }

    fn note_the_rest(&mut self) {
        let book = self.book;
        if book.ledger.carry_forward_units != CarryForwardUnits::new() {
            let note = "`carry_forward_units`, which are listed and not summed";
            self.notes.insert(note.to_owned());
        }
        if !book.complete {
            self.notes.insert(format!(
                "transactions older than the newest {}",
                book.history.len()
            ));
        }
        if book.chain.is_none() {
            let why = if book.format < 2 {
                "because this recording is in format 1, which has no raw records"
            } else {
                "because no record of the chain could be found"
            };
            self.notes.insert(format!(
                "whether Unyt's history leaves out any record, {why}"
            ));
        }
    }

    /// What the transaction states. The record on the chain is signed, so where the two
    /// differ, that is a finding, and the record is what the other checks use.
    fn stated(&mut self, tx: &Transaction) -> Stated {
        let mut stated = Stated {
            amount: tx.amount.clone(),
            fee: tx.fee.clone(),
            after: totals(&tx.details),
        };
        let record = self.records.get(&tx.id);
        let content = record.and_then(|record| record.content().ok().flatten());
        let Some(Content::Ledger {
            amount,
            fee,
            ledger,
        }) = content
        else {
            return stated;
        };
        let signed = Totals::from(&*ledger);
        if let Some(amount) = amount {
            self.differs(tx, "amount", &amount, &stated.amount);
            stated.amount = amount;
        }
        self.differs(tx, "fee", &fee, &stated.fee);
        stated.fee = fee;
        if let Some(after) = &stated.after {
            for ((field, signed), (_, shown)) in signed.fields().into_iter().zip(after.fields()) {
                self.differs(tx, field, signed, shown);
            }
        }
        stated.after = Some(signed);
        stated
    }

    fn differs(
        &mut self,
        tx: &Transaction,
        field: &'static str,
        signed: &UnitMap,
        shown: &UnitMap,
    ) {
        let new = differences(signed, shown).map(|(unit, signed, shown)| Finding {
            kind: Kind::RecordDiffers,
            transaction: Some(tx.id.to_string()),
            message: format!(
                "the history gives {} a `{field}` of {shown} in unit {unit}, and its signed record \
                 on the chain says {signed}",
                describe(tx)
            ),
            unit,
            field,
            expected: Some(signed.to_string()),
            recorded: shown.to_string(),
        });
        let undefined: BTreeSet<&String> = self
            .findings
            .iter()
            .filter(|known| known.kind == Kind::UnknownUnit)
            .filter(|known| known.transaction.as_ref() == Some(&tx.id.to_string()))
            .map(|known| &known.unit)
            .collect();
        // Those are reported already.
        let new = new.filter(|finding| !undefined.contains(&finding.unit));
        let new: Vec<Finding> = new.collect();
        self.findings.extend(new);
    }

    /// Every unit must come from a definition that the transaction names. One that
    /// names none, such as a receipt, uses those of the transactions before it. Returns
    /// whether one in the amount or the fee does not.
    fn check_units(&mut self, tx: &Transaction) -> bool {
        let definitions = &self.book.definitions;
        let mut defined = BTreeSet::new();
        let readable = units_named(tx, definitions, &mut defined);
        let has_units = !tx.amount.is_empty() || !tx.fee.is_empty();
        if has_units && !readable {
            self.notes.insert(format!(
                "units of {}, because a definition it names could not be read",
                tx.id
            ));
        }
        let mut seen = BTreeSet::new();
        for (field, amounts) in [("amount", &tx.amount), ("fee", &tx.fee)] {
            for (unit, amount) in amounts.iter() {
                let known =
                    definitions.unit(unit).is_some() && (!readable || defined.contains(unit));
                if !known && seen.insert(unit.clone()) {
                    self.unknown_unit(Some(tx), unit, field, amount);
                }
            }
        }
        let unknown = !seen.is_empty();
        let Some(after) = totals(&tx.details) else {
            return unknown;
        };
        for (field, amounts) in after.fields() {
            for (unit, amount) in amounts.iter() {
                if definitions.unit(unit).is_none() && seen.insert(unit.clone()) {
                    self.unknown_unit(Some(tx), unit, field, amount);
                }
            }
        }
        unknown
    }

    fn unknown_unit(
        &mut self,
        tx: Option<&Transaction>,
        unit: &str,
        field: &'static str,
        amount: &ZFuel,
    ) {
        let place = tx.map_or("the current ledger".to_owned(), describe);
        self.findings.push(Finding {
            kind: Kind::UnknownUnit,
            transaction: tx.map(|tx| tx.id.to_string()),
            unit: unit.to_owned(),
            field,
            expected: None,
            recorded: amount.to_string(),
            message: format!(
                "{place} has {amount} of unit {unit} in `{field}`, and no definition it names has \
                 that unit"
            ),
        });
    }

    /// A transaction that carries no ledger, or that has none to follow on from.
    fn check_without_ledger(&mut self, tx: &Transaction, stated: &Stated) {
        let source = self.source(tx);
        if let Some(source) = source {
            self.findings
                .extend(wrong_amounts(tx, &source, &stated.amount));
        }
        let (fee, note) = self.fee_on(tx, &stated.amount, &stated.fee);
        self.notes.extend(note);
        if let Some(fee) = fee {
            self.findings.extend(wrong_fees(tx, &fee, &stated.fee));
        }
    }

    /// Finds the fewest mistakes that explain what a transaction states. One wrong figure
    /// disagrees with several others, and naming them all would hide which it is. Returns
    /// them, and the ledger as it should have been.
    fn explain(
        &mut self,
        before: &Before,
        tx: &Transaction,
        stated: &Stated,
        after: &Totals,
    ) -> (Vec<Finding>, Totals) {
        let effects = self.effects(tx);
        if effects.is_empty() {
            self.check_without_ledger(tx, stated);
            return (Vec::new(), after.clone());
        }
        let mut best: Option<(Vec<Finding>, Totals)> = None;
        for effect in &effects {
            let source = match effect.moves {
                // Unyt collects everything that is owed, and never a part of it.
                Some(Moves::FeesPaid) => Some(before.right.fees_owed.clone()),
                _ => self.source(tx),
            };
            // As stated, then as another transaction has it, or else as the ledger moved.
            let mut amounts = vec![stated.amount.clone()];
            // What another transaction quotes is better evidence than what the ledger moved.
            let known = source.clone();
            amounts.extend(known.or_else(|| self.implied(before, tx, stated, after, effect)));
            for amount in &amounts {
                let (right_fee, note) = self.fee_on(tx, amount, &stated.fee);
                if *amount == stated.amount {
                    self.notes.extend(note);
                }
                let right_fee = right_fee.unwrap_or_else(|| stated.fee.clone());
                let should = source.as_ref().unwrap_or(amount);
                let mut wrong = wrong_amounts(tx, should, &stated.amount);
                wrong.extend(wrong_fees(tx, &right_fee, &stated.fee));
                for fee in [&stated.fee, &right_fee] {
                    let (ledger, right) = self.follow(before, tx, amount, fee, after, effect);
                    let mut all = wrong.clone();
                    all.extend(ledger);
                    if best.as_ref().is_none_or(|(best, _)| all.len() < best.len()) {
                        best = Some((all, right));
                    }
                }
            }
        }
        best.expect("the stated amount was tried")
    }

    /// Compares the ledger with what this amount and fee should have made of the one before.
    fn follow(
        &mut self,
        before: &Before,
        tx: &Transaction,
        amount: &UnitMap,
        fee: &UnitMap,
        after: &Totals,
        effect: &Effect,
    ) -> (Vec<Finding>, Totals) {
        let mut findings = Vec::new();
        let mut right = after.clone();
        let from_recorded = self.advance(&before.recorded, tx, amount, fee, after, effect);
        let from_right = self.advance(&before.right, tx, amount, fee, after, effect);
        for ((unit, recorded), right_here) in from_recorded.iter().zip(from_right.values()) {
            for (index, (field, stated)) in after.fields().into_iter().enumerate() {
                let stated = stated.get_safe(unit);
                let agrees = |expected: &Expected| match expected {
                    Expected::NotChecked => true,
                    Expected::Is(amount) => *amount == Some(stated),
                };
                if agrees(&recorded[index]) || agrees(&right_here[index]) {
                    continue;
                }
                let Expected::Is(expected) = right_here[index] else {
                    continue;
                };
                findings.push(broken(Some(tx), unit.clone(), field, expected, stated));
                if let Some(expected) = expected {
                    right.set(index, unit, expected);
                }
            }
        }
        (findings, right)
    }

    /// The ledger after a transaction of this amount and fee, unit by unit.
    fn advance(
        &mut self,
        from: &Totals,
        tx: &Transaction,
        amount: &UnitMap,
        fee: &UnitMap,
        after: &Totals,
        effect: &Effect,
    ) -> BTreeMap<String, [Expected; 3]> {
        let released = match &effect.release {
            Release::Of { amount, .. } => amount.clone(),
            _ => UnitMap::new(),
        };
        let units = units_in([
            &from.balance,
            &after.balance,
            &from.fees_owed,
            &after.fees_owed,
            &from.proposed,
            &after.proposed,
            amount,
            fee,
            &released,
        ]);
        let mut all = BTreeMap::new();
        for unit in units {
            // Reported already, as an unknown unit.
            let Some(definition) = self.book.definitions.unit(&unit) else {
                continue;
            };
            let measured = match &definition.unit_type {
                UnytType::MonetaryUnit(_) => false,
                UnytType::MeasurementUnit(_) => true,
                UnytType::RatedUnit(_) | UnytType::NameableUnit(_) => {
                    let note = format!("balances of unit {unit}, whose amounts are not summed");
                    self.notes.insert(note);
                    continue;
                }
            };
            if let Release::Unknown = effect.release {
                self.notes.insert(format!(
                    "`proposed_balance` after {}, because the proposal that it gives back, or the \
                     fee on it, could not be read",
                    describe(tx)
                ));
            }
            let expected = effect.on(from, &unit, measured, amount, fee);
            all.insert(unit, expected);
        }
        all
    }

    /// The amount that would have moved the ledger as it did move, with the stated fee.
    /// Only what the ledger shows can be told from it.
    fn implied(
        &mut self,
        before: &Before,
        tx: &Transaction,
        stated: &Stated,
        after: &Totals,
        effect: &Effect,
    ) -> Option<UnitMap> {
        let nothing = UnitMap::new();
        let still = self.advance(&before.right, tx, &nothing, &stated.fee, after, effect);
        let mut implied: BTreeMap<String, ZFuel> = stated
            .amount
            .iter()
            .map(|(unit, amount)| (unit.clone(), *amount))
            .collect();
        let zero = ZFuel::zero();
        for (unit, fields) in still {
            let (index, sign) = match effect.shows()? {
                Shown::Proposed => (2, -1),
                Shown::Given => (0, -1),
                Shown::GivenPositive => (0, 1),
                Shown::Both => (0, 0),
            };
            let Expected::Is(Some(base)) = fields[index] else {
                continue;
            };
            let recorded = stated.amount.get_safe(&unit);
            let left = after.fields()[index].1.get_safe(&unit);
            let definition = self.book.definitions.unit(&unit)?;
            let measured = matches!(definition.unit_type, UnytType::MeasurementUnit(_));
            let amount = if measured {
                // Measurements add up whichever way they go, so the sign is not shown.
                let size = (left - base).ok()?;
                if recorded < zero {
                    (zero - size).ok()?
                } else {
                    size
                }
            } else {
                let gone = (base - left).ok()?;
                match sign {
                    0 => (zero - gone).ok()?,
                    _ if gone > zero && sign > 0 => gone,
                    _ if gone > zero => (zero - gone).ok()?,
                    // Nothing was given. What was to be received does not show.
                    -1 if recorded >= zero => recorded,
                    _ => zero,
                }
            };
            implied.insert(unit, amount);
        }
        Some(UnitMap::load(implied))
    }

    /// The fee that should be charged on this amount. `None` if it cannot be known, with
    /// the reason to note.
    fn fee_on(
        &self,
        tx: &Transaction,
        amount: &UnitMap,
        stated: &UnitMap,
    ) -> (Option<UnitMap>, Option<String>) {
        let definitions = &self.book.definitions;
        let (amount, global) = match &tx.details {
            TransactionDetails::Proposal { .. }
            | TransactionDetails::Commitment { .. }
            | TransactionDetails::Accept { .. } => {
                (Some(amount.clone()), hctk_ledger::global_named(tx))
            }
            TransactionDetails::ParkedSpend { .. } => {
                (negated(amount), hctk_ledger::global_named(tx))
            }
            _ => return (Some(UnitMap::new()), None),
        };
        let unknown = |why: &str| (None, Some(format!("the fee of {}, because {why}", tx.id)));
        let Some(definition) = global.and_then(|global| definitions.global.get(&global)) else {
            return unknown("its global definition could not be read");
        };
        if pays_fees(tx, definitions) == Some(true) {
            // No fee on paying fees.
            return (Some(UnitMap::new()), None);
        }
        let fee = amount.and_then(|amount| {
            fee::expected(&amount, definition, &tx.creator, &definitions.collectors)
        });
        match fee {
            Some(Fee::UnlessCollector(_)) if stated.is_empty() => (
                None,
                Some(format!(
                    "why {} has no fee: whoever collects the fees pays none, and that agreement \
                     could not be read",
                    tx.id
                )),
            ),
            Some(Fee::Known(fee) | Fee::UnlessCollector(fee)) => (Some(fee), None),
            None => unknown("its amount is out of range"),
        }
    }

    /// The amount that a transaction takes from another. `None` if it sets its own, or if
    /// the other cannot be read.
    fn source(&self, tx: &Transaction) -> Option<UnitMap> {
        let quoted = |id: &ActionHashB64| quoted(&tx.history, id);
        let found = match &tx.details {
            TransactionDetails::Commitment {
                proposal_hash: Some(id),
                ..
            } => self.inverted(&quoted(id)?.amount),
            TransactionDetails::Accept { .. } => {
                let answers =
                    |tx: &&Transaction| matches!(tx.details, TransactionDetails::Commitment { .. });
                self.inverted(&tx.history.iter().find(answers)?.amount)
            }
            TransactionDetails::Receipt { source, .. } => match source {
                PaymentSource::Accept(id) => self.inverted(&quoted(id)?.amount),
                PaymentSource::ExecutionInstance(id) => {
                    let run = quoted(id)?;
                    let TransactionDetails::RAVE { output, .. } = &run.details else {
                        return None;
                    };
                    let mine = output.unyt_allocation.as_ref()?.iter();
                    let mine = mine.filter(|allocation| allocation.receiver == tx.creator);
                    total(mine.map(|allocation| &allocation.amounts))
                }
            },
            TransactionDetails::Reject { rejected_hash, .. } => {
                Some(quoted(&rejected(rejected_hash))?.amount.clone())
            }
            TransactionDetails::Reclaim { reject, .. } => {
                Some(quoted(&rejected(&reject.hash))?.amount.clone())
            }
            TransactionDetails::RAVE { total_amount, .. } => Some(total_amount.clone()),
            _ => None,
        };
        // Otherwise the way that a later transaction quotes it.
        found.or_else(|| self.copies.get(&tx.id).map(|amount| (*amount).clone()))
    }

    /// As the other agent sees it. `None` if a unit is not known.
    fn inverted(&self, amount: &UnitMap) -> Option<UnitMap> {
        let mut inverted = BTreeMap::new();
        for (unit, amount) in amount.iter() {
            let definition = self.book.definitions.unit(unit)?;
            let amount = if definition.unit_type.should_invert_sign() {
                (ZFuel::zero() - *amount).ok()?
            } else {
                *amount
            };
            inverted.insert(unit.clone(), amount);
        }
        Some(UnitMap::load(inverted))
    }

    /// The current ledger is the one that the newest transaction left.
    fn check_current(&mut self, newest: Option<Before>) {
        let current = Totals::from(&self.book.ledger);
        let Some(newest) = newest else {
            let empty = current
                .fields()
                .iter()
                .all(|(_, amounts)| amounts.is_zero());
            if !empty {
                self.notes.insert(
                    "the current balance, because no transaction read here carries a ledger"
                        .to_owned(),
                );
            }
            return;
        };
        let (recorded, right) = (newest.recorded.fields(), newest.right.fields());
        for (index, (field, current)) in current.fields().into_iter().enumerate() {
            let (recorded, right) = (recorded[index].1, right[index].1);
            for unit in units_in([recorded, right, current]) {
                let have = current.get_safe(&unit);
                if self.book.definitions.unit(&unit).is_none() {
                    // Reported with the transaction, unless only the ledger has it.
                    if recorded.get(&unit).is_none() {
                        self.unknown_unit(None, &unit, field, &have);
                    }
                    continue;
                }
                let want = right.get_safe(&unit);
                if have != want && have != recorded.get_safe(&unit) {
                    self.findings
                        .push(broken(None, unit, field, Some(want), have));
                }
            }
        }
    }

    /// What a transaction does to its creator's ledger, by the rules of
    /// `TxStateManager::update_ledger`. Two are possible for a spend to the agreement that
    /// collects the fees, and only the ledger tells which: Unyt pays off everything that is
    /// owed by itself, while a payment that a person makes is an ordinary spend without a
    /// fee, and leaves what is owed as it was. None, with a note, if it is not known.
    fn effects(&mut self, tx: &Transaction) -> Vec<Effect> {
        let Some(pays_fees) = pays_fees(tx, &self.book.definitions) else {
            self.notes.insert(format!(
                "the ledger after {}, because its global definition could not be read",
                describe(tx)
            ));
            return Vec::new();
        };
        let find = |id: &ActionHashB64| quoted(&tx.history, id);
        // The proposal that is given back is the creator's own: the one that the other
        // agent answered, or a rejected one.
        let answered_by = |answer: Option<&Transaction>| match answer.map(|tx| &tx.details) {
            Some(TransactionDetails::Proposal {
                previous_proposal, ..
            }) => previous_proposal.as_ref().map_or(Named::None, |id| {
                find(id).map_or(Named::Unreadable, Named::Is)
            }),
            Some(TransactionDetails::Commitment { proposal_hash, .. }) => {
                proposal_hash.as_ref().map_or(Named::None, |id| {
                    find(id).map_or(Named::Unreadable, Named::Is)
                })
            }
            _ => Named::Unreadable,
        };
        let (moves, given_back) = match &tx.details {
            TransactionDetails::Proposal {
                previous_proposal, ..
            } => {
                let answered = previous_proposal.as_ref();
                let own = answered.map_or(Named::None, |id| answered_by(find(id)));
                (Some(Moves::Proposed), own)
            }
            TransactionDetails::Commitment { proposal_hash, .. } => {
                let answered = proposal_hash.as_ref();
                let own = answered.map_or(Named::None, |id| answered_by(find(id)));
                (Some(Moves::Balance(Rule::Give)), own)
            }
            TransactionDetails::Accept { .. } => {
                let commitment = tx
                    .history
                    .iter()
                    .find(|tx| matches!(tx.details, TransactionDetails::Commitment { .. }));
                (Some(Moves::Balance(Rule::Accept)), answered_by(commitment))
            }
            TransactionDetails::Reject { rejected_hash, .. } => {
                (None, answered_by(find(&rejected(rejected_hash))))
            }
            TransactionDetails::Reclaim { reject, .. } => match &reject.hash {
                RejectHash::Commitment(_) => (Some(Moves::Balance(Rule::Return)), Named::None),
                RejectHash::Proposal(id) => {
                    let own = find(&id.clone().into());
                    (None, own.map_or(Named::Unreadable, Named::Is))
                }
            },
            TransactionDetails::Receipt { .. } => {
                (Some(Moves::Balance(Rule::Receive)), Named::None)
            }
            TransactionDetails::ParkedSpend { .. } => {
                (Some(Moves::Balance(Rule::GivePositive)), Named::None)
            }
            TransactionDetails::Parked { .. }
            | TransactionDetails::RAVE { .. }
            | TransactionDetails::GroupedParked { .. } => (None, Named::None),
        };
        let release = match given_back {
            Named::None => Release::Nothing,
            Named::Unreadable => Release::Unknown,
            Named::Is(proposal) => self.release(proposal, tx),
        };
        let mut effects = vec![Effect { moves, release }];
        if pays_fees {
            let collected = Effect {
                moves: Some(Moves::FeesPaid),
                release: Release::Nothing,
            };
            effects.insert(0, collected);
        }
        effects
    }

    /// The fee is priced by the definition that the proposal named, for whoever takes it
    /// back, as `Ledger::past_fee` does.
    fn release(&self, proposal: &Transaction, by: &Transaction) -> Release {
        let definitions = &self.book.definitions;
        let global = hctk_ledger::global_named(proposal);
        let global = global.and_then(|global| definitions.global.get(&global));
        let fee = global.and_then(|global| {
            fee::expected(
                &proposal.amount,
                global,
                &by.creator,
                &definitions.collectors,
            )
        });
        match fee {
            Some(Fee::Known(fee)) => Release::Of {
                amount: proposal.amount.clone(),
                fee,
            },
            _ => Release::Unknown,
        }
    }
}

enum Named<'a> {
    None,
    Unreadable,
    Is(&'a Transaction),
}

fn quoted<'a>(history: &'a [Transaction], id: &ActionHashB64) -> Option<&'a Transaction> {
    let here = history.iter().find(|tx| tx.id == *id);
    here.or_else(|| history.iter().find_map(|tx| quoted(&tx.history, id)))
}

fn rejected(hash: &RejectHash) -> ActionHashB64 {
    match hash {
        RejectHash::Proposal(id) | RejectHash::Commitment(id) => id.clone().into(),
    }
}

fn total<'a>(amounts: impl Iterator<Item = &'a UnitMap>) -> Option<UnitMap> {
    let mut sum: BTreeMap<String, ZFuel> = BTreeMap::new();
    for (unit, amount) in amounts.flat_map(|map| map.iter()) {
        let so_far = sum.entry(unit.clone()).or_insert_with(ZFuel::zero);
        *so_far = (*so_far + *amount).ok()?;
    }
    Some(UnitMap::load(sum))
}

/// The units in which two maps differ, with the amount in each.
fn differences<'a>(
    right: &'a UnitMap,
    stated: &'a UnitMap,
) -> impl Iterator<Item = (String, ZFuel, ZFuel)> + 'a {
    units_in([right, stated])
        .into_iter()
        .map(|unit| {
            let both = (right.get_safe(&unit), stated.get_safe(&unit));
            (unit, both.0, both.1)
        })
        .filter(|(_, right, stated)| right != stated)
}

fn wrong_amounts(tx: &Transaction, right: &UnitMap, stated: &UnitMap) -> Vec<Finding> {
    let wrong = differences(right, stated).map(|(unit, want, have)| Finding {
        kind: Kind::WrongAmount,
        transaction: Some(tx.id.to_string()),
        message: format!(
            "{} records an amount of {have} in unit {unit}, and the transactions and ledgers \
             around it agree on {want}",
            describe(tx)
        ),
        unit,
        field: "amount",
        expected: Some(want.to_string()),
        recorded: have.to_string(),
    });
    wrong.collect()
}

fn wrong_fees(tx: &Transaction, right: &UnitMap, stated: &UnitMap) -> Vec<Finding> {
    let wrong = differences(right, stated).map(|(unit, want, have)| Finding {
        kind: Kind::WrongFee,
        transaction: Some(tx.id.to_string()),
        message: format!(
            "{} records a fee of {have} in unit {unit}, and the global definition it names \
             charges {want}",
            describe(tx)
        ),
        unit,
        field: "fee",
        expected: Some(want.to_string()),
        recorded: have.to_string(),
    });
    wrong.collect()
}

impl Totals {
    fn fields(&self) -> [(&'static str, &UnitMap); 3] {
        [
            ("balance", &self.balance),
            ("fees_owed", &self.fees_owed),
            ("proposed_balance", &self.proposed),
        ]
    }

    /// `index` is the place in [`Totals::fields`].
    fn set(&mut self, index: usize, unit: &str, amount: ZFuel) {
        let field = [&mut self.balance, &mut self.fees_owed, &mut self.proposed]
            .into_iter()
            .nth(index)
            .expect("three fields");
        let kept = field.iter().map(|(unit, amount)| (unit.clone(), *amount));
        let mut kept: BTreeMap<String, ZFuel> = kept.collect();
        kept.insert(unit.to_owned(), amount);
        *field = UnitMap::load(kept);
    }
}

fn broken(
    tx: Option<&Transaction>,
    unit: String,
    field: &'static str,
    expected: Option<ZFuel>,
    recorded: ZFuel,
) -> Finding {
    let place = tx.map_or("the current ledger".to_owned(), describe);
    let should = expected.map_or("is out of range".to_owned(), |e| format!("gives {e}"));
    Finding {
        kind: Kind::BrokenBalance,
        transaction: tx.map(|tx| tx.id.to_string()),
        message: format!(
            "{place} records {recorded} in unit {unit} as `{field}`, and following on from the \
             ledger before it {should}"
        ),
        unit,
        field,
        expected: expected.map(|expected| expected.to_string()),
        recorded: recorded.to_string(),
    }
}

/// Only fixed words and a hash, so it is safe in any sentence.
fn describe(tx: &Transaction) -> String {
    format!("{} {}", type_name(&tx.tx_type), tx.id)
}

fn units_in<const N: usize>(maps: [&UnitMap; N]) -> BTreeSet<String> {
    maps.iter().flat_map(|map| map.get_unit_indexes()).collect()
}

/// Collects the units that a transaction may use. Returns whether all of the
/// definitions it relies on could be read.
fn units_named(
    tx: &Transaction,
    definitions: &Definitions,
    defined: &mut BTreeSet<String>,
) -> bool {
    let lanes = hctk_ledger::lanes_named(tx);
    let global = hctk_ledger::global_named(tx);
    if global.is_none() && lanes.is_empty() {
        // Not `all`, which would stop at the first that cannot be read.
        let mut readable = true;
        for earlier in &tx.history {
            readable &= units_named(earlier, definitions, defined);
        }
        return readable && !tx.history.is_empty();
    }
    let mut readable = true;
    if let Some(global) = global {
        match definitions.global.get(&global) {
            Some(global) => defined.extend(global.lane_def.service_units.get_unit_indexes()),
            None => readable = false,
        }
    }
    for lane in lanes {
        match definitions.lane.get(&lane) {
            Some(lane) => defined.extend(lane.service_units.get_unit_indexes()),
            None => readable = false,
        }
    }
    readable
}

fn totals(details: &TransactionDetails) -> Option<Totals> {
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
        } => Some(Totals {
            balance: new_balance.clone(),
            fees_owed: fees_owed.clone(),
            proposed: proposed_balance.clone(),
        }),
        TransactionDetails::Parked { .. }
        | TransactionDetails::RAVE { .. }
        | TransactionDetails::GroupedParked { .. } => None,
    }
}

/// Whether this transaction pays fees that were owed. `None` if the global definition,
/// which says where fees are paid, could not be read.
fn pays_fees(tx: &Transaction, definitions: &Definitions) -> Option<bool> {
    let TransactionDetails::ParkedSpend {
        ea_id,
        global_definition,
        ..
    } = &tx.details
    else {
        return Some(false);
    };
    let global = definitions.global.get(&global_definition.to_string())?;
    let terms = &global.system_rave_agreements.compute_transaction_fee;
    Some(*ea_id == terms.agreement)
}

fn negated(amounts: &UnitMap) -> Option<UnitMap> {
    let mut negated = BTreeMap::new();
    for (unit, amount) in amounts.iter() {
        negated.insert(unit.clone(), (ZFuel::zero() - *amount).ok()?);
    }
    Some(UnitMap::load(negated))
}

/// What a transaction does to its creator's ledger.
struct Effect {
    /// `None` moves neither balance by the amount.
    moves: Option<Moves>,
    release: Release,
}

enum Moves {
    /// What a proposal would give, and its fee, are set aside.
    Proposed,
    /// The amount and the fee move the balance, and the fee becomes owed.
    Balance(Rule),
    /// The amount pays off the fees that were owed.
    FeesPaid,
}

/// An own proposal that is over, so that what it set aside is given back.
enum Release {
    Nothing,
    Of { amount: UnitMap, fee: UnitMap },
    Unknown,
}

/// Where the ledger shows the amount, for telling the amount from the ledger.
enum Shown {
    Proposed,
    Given,
    GivenPositive,
    Both,
}

#[derive(Clone, Copy, Debug)]
enum Expected {
    NotChecked,
    /// `None` is out of range.
    Is(Option<ZFuel>),
}

impl Effect {
    fn shows(&self) -> Option<Shown> {
        match self.moves.as_ref()? {
            Moves::Proposed => Some(Shown::Proposed),
            Moves::Balance(Rule::Give) => Some(Shown::Given),
            Moves::Balance(Rule::GivePositive) => Some(Shown::GivenPositive),
            Moves::Balance(Rule::Accept) => Some(Shown::Both),
            Moves::Balance(Rule::Receive | Rule::Return) => None,
            Moves::FeesPaid => None,
        }
    }

    /// The three fields of [`Totals::fields`] in one unit.
    fn on(
        &self,
        from: &Totals,
        unit: &String,
        measured: bool,
        amount: &UnitMap,
        fee: &UnitMap,
    ) -> [Expected; 3] {
        let (amount, fee) = (amount.get_safe(unit), fee.get_safe(unit));
        let zero = ZFuel::zero();
        let moved = |rule: Rule, amount| {
            if measured {
                rule.measurement(amount)
            } else {
                rule.monetary(amount)
            }
        };
        let add = |a: Option<ZFuel>, b: Option<ZFuel>| (a? + b?).ok();
        let less = |a: Option<ZFuel>, b: ZFuel| (a? - b).ok();
        let mut balance = Some(from.balance.get_safe(unit));
        let mut owed = Some(from.fees_owed.get_safe(unit));
        let mut proposed = Some(from.proposed.get_safe(unit));
        if let Release::Of { amount, fee } = &self.release {
            // `Return` undoes `Give`, as a rejection undoes a proposal.
            proposed = add(proposed, moved(Rule::Return, amount.get_safe(unit)));
            proposed = add(proposed, Some(fee.get_safe(unit)));
        }
        match &self.moves {
            Some(Moves::Proposed) => {
                proposed = less(add(proposed, moved(Rule::Give, amount)), fee);
            }
            Some(Moves::Balance(rule)) => {
                let charged = if rule.charges() { fee } else { zero };
                balance = less(add(balance, moved(*rule, amount)), charged);
                owed = add(owed, Some(charged));
            }
            Some(Moves::FeesPaid) => owed = less(owed, amount),
            None => {}
        }
        let proposed = match self.release {
            Release::Unknown => Expected::NotChecked,
            _ => Expected::Is(proposed),
        };
        [Expected::Is(balance), Expected::Is(owed), proposed]
    }
}

#[derive(Clone, Copy)]
enum Rule {
    /// What is given leaves at once. What is received comes with the receipt.
    Give,
    /// A parked spend, whose amount is positive.
    GivePositive,
    /// Both directions at once.
    Accept,
    /// Only what is received.
    Receive,
    /// Gives back what was given.
    Return,
}

impl Rule {
    /// Whether the fee leaves the balance and becomes owed.
    fn charges(self) -> bool {
        matches!(self, Self::Give | Self::GivePositive | Self::Accept)
    }

    /// The change in the balance. `None` if it is out of range.
    fn monetary(self, amount: ZFuel) -> Option<ZFuel> {
        let zero = ZFuel::zero();
        match self {
            Self::Give => Some(amount.min(zero)),
            Self::GivePositive => (zero - amount.max(zero)).ok(),
            Self::Accept => Some(amount),
            Self::Receive => Some(amount.max(zero)),
            Self::Return => (zero - amount.min(zero)).ok(),
        }
    }

    /// Measurements add up whichever way they go.
    fn measurement(self, amount: ZFuel) -> Option<ZFuel> {
        let zero = ZFuel::zero();
        let size = if amount < zero {
            (zero - amount).ok()?
        } else {
            amount
        };
        match self {
            Self::Give | Self::GivePositive | Self::Accept => Some(size),
            Self::Receive => Some(amount.max(zero)),
            Self::Return => (zero - size).ok(),
        }
    }
}
