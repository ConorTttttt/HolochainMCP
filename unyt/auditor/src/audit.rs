//! The checks. Pure functions over a [`Book`], so a recording and a live account go
//! through the same code.

use crate::fee::{self, Fee};
use hctk_ledger::engine::entries::{RejectHash, UnytType};
use hctk_ledger::engine::{CarryForwardUnits, Transaction, TransactionDetails, UnitMap};
use hctk_ledger::{type_name, Book, Definitions, ZFuel};
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The fee is not what the named global definition charges.
    WrongFee,
    /// A ledger does not follow from the one before it.
    BrokenBalance,
    /// A unit is not defined where the transaction says it is.
    UnknownUnit,
}

#[derive(Debug, PartialEq, Eq, Serialize, JsonSchema)]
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

#[derive(Debug, Default, Serialize, JsonSchema)]
pub struct Report {
    /// Everything that does not agree. Empty if nothing was found.
    pub findings: Vec<Finding>,
    pub transactions_checked: usize,
    /// Whether the audit reached the start of the chain.
    pub complete: bool,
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

impl Totals {
    fn empty() -> Self {
        Self {
            balance: UnitMap::new(),
            fees_owed: UnitMap::new(),
            proposed: UnitMap::new(),
        }
    }
}

pub fn audit(book: &Book) -> Report {
    let mut audit = Audit {
        book,
        report: Report {
            complete: book.complete,
            ..Report::default()
        },
        notes: BTreeSet::new(),
    };
    audit.run();
    let mut report = audit.report;
    report.not_checked = audit.notes.into_iter().collect();
    report
}

struct Audit<'a> {
    book: &'a Book,
    report: Report,
    notes: BTreeSet<String>,
}

