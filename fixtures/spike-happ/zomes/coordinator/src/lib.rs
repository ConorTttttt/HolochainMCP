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
