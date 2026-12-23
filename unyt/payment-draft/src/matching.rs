//! `unyt.draft_match`: what in the history has the terms of a draft.
//!
//! A link carries nothing that comes back on the transaction, and a person can change
//! every field before submitting. Two payments of the same amount to the same agent look
//! the same. So this lists every transaction that fits, and never says that one of them is
//! the draft, or that anything was paid.

use crate::draft::hash;
use crate::link::{self, Action, Link};
use async_trait::async_trait;
use hctk_ledger::engine::entries::UnytType;
use hctk_ledger::engine::{Transaction, TransactionDetails};
use hctk_ledger::{Origin, Source, TransactionOut, ZFuel};
use hctk_ops::{Ctx, Effect, ErrorCode, OpMeta, Operation, ToolError};
use holochain_zome_types::prelude::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Duration;

const PAGE: u32 = 100;
const MEANS: &str = "Each candidate has the terms of the draft. That does not show that it came \
                     from the draft, or that anything was paid: read each one with `unyt.explain`";

pub struct Match(pub Source);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MatchIn {
    /// The link that `unyt.payment.draft` returned
    link: String,
    /// Look only at transactions from this time on, such as the draft's `drafted_at`.
    /// Without it, the whole history is searched.
    since: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct MatchOut {
    source: Origin,
    agent: String,
    action: &'static str,
    since: Option<String>,
    transactions_searched: usize,
    /// Every transaction that fits, newest first. None of them is known to be the draft.
    candidates: Vec<Candidate>,
    /// What a candidate does and does not mean
    meaning: &'static str,
    /// What the link says that was not compared, or could not be found
    not_checked: Vec<&'static str>,
}

#[derive(Serialize, JsonSchema)]
struct Candidate {
    transaction: TransactionOut,
    /// Whether the note is the draft's memo. A person can change it, so a candidate stays
    /// one without it. Absent if the draft has no memo.
    #[serde(skip_serializing_if = "Option::is_none")]
    same_memo: Option<bool>,
}

#[async_trait]
impl Operation for Match {
    type In = MatchIn;
    type Out = MatchOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "unyt.draft_match",
            "Search this agent's Unyt history for transactions with the terms of a draft link. \
             Returns every candidate. It cannot tell which one, if any, came from the draft, and \
             it never says that a draft was paid.",
            Effect::ReadNetwork,
            Duration::from_secs(120),
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: MatchIn) -> Result<MatchOut, ToolError> {
        let link = link::parse(&input.link).map_err(|e| ToolError::invalid_input(e.to_string()))?;
        if link.action == Action::View {
            return Err(ToolError::invalid_input(
                "a view link submits nothing, so no transaction can match it",
            ));
        }
        let since = match &input.since {
            None => None,
            Some(text) => Some(text.parse::<Timestamp>().map_err(|_| {
                ToolError::invalid_input(
                    "`since` must be a time such as 2026-01-31T12:00:00Z, as `drafted_at` is",
                )
            })?),
        };
        if let Some(own) = self.0.network(cx)? {
            if own.to_string() != link.network {
                return Err(ToolError::new(
                    ErrorCode::EnvironmentMismatch,
                    format!(
                        "the credentials are for the network {own}, and the link names {}",
                        link.network
                    ),
                ));
            }
        }
        let agent = self.0.agent(cx)?.to_string();
        let mut not_checked = vec![
            "payments to this agent that it has not accepted yet, which are not in its history",
        ];
        let terms = self.terms(cx, &link, &agent, &mut not_checked).await?;

        let mut seen = HashSet::new();
        let mut searched = 0;
        let mut found: Vec<Transaction> = Vec::new();
        let mut before = None;
        loop {
            let page = self.0.history(cx, before, PAGE).await?;
            let mut newer = page.items.is_empty();
            for tx in page.items {
                let mut chain = vec![tx];
                while let Some(tx) = chain.pop() {
                    // What a transaction quotes includes what other agents wrote.
                    chain.extend(tx.history.iter().cloned());
                    if since.is_some_and(|since| tx.timestamp < since) {
                        continue;
                    }
                    newer = true;
                    if !seen.insert(tx.id.clone()) {
                        continue;
                    }
                    searched += 1;
                    if terms.fit(&tx) {
                        found.push(tx);
                    }
                }
            }
            let low = page.low_boundary;
            if page.end_of_chain || !newer || before.is_some_and(|before| low >= before) {
                break;
            }
            before = Some(low);
        }
        found.sort_by_key(|tx| std::cmp::Reverse(tx.timestamp));
        let memo = link.param("memo");
        let candidates = found.iter().map(|tx| {
            let transaction = TransactionOut::from(tx);
            let note = transaction.untrusted_note.clone().unwrap_or_default();
            Candidate {
                same_memo: memo.map(|memo| memo == note),
                transaction,
            }
        });
        Ok(MatchOut {
            source: (&self.0).into(),
            agent,
            action: link.action.name(),
            since: since.map(|since| since.to_string()),
            transactions_searched: searched,
            candidates: candidates.collect(),
            meaning: MEANS,
            not_checked,
        })
    }
}

/// An amount for each unit, as the one who opens the link would sign it. `None` if the link
/// gives a price, which the app turns into an amount.
type Side = BTreeMap<String, Option<ZFuel>>;

struct Terms {
    action: Action,
    /// Who opened the link. `None` if that can be any agent but `to`.
    opener: Option<String>,
    to: Option<String>,
    amounts: Side,
    /// Whether the form lets the person add what the link does not name.
    open_ended: bool,
    /// By index, the units that add up whichever way they go.
    measured: BTreeSet<String>,
    /// Every known version of the agreement.
    agreements: BTreeSet<String>,
    role: Option<String>,
}

