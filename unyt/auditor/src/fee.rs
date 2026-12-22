//! The fee rule.
//!
//! Ported from `Ledger::calculate_fee` in Unyt's `rave_engine` 0.16.0, which does not
//! export it. Copyright (c) 2024-2026 Unyt Accounting Software, LTD, under the MIT
//! licence in `LICENSE-rave_engine`.

use hctk_ledger::engine::entries::GlobalDefinition;
use hctk_ledger::engine::UnitMap;
use hctk_ledger::ZFuel;
use holo_hash::AgentPubKeyB64;
use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Fee {
    Known(UnitMap),
    /// This is right unless the spender collects the fees, which could not be read.
    UnlessCollector(UnitMap),
}

/// The fee on `amount`, where negative is given. `None` if it is out of range.
///
/// `collectors` is [`hctk_ledger::Definitions::collectors`].
pub(crate) fn expected(
    amount: &UnitMap,
    definition: &GlobalDefinition,
    spender: &AgentPubKeyB64,
    collectors: &BTreeMap<String, Option<AgentPubKeyB64>>,
) -> Option<Fee> {
    let recovery = definition.unit_recovery.as_ref();
    if recovery.is_some_and(|recovery| recovery.agent == *spender) {
        return Some(Fee::Known(UnitMap::new()));
    }
    let terms = &definition.system_rave_agreements.compute_transaction_fee;
    let mut fees = BTreeMap::new();
    for unit in &terms.unit_fees {
        let index = unit.index_key();
        let spent = (ZFuel::zero() - amount.get_safe(&index)).ok()?;
        if spent <= ZFuel::zero() || unit.exempts(spender) {
            continue;
        }
        // Rounds away from zero, so a tiny payment still has a fee.
        let mut fee = (spent * unit.spender_pay_percent).ok()?;
        if let Some(cap) = unit.fee_cap {
            fee = fee.min(cap);
        }
        if fee != ZFuel::zero() {
            fees.insert(index, fee);
        }
    }
    let charged = UnitMap::load(fees);
    if charged.is_empty() {
        return Some(Fee::Known(charged));
    }
    Some(match collectors.get(&terms.agreement.to_string()) {
        None => Fee::UnlessCollector(charged),
        // A collector would pay the fee to itself.
        Some(Some(collector)) if collector == spender => Fee::Known(UnitMap::new()),
        Some(_) => Fee::Known(charged),
    })
}
