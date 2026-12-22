use fixture_integrity::{EntryTypes, Note};
use hdk::prelude::*;

#[hdk_extern]
pub fn ping_read(_: ()) -> ExternResult<String> {
    Ok("pong".to_string())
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
