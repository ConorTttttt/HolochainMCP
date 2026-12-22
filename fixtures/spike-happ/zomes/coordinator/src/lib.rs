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

/// One of each value that a manifest has a type for and JSON does not.
#[derive(Debug, Serialize, Deserialize)]
pub struct Kinds {
    pub hash: ActionHash,
    pub hash_text: ActionHashB64,
    pub count: i64,
    pub total: u64,
    pub at: Timestamp,
    pub bytes: Signature,
    pub amount: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EchoedKinds {
    pub kinds: Kinds,
    /// What arrived, worked out in here, so that two mistakes cannot cancel out.
    pub seen: String,
}

#[hdk_extern]
pub fn echo_kinds(kinds: Kinds) -> ExternResult<EchoedKinds> {
    let sum: u64 = kinds.bytes.0.iter().map(|b| u64::from(*b)).sum();
    let seen = format!(
        "{} {} {} {} {sum}",
        kinds.hash,
        kinds.count,
        kinds.total,
        kinds.at.as_micros()
    );
    Ok(EchoedKinds { kinds, seen })
}

/// Takes nothing and returns nothing.
#[hdk_extern]
pub fn echo_unit(_: ()) -> ExternResult<()> {
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ListInput {
    pub limit: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct NoteRecord {
    pub hash: ActionHash,
    pub created_at: Timestamp,
    pub note: Note,
}

/// This agent's notes, newest first.
#[hdk_extern]
pub fn list_notes(input: ListInput) -> ExternResult<Vec<NoteRecord>> {
    let records = query(ChainQueryFilter::new().include_entries(true))?;
    let notes = records.into_iter().rev().filter_map(|record| {
        let note = record.entry().to_app_option::<Note>().ok()??;
        Some(NoteRecord {
            hash: record.action_address().clone(),
            created_at: record.action().timestamp(),
            note,
        })
    });
    Ok(notes.take(input.limit).collect())
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SlowNote {
    pub body: String,
    pub milliseconds: u32,
}

/// Writes, and answers late, so that tests can give up on a write that lands.
#[hdk_extern]
pub fn write_slowly(input: SlowNote) -> ExternResult<ActionHash> {
    let hash = create_entry(&EntryTypes::Note(Note { body: input.body }))?;
    slow_read(input.milliseconds)?;
    Ok(hash)
}
