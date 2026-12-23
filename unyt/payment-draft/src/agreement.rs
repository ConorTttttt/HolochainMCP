//! Whether an app link may name an agreement, a role and these inputs. The rules are those
//! that Unyt's app applies when it opens such a link (`services/deep-link-agreement.ts`,
//! `utils/agreement-folders.ts` and `utils/agreement-inputs.ts`), so that a draft is
//! refused here, with the reason, and not when a person opens it.

use crate::link::Action;
use hctk_ledger::engine::entries::{
    CodeTemplateExt, EARole, Instruction, PossibleParkedLinks, RoleQualification, SmartAgreementExt,
};
use hctk_ledger::engine::{PermissionSpace, TagFilter};
use hctk_ledger::Agreement;
use holo_hash::AgentPubKeyB64;
use serde_json::{Map, Value};

/// The tag of the agreements that Unyt ships as examples.
const EXAMPLE: &str = "example";
const RETURN_ADDRESS: &str = "return_address";
const RECEIVER: &str = "receiver";

/// What a link would say about the agreement.
pub struct Asked<'a> {
    pub action: Action,
    pub role: &'a str,
    pub has_amount: bool,
    pub inputs: &'a Map<String, Value>,
    /// Who will open the link.
    pub agent: &'a AgentPubKeyB64,
}

/// `Err` is the reason, for a person to read.
pub fn check(agreement: &Agreement, asked: &Asked) -> Result<(), String> {
    public(agreement)?;
    if agreement.has_run {
        return Err("this agreement runs only once, and it already ran".to_owned());
    }
    let newest = agreement.newest();
    let role = role(newest, &agreement.template, asked)?;
    let provided: Vec<&str> = newest
        .input_rules
        .0
        .iter()
        .filter(|rule| match &rule.instruction {
            Instruction::ProvidedBy(by) => by.0 == role.ct_role_id,
            _ => false,
        })
        .map(|rule| rule.name.as_str())
        .collect();
    let allocations = format!("{}_allocations", role.ct_role_id);
    let invoice = format!("{allocations}_invoice");
    if asked.action == Action::AgreementRequest
        && asked.has_amount
        && !provided.contains(&invoice.as_str())
    {
        return Err(format!(
            "the role `{}` cannot name an amount in a request: the agreement has no input `{invoice}`",
            role.ct_role_id
        ));
    }
    for (name, value) in asked.inputs {
        if name == RETURN_ADDRESS {
            return Err(format!(
                "a link cannot fill `{RETURN_ADDRESS}`: where a failed agreement pays back to \
                 is the payer's own choice"
            ));
        }
        let amounts = *name == allocations || name.contains("_allocations_invoice");
        if amounts || !provided.contains(&name.as_str()) {
            return Err(format!(
                "`{name}` is not an input that the role `{}` fills in",
                role.ct_role_id
            ));
        }
        if name == RECEIVER {
            // The link's own parser checks that it is an agent key.
            continue;
        }
        let expected = input_type(&agreement.template, name);
        if !fits(value, &expected) {
            return Err(format!(
                "the input `{name}` must be of the type `{expected}`"
            ));
        }
    }
    Ok(())
}

/// Lane or Global permissions on any version mark a lane or system agreement, whatever its
/// tags say: an editor's later version can drop them.
fn public(agreement: &Agreement) -> Result<(), String> {
    let refuse = |kind: &str| {
        Err(format!(
            "a link can name only a public agreement, and this is {kind} agreement"
        ))
    };
    for version in &agreement.versions {
        match version.permissions {
            PermissionSpace::Lane(_) => return refuse("a lane"),
            PermissionSpace::Global(_) => return refuse("a system"),
            PermissionSpace::Default => {}
        }
    }
    for tag in &agreement.newest().tags {
        match tag {
            TagFilter::Lane(_) => return refuse("a lane"),
            TagFilter::System(_) => return refuse("a system"),
            TagFilter::Public(tag) if tag == EXAMPLE => return refuse("an example"),
            TagFilter::Public(_) => {}
        }
    }
    Ok(())
}

fn role<'a>(
    newest: &'a SmartAgreementExt,
    template: &CodeTemplateExt,
    asked: &Asked,
) -> Result<&'a EARole, String> {
    let name = asked.role;
    if name == "executor" {
        return Err("a link never names the role `executor`".to_owned());
    }
    let found = newest.roles.iter().find(|role| role.ct_role_id == name);
    let role = found.ok_or_else(|| {
        let known: Vec<&str> = newest.roles.iter().map(|r| r.ct_role_id.as_str()).collect();
        format!(
            "the agreement has no role `{name}`. It has: {}",
            known.join(", ")
        )
    })?;
    let roles = template.agreement_definition_input.get_expected_roles();
    let kind = roles
        .into_iter()
        .flatten()
        .find(|role| role.id == name)
        .map(|role| role.parked_link_type);
    let spends = matches!(
        kind,
        Some(PossibleParkedLinks::ParkedSpendBalance | PossibleParkedLinks::ParkedSpendCredit)
    );
    match asked.action {
        Action::AgreementPay if !spends => {
            return Err(format!(
                "the role `{name}` does not pay, so use `agreement_request`"
            ))
        }
        Action::AgreementRequest if spends => {
            return Err(format!("the role `{name}` pays, so use `agreement_pay`"))
        }
        _ => {}
    }
    match &role.qualification {
        RoleQualification::Any => Ok(role),
        RoleQualification::Authorized(agents) if agents.contains(asked.agent) => Ok(role),
        _ => Err(format!(
            "this agent is not one of those who may act in the role `{name}`"
        )),
    }
}

/// The type of one value, as the template's signature gives it.
fn input_type(template: &CodeTemplateExt, name: &str) -> String {
    let signature = &template.runtime_input_signature["properties"];
    let found = ["consumed_inputs", "inputs"]
        .into_iter()
        .find_map(|part| signature[part]["properties"].get(name));
    let named = |schema: &Value| schema["type"].as_str().unwrap_or("string").to_owned();
    match found {
        // An aggregate execution collects an array of each input, one item for each link.
        Some(schema) if template.aggregate_execution && schema["type"] == "array" => {
            named(&schema["items"])
        }
        Some(schema) => named(schema),
        None => "string".to_owned(),
    }
}

/// A type that is not named here, such as `any`, is not checked.
fn fits(value: &Value, expected: &str) -> bool {
    /// The largest whole number that a double holds exactly, with all below it.
    const SAFE: f64 = 9_007_199_254_740_991.0;
    match expected {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value
            .as_f64()
            .is_some_and(|number| number.fract() == 0.0 && number.abs() <= SAFE),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        _ => true,
    }
}

#[cfg(test)]
mod tests;
