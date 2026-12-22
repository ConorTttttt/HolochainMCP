use fixture_integrity::{EntryTypes, Note};
use hdk::prelude::*;

#[hdk_extern]
pub fn ping_read(_: ()) -> ExternResult<String> {
    Ok("pong".to_string())
}

/// Holds each kind of value that JSON lacks.
#[derive(Debug, Serialize, Deserialize)]
pub struct ChainSummary {
    pub agent: AgentPubKey,
    pub actions: Vec<ActionHash>,
    pub signature: Signature,
}

#[hdk_extern]
pub fn chain_summary(_: ()) -> ExternResult<ChainSummary> {
    let records = query(ChainQueryFilter::new())?;
    let first = records
        .first()
        .ok_or(wasm_error!("the chain has no records"))?;
    Ok(ChainSummary {
        agent: agent_info()?.agent_initial_pubkey,
        actions: records.iter().map(|r| r.action_address().clone()).collect(),
        signature: first.signature().clone(),
    })
}

/// Takes a bare hash, as many zome functions do.
#[hdk_extern]
pub fn has_action(hash: ActionHash) -> ExternResult<bool> {
    let records = query(ChainQueryFilter::new())?;
    Ok(records.iter().any(|r| *r.action_address() == hash))
}

/// Answers after this many milliseconds, so that tests can interrupt a call.
#[hdk_extern]
pub fn slow_read(milliseconds: u32) -> ExternResult<String> {
    let end = sys_time()?.as_millis() + i64::from(milliseconds);
    while sys_time()?.as_millis() < end {}
    Ok("done".to_string())
}

#[hdk_extern]
pub fn write_note(body: String) -> ExternResult<ActionHash> {
    create_entry(&EntryTypes::Note(Note { body }))
}

/// Ends the chain, so that tests can check that nothing is granted on it.
#[hdk_extern]
pub fn close_chain(_: ()) -> ExternResult<ActionHash> {
    hdk::prelude::close_chain(None)
}