impl Audit<'_> {
    fn run(&mut self) {
        let mut oldest_first: Vec<&Transaction> = self
            .book
            .history
            .iter()
            .rev()
            .filter(|tx| tx.creator == self.book.agent)
            .collect();
        // Stable, so transactions with the same time keep the chain's order.
        oldest_first.sort_by_key(|tx| tx.timestamp);

        let mut before = None;
        for tx in oldest_first {
            self.report.transactions_checked += 1;
            self.check_units(tx);
            let expected_fee = self.check_fee(tx);
            let Some(after) = totals(&tx.details) else {
                continue;
            };
            match &before {
                Some(before) => self.check_step(before, tx, &after, expected_fee.as_ref()),
                None => self.check_opening(tx, &after, expected_fee.as_ref()),
            }
            before = Some(after);
        }
        self.check_current(before);
        if self.book.ledger.carry_forward_units != CarryForwardUnits::new() {
            let note = "`carry_forward_units`, which are listed and not summed";
            self.notes.insert(note.to_owned());
        }
        if !self.book.complete {
            self.notes.insert(format!(
                "transactions older than the newest {}",
                self.book.history.len()
            ));
        }
    }

    /// Every unit must come from a definition that the transaction names. One that
    /// names none, such as a receipt, uses those of the transactions before it.
    fn check_units(&mut self, tx: &Transaction) {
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
        let Some(after) = totals(&tx.details) else {
            return;
        };
        for (field, amounts) in after.fields() {
            for (unit, amount) in amounts.iter() {
                if definitions.unit(unit).is_none() && seen.insert(unit.clone()) {
                    self.unknown_unit(Some(tx), unit, field, amount);
                }
            }
        }
    }

    fn unknown_unit(
        &mut self,
        tx: Option<&Transaction>,
        unit: &str,
        field: &'static str,
        amount: &ZFuel,
    ) {
        let place = tx.map_or("the current ledger".to_owned(), describe);
        self.report.findings.push(Finding {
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

    /// Returns the fee that should have been charged, if that is known.
    fn check_fee(&mut self, tx: &Transaction) -> Option<UnitMap> {
        let definitions = &self.book.definitions;
        let expected = match charged_on(tx) {
            Charged::Never => UnitMap::new(),
            Charged::On { amount, global } => {
                let Some(definition) = definitions.global.get(&global) else {
                    self.notes.insert(format!(
                        "the fee of {}, because its global definition could not be read",
                        tx.id
                    ));
                    return None;
                };
                let fee = if pays_fees(tx, definitions) == Some(true) {
                    // No fee on paying fees.
                    Some(Fee::Known(UnitMap::new()))
                } else {
                    amount.and_then(|amount| {
                        fee::expected(&amount, definition, &tx.creator, &definitions.collectors)
                    })
                };
                match fee {
                    Some(Fee::Known(fee)) => fee,
                    Some(Fee::UnlessCollector(fee)) if same(&fee, &tx.fee) => fee,
                    Some(Fee::UnlessCollector(_)) if tx.fee.is_empty() => {
                        self.notes.insert(format!(
                            "why {} has no fee: whoever collects the fees pays none, and that \
                             agreement could not be read",
                            tx.id
                        ));
                        return None;
                    }
                    Some(Fee::UnlessCollector(fee)) => fee,
                    None => {
                        self.notes.insert(format!(
                            "the fee of {}, because its amount is out of range",
                            tx.id
                        ));
                        return None;
                    }
                }
            }
        };
        for unit in units_in([&expected, &tx.fee]) {
            let (want, have) = (expected.get_safe(&unit), tx.fee.get_safe(&unit));
            if want != have {
                self.report.findings.push(Finding {
                    kind: Kind::WrongFee,
                    transaction: Some(tx.id.to_string()),
                    message: format!(
                        "{} records a fee of {have} in unit {unit}, and the global definition it \
                         names charges {want}",
                        describe(tx)
                    ),
                    unit,
                    field: "fee",
                    expected: Some(want.to_string()),
                    recorded: have.to_string(),
                });
            }
        }
        Some(expected)
    }

    /// The oldest ledger. An account that moved from an earlier network opens with a
    /// balance, and the history does not hold the record that says so.
    fn check_opening(&mut self, tx: &Transaction, after: &Totals, fee: Option<&UnitMap>) {
        if !self.book.complete {
            return;
        }
        let wrong = self.mismatches(&Totals::empty(), tx, after, fee);
        if !wrong.is_empty() {
            self.notes.insert(format!(
                "the opening balance: {} does not start from an empty ledger, as when an account \
                 moves from an earlier network",
                describe(tx)
            ));
        }
    }

    fn check_step(
        &mut self,
        before: &Totals,
        tx: &Transaction,
        after: &Totals,
        fee: Option<&UnitMap>,
    ) {
        let wrong = self.mismatches(before, tx, after, fee);
        self.report.findings.extend(wrong);
    }

    /// Compares a ledger with what the transaction should have made of the one before.
    /// A wrong fee is reported once, as that, if the ledger agrees with either fee.
    fn mismatches(
        &mut self,
        before: &Totals,
        tx: &Transaction,
        after: &Totals,
        fee: Option<&UnitMap>,
    ) -> Vec<Finding> {
        let recorded = self.compare(before, tx, after, &tx.fee);
        match fee {
            Some(fee) if !recorded.is_empty() && !same(fee, &tx.fee) => {
                let recomputed = self.compare(before, tx, after, fee);
                if recomputed.len() < recorded.len() {
                    recomputed
                } else {
                    recorded
                }
            }
            _ => recorded,
        }
    }

    fn compare(
        &mut self,
        before: &Totals,
        tx: &Transaction,
        after: &Totals,
        fee: &UnitMap,
    ) -> Vec<Finding> {
        let mut findings = Vec::new();
        let Some(pays_fees) = pays_fees(tx, &self.book.definitions) else {
            self.notes.insert(format!(
                "the ledger after {}, because its global definition could not be read",
                describe(tx)
            ));
            return Vec::new();
        };
        let effect = effect(tx, pays_fees);
        let proposed_known = effect.proposed;
        if !proposed_known {
            self.notes
                .insert(format!("`proposed_balance` after {}", describe(tx)));
        }
        let units = units_in([
            &before.balance,
            &after.balance,
            &before.fees_owed,
            &after.fees_owed,
            &before.proposed,
            &after.proposed,
            &tx.amount,
            fee,
        ]);
        for unit in units {
            // Reported already, as an unknown unit.
            let Some(definition) = self.book.definitions.unit(&unit) else {
                continue;
            };
            let moved = match (&definition.unit_type, &effect.balance) {
                (UnytType::MonetaryUnit(_), Some(rule)) => rule.monetary(tx.amount.get_safe(&unit)),
                (UnytType::MeasurementUnit(_), Some(rule)) => {
                    rule.measurement(tx.amount.get_safe(&unit))
                }
                (_, None) => Some(ZFuel::zero()),
                (UnytType::RatedUnit(_) | UnytType::NameableUnit(_), Some(_)) => {
                    let note = format!("balances of unit {unit}, whose amounts are not summed");
                    self.notes.insert(note);
                    continue;
                }
            };
            let charged = if effect.charges {
                fee.get_safe(&unit)
            } else {
                ZFuel::zero()
            };
            let balance = moved
                .and_then(|moved| (before.balance.get_safe(&unit) + moved).ok())
                .and_then(|balance| (balance - charged).ok());
            let owed = if effect.pays_fees {
                (before.fees_owed.get_safe(&unit) - tx.amount.get_safe(&unit)).ok()
            } else {
                (before.fees_owed.get_safe(&unit) + charged).ok()
            };
            let proposed = proposed_known.then(|| before.proposed.get_safe(&unit));
            // The outer `None` is not checked. The inner one is out of range.
            let expected = [Some(balance), Some(owed), proposed.map(Some)];
            for ((field, recorded), expected) in after.fields().into_iter().zip(expected) {
                let recorded = recorded.get_safe(&unit);
                if let Some(expected) = expected.filter(|e| *e != Some(recorded)) {
                    findings.push(broken(Some(tx), unit.clone(), field, expected, recorded));
                }
            }
        }
        findings
    }

    /// The current ledger is the one that the newest transaction left.
    fn check_current(&mut self, newest: Option<Totals>) {
        let ledger = &self.book.ledger;
        let current = Totals {
            balance: ledger.balance.clone(),
            fees_owed: ledger.fees_owed.clone(),
            proposed: ledger.proposed_balance.clone(),
        };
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
        for ((field, expected), (_, recorded)) in newest.fields().iter().zip(current.fields()) {
            for unit in units_in([*expected, recorded]) {
                if self.book.definitions.unit(&unit).is_none() {
                    // Reported with the transaction, unless only the ledger has it.
                    if expected.get(&unit).is_none() {
                        let amount = recorded.get_safe(&unit);
                        self.unknown_unit(None, &unit, field, &amount);
                    }
                    continue;
                }
                let (want, have) = (expected.get_safe(&unit), recorded.get_safe(&unit));
                if want != have {
                    let finding = broken(None, unit, field, Some(want), have);
                    self.report.findings.push(finding);
                }
            }
        }
    }
}

impl Totals {
    fn fields(&self) -> [(&'static str, &UnitMap); 3] {
        [
            ("balance", &self.balance),
            ("fees_owed", &self.fees_owed),
            ("proposed_balance", &self.proposed),
        ]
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

fn same(a: &UnitMap, b: &UnitMap) -> bool {
    units_in([a, b])
        .iter()
        .all(|unit| a.get_safe(unit) == b.get_safe(unit))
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
        | TransactionDetails::Receipt { ledger, .. } => Some(Totals {
            balance: ledger.balance.clone(),
            fees_owed: ledger.fees_owed.clone(),
            proposed: ledger.proposed_balance.clone(),
        }),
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

enum Charged {
    Never,
    /// `amount` has the sign that the fee rule expects: negative is given. It is
    /// `None` if it is out of range.
    On {
        amount: Option<UnitMap>,
        global: String,
    },
}

fn charged_on(tx: &Transaction) -> Charged {
    let amount = match &tx.details {
        TransactionDetails::Proposal { .. }
        | TransactionDetails::Commitment { .. }
        | TransactionDetails::Accept { .. } => Some(tx.amount.clone()),
        TransactionDetails::ParkedSpend { .. } => negated(&tx.amount),
        _ => return Charged::Never,
    };
    match hctk_ledger::global_named(tx) {
        Some(global) => Charged::On { amount, global },
        None => Charged::Never,
    }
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
    /// `None` leaves the balance alone.
    balance: Option<Rule>,
    /// Whether the fee leaves the balance and becomes owed.
    charges: bool,
    /// Whether the amount pays fees that were owed.
    pays_fees: bool,
    /// Whether the proposed balance is sure to stay as it was. Working out the others
    /// needs the proposals that came before, on both sides.
    proposed: bool,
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

/// The rules of `Ledger::coordinate_update_ledger` in `rave_engine` 0.16.0.
fn effect(tx: &Transaction, pays_fees: bool) -> Effect {
    let mut effect = Effect {
        balance: None,
        charges: false,
        pays_fees: false,
        proposed: true,
    };
    let is_proposal = |tx: &Transaction| matches!(tx.details, TransactionDetails::Proposal { .. });
    match &tx.details {
        TransactionDetails::Proposal { .. } | TransactionDetails::Reject { .. } => {
            effect.proposed = false;
        }
        TransactionDetails::Commitment { proposal_hash, .. } => {
            effect.balance = Some(Rule::Give);
            effect.charges = true;
            effect.proposed = proposal_hash.is_none();
        }
        TransactionDetails::Accept { .. } => {
            effect.balance = Some(Rule::Accept);
            effect.charges = true;
            effect.proposed = !tx.history.iter().any(is_proposal);
        }
        TransactionDetails::Receipt { .. } => effect.balance = Some(Rule::Receive),
        TransactionDetails::Reclaim { reject, .. } => {
            if matches!(reject.hash, RejectHash::Commitment(_)) {
                effect.balance = Some(Rule::Return);
            } else {
                effect.proposed = false;
            }
        }
        TransactionDetails::ParkedSpend { .. } if pays_fees => effect.pays_fees = true,
        TransactionDetails::ParkedSpend { .. } => {
            effect.balance = Some(Rule::GivePositive);
            effect.charges = true;
        }
        TransactionDetails::Parked { .. }
        | TransactionDetails::RAVE { .. }
        | TransactionDetails::GroupedParked { .. } => {}
    }
    effect
}