impl Match {
    async fn terms(
        &self,
        cx: &Ctx,
        link: &Link,
        agent: &str,
        not_checked: &mut Vec<&'static str>,
    ) -> Result<Terms, ToolError> {
        let units = self.0.units(cx).await?;
        // As the app does: exactly, or else the only one that differs in case alone.
        let index = |symbol: &str| {
            let exact = units.iter().find(|unit| unit.unit_symbol == symbol);
            let folded = || {
                let same = |unit: &&_| same_but_for_case(unit, symbol);
                let mut found = units.iter().filter(same);
                found.next().filter(|_| found.next().is_none())
            };
            let found = exact.or_else(folded);
            found.map(|unit| unit.index.to_string()).ok_or_else(|| {
                ToolError::invalid_input(format!("this network has no unit `{symbol}`"))
            })
        };
        let mut amounts = Side::new();
        let mut add = |names: [&str; 2], gives: bool| -> Result<bool, ToolError> {
            for amount in link.all(names[0]) {
                let (number, symbol) = amount.split_once(' ').expect("the parser checked it");
                let number: ZFuel = number.parse().map_err(|_| {
                    ToolError::invalid_input(format!("`{number}` is out of range for Unyt"))
                })?;
                let number = if gives {
                    (ZFuel::zero() - number).ok()
                } else {
                    Some(number)
                };
                amounts.insert(index(symbol)?, number);
            }
            if let Some(symbol) = link.param(names[1]) {
                amounts.insert(index(symbol)?, None);
            }
            Ok(link.all(names[0]).is_empty() && link.param(names[1]).is_none())
        };
        let empty = match link.action {
            Action::Trade => {
                let gives = add(["give", "give_unit"], true)?;
                let gets = add(["get", "get_unit"], false)?;
                gives || gets
            }
            action => add(["amount", "unit"], action == Action::Pay)?,
        };
        if amounts.values().any(Option::is_none) {
            not_checked.push("the amount, because the link gives a price and not an amount");
        }
        let mut agreements = BTreeSet::new();
        if let Some(id) = link.param("agreement") {
            agreements.insert(id.to_owned());
            not_checked.push("the agreement's inputs, which a person can change");
            // The form opens on the newest version, so that is what was submitted to.
            if let Source::Recording(_) = &self.0 {
                not_checked
                    .push("other versions of the agreement, which a recording does not hold");
            } else {
                let found = self.0.agreement(cx, &hash("agreement", id)?).await?;
                agreements.extend(found.versions.iter().map(|version| version.id.to_string()));
            }
        }
        if link.action == Action::AgreementRequest && !amounts.is_empty() {
            not_checked.push("the amount, which a request to an agreement keeps in its inputs");
        }
        let to = link.param("to").map(str::to_owned);
        Ok(Terms {
            action: link.action,
            // A link that asks for a payment to this agent was made for somebody else.
            opener: (to.as_deref() != Some(agent)).then(|| agent.to_owned()),
            to,
            amounts,
            open_ended: empty,
            measured: units
                .iter()
                .filter(|unit| matches!(unit.unit_type, UnytType::MeasurementUnit(_)))
                .map(|unit| unit.index.to_string())
                .collect(),
            agreements,
            role: link.param("role").map(str::to_owned),
        })
    }
}

fn same_but_for_case(unit: &hctk_ledger::engine::entries::UnitDefinitionExt, symbol: &str) -> bool {
    unit.unit_symbol.to_lowercase() == symbol.to_lowercase()
}

impl Terms {
    fn fit(&self, tx: &Transaction) -> bool {
        // A new one, and not an answer to somebody else's.
        let kind = match (&tx.details, self.action) {
            (TransactionDetails::Commitment { proposal_hash, .. }, Action::Pay) => {
                proposal_hash.is_none()
            }
            (
                TransactionDetails::Proposal {
                    previous_proposal, ..
                },
                Action::Request | Action::Trade,
            ) => previous_proposal.is_none(),
            (
                TransactionDetails::ParkedSpend {
                    ea_id, ct_role_id, ..
                },
                Action::AgreementPay,
            )
            | (
                TransactionDetails::Parked {
                    ea_id, ct_role_id, ..
                },
                Action::AgreementRequest,
            ) => {
                self.agreements.contains(&ea_id.to_string())
                    && self.role.as_ref() == Some(ct_role_id)
            }
            _ => false,
        };
        let creator = tx.creator.to_string();
        let opener = match &self.opener {
            Some(opener) => *opener == creator,
            None => self.to.as_ref() != Some(&creator),
        };
        let to = self.to.as_ref().is_none_or(|to| {
            let mut others = tx.counterparty.iter();
            others.any(|other| other.to_string() == *to)
        });
        kind && opener && to && (self.asks_only() || self.same_amounts(tx))
    }

    /// A request to an agreement keeps its amounts in its inputs, and not on the link.
    fn asks_only(&self) -> bool {
        self.action == Action::AgreementRequest
    }

    fn same_amounts(&self, tx: &Transaction) -> bool {
        let zero = ZFuel::zero();
        let size = |amount: ZFuel| {
            if amount < zero {
                (zero - amount).unwrap_or(amount)
            } else {
                amount
            }
        };
        let named = self.amounts.iter().all(|(unit, amount)| {
            let recorded = tx.amount.get_safe(unit);
            match amount {
                Some(amount) if self.measured.contains(unit) => size(recorded) == size(*amount),
                Some(amount) => recorded == *amount,
                None => recorded != zero,
            }
        });
        let others = tx
            .amount
            .iter()
            .any(|(unit, amount)| *amount != zero && !self.amounts.contains_key(unit));
        named && (self.open_ended || !others)
    }
}
