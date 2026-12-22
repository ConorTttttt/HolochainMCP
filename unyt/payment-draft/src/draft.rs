//! The operation.

use crate::link::{positive_number, Action, Link};
use async_trait::async_trait;
use hctk_ledger::{Origin, Source};
use hctk_ops::{Ctx, Effect, ErrorCode, OpMeta, Operation, Registry, ToolError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::time::Duration;

/// Adds `unyt.payment.draft`.
pub fn register(registry: &mut Registry, source: Source) -> Result<(), ToolError> {
    registry.register(Draft(source))
}

struct Draft(Source);

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Kind {
    /// The person who opens the link pays.
    Pay,
    /// The person who opens the link asks to be paid.
    Request,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct AmountIn {
    /// The unit's symbol, exactly as `unyt.units` lists it, such as `HF`
    unit: String,
    /// An exact decimal string above zero, such as `"25"` or `"12.50"`. Never a number.
    amount: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DraftIn {
    kind: Kind,
    /// The other agent's key, beginning `uhCAk`. Required for `pay`.
    to: Option<String>,
    /// One entry for each unit
    amounts: Vec<AmountIn>,
    /// Shown to the person in the form. Plain text of at most 200 characters.
    memo: Option<String>,
    /// The network's DNA hash. Only for a profile that does not fix one, which is a
    /// sandbox profile.
    network: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct AmountOut {
    unit: String,
    amount: String,
}

#[derive(Serialize, JsonSchema)]
struct DraftOut {
    source: Origin,
    /// Always `false`: only a person who opens the link and submits the form can move
    /// anything.
    moves_funds: bool,
    /// What a person must do next
    next_step: &'static str,
    summary: String,
    /// The app link. Give it to the person as it is.
    link: String,
    link_length: usize,
    kind: Kind,
    network: String,
    to: Option<String>,
    amounts: Vec<AmountOut>,
    memo: Option<String>,
    /// What was checked before the link was made
    checked: Vec<&'static str>,
    /// What only the app can check when it opens the link
    not_checked: Vec<&'static str>,
    /// This version does not estimate the fee. Unyt shows the fee on the form.
    fee_estimate: &'static str,
}

const MEMO_LENGTH: usize = 200;

#[async_trait]
impl Operation for Draft {
    type In = DraftIn;
    type Out = DraftOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "unyt.payment.draft",
            "Prepare a Unyt app link that opens the pay or request form filled in. Nothing is \
             sent: a person opens the link in Unyt, reads the form and submits it. Returns the \
             link and a summary.",
            Effect::Draft,
            Duration::from_secs(45),
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: DraftIn) -> Result<DraftOut, ToolError> {
        let profile = &cx.profile;
        let unyt = profile.unyt.as_ref().ok_or_else(|| {
            ToolError::new(
                ErrorCode::PolicyDenied,
                "this profile has no [unyt] section, so it cannot draft a link",
            )
        })?;
        let network = match (&unyt.dna_hash, &input.network) {
            (Some(_), Some(_)) => {
                return Err(ToolError::invalid_input(
                    "this profile fixes the network, so leave `network` out",
                ))
            }
            (Some(fixed), None) => fixed.clone(),
            (None, Some(given)) => given.clone(),
            (None, None) => {
                return Err(ToolError::invalid_input(
                    "this profile does not name a network, so give `network`",
                ))
            }
        };
        if profile.environment() != hctk_profile::Environment::Live
            && unyt.is_live_network(&network)
        {
            return Err(ToolError::new(
                ErrorCode::EnvironmentMismatch,
                format!(
                    "{} is the network of a live profile, and a {} profile cannot draft for it",
                    network,
                    profile.environment()
                ),
            ));
        }

        let denied = |message: String| ToolError::new(ErrorCode::PolicyDenied, message);
        let to = input.to.clone();
        if matches!(input.kind, Kind::Pay) && to.is_none() {
            return Err(ToolError::invalid_input("a payment needs `to`"));
        }
        let limits = &profile.limits;
        if let Some(to) = &to {
            if !limits.payees.is_empty() && !limits.payees.contains(to) {
                return Err(denied(format!(
                    "{to} is not in this profile's list of payees (limits.payees)"
                )));
            }
        }
        if let Some(memo) = &input.memo {
            if memo.chars().count() > MEMO_LENGTH {
                return Err(ToolError::invalid_input(format!(
                    "`memo` is longer than {MEMO_LENGTH} characters"
                )));
            }
        }
        if input.amounts.is_empty() {
            return Err(ToolError::invalid_input("give at least one amount"));
        }

        let units = self.0.units(cx).await?;
        let mut params = Vec::new();
        if let Some(to) = &to {
            params.push(("to".to_owned(), to.clone()));
        }
        let mut amounts = Vec::new();
        for AmountIn { unit, amount } in &input.amounts {
            if !positive_number(amount) {
                return Err(ToolError::invalid_input(format!(
                    "`{amount}` is not an exact decimal above zero"
                )));
            }
            let defined = units
                .iter()
                .find(|defined| defined.unit_symbol == *unit)
                .ok_or_else(|| {
                    ToolError::invalid_input(format!("this network has no unit `{unit}`"))
                        .with_hint("`unyt.units` lists them.")
                })?;
            // Rated and nameable units have no link form.
            if !matches!(
                defined.unit_type,
                hctk_ledger::engine::entries::UnytType::MonetaryUnit(_)
                    | hctk_ledger::engine::entries::UnytType::MeasurementUnit(_)
            ) {
                return Err(ToolError::invalid_input(format!(
                    "`{unit}` is not a monetary or measurement unit, so no link can name it"
                )));
            }
            let places = usize::from(u8::from(defined.unit_type.get_precision()));
            let fraction = amount.split_once('.').map_or(0, |(_, f)| f.len());
            if fraction > places {
                return Err(ToolError::invalid_input(format!(
                    "`{unit}` allows {places} decimal places, and `{amount}` has {fraction}"
                )));
            }
            if !limits.max_per_draft.is_empty() {
                let Some(most) = limits.max_per_draft.get(unit) else {
                    return Err(denied(format!(
                        "this profile sets limits.max_per_draft and does not list `{unit}`"
                    )));
                };
                if compare(amount, most) == Ordering::Greater {
                    return Err(denied(format!(
                        "{amount} {unit} is over this profile's limit of {most} {unit} a draft"
                    )));
                }
            }
            params.push(("amount".to_owned(), format!("{amount} {unit}")));
            amounts.push(AmountOut {
                unit: unit.clone(),
                amount: amount.clone(),
            });
        }
        if let Some(memo) = &input.memo {
            params.push(("memo".to_owned(), memo.clone()));
        }

        let action = match input.kind {
            Kind::Pay => Action::Pay,
            Kind::Request => Action::Request,
        };
        let link = Link::build(&unyt.link_base, &network, action, params)
            .map_err(|e| ToolError::invalid_input(format!("the draft is not a valid link: {e}")))?;
        let link = link.to_text();

        let list: Vec<String> = amounts
            .iter()
            .map(|a| format!("{} {}", a.amount, a.unit))
            .collect();
        let summary = match (&input.kind, &to) {
            (Kind::Pay, Some(to)) => format!("Pay {} to {to}", list.join(" and ")),
            (Kind::Request, Some(to)) => format!("Request {} from {to}", list.join(" and ")),
            _ => format!("Request {}", list.join(" and ")),
        };
        Ok(DraftOut {
            source: (&self.0).into(),
            moves_funds: false,
            next_step: "Open the link in Unyt, read the filled-in form, and submit it there",
            summary,
            link_length: link.chars().count(),
            link,
            kind: input.kind,
            network,
            to,
            amounts,
            memo: input.memo,
            checked: vec![
                "link form, including the 2000 character limit",
                "environment's link target",
                "network is not a live network, unless the profile is live",
                "payee against limits.payees",
                "amounts against limits.max_per_draft, exactly",
                "each unit exists, has a link form and allows the decimal places",
            ],
            not_checked: vec![
                "that the person has joined this network in the app",
                "the price table, and the person's balance or credit",
                "the fee, which Unyt shows on the form",
            ],
            fee_estimate: "not_estimated",
        })
    }
}

/// Compares two decimal strings exactly.
fn compare(a: &str, b: &str) -> Ordering {
    let split = |s: &'_ str| {
        let (whole, fraction) = s.split_once('.').unwrap_or((s, ""));
        (
            whole.trim_start_matches('0').to_owned(),
            fraction.to_owned(),
        )
    };
    let ((wa, mut fa), (wb, mut fb)) = (split(a), split(b));
    let width = fa.len().max(fb.len());
    fa.extend(std::iter::repeat_n('0', width - fa.len()));
    fb.extend(std::iter::repeat_n('0', width - fb.len()));
    wa.len()
        .cmp(&wb.len())
        .then_with(|| wa.cmp(&wb))
        .then_with(|| fa.cmp(&fb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_compare_exactly() {
        for (a, b, expected) in [
            ("50", "50.0", Ordering::Equal),
            ("50.000001", "50", Ordering::Greater),
            ("9", "10", Ordering::Less),
            ("0.5", "0.25", Ordering::Greater),
            ("007", "7", Ordering::Equal),
            (
                "12345678901234567890.1",
                "12345678901234567890.10",
                Ordering::Equal,
            ),
        ] {
            assert_eq!(compare(a, b), expected, "{a} {b}");
        }
    }
}
