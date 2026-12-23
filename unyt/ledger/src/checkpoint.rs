//! What an earlier audit read, kept so that the next one reads only what is new.
//!
//! It is a cache, and not evidence. Anybody who can write to the state directory can
//! change it, so a result always says whether one was used, and `full` reads the whole
//! account again.

use crate::book::Book;
use hctk_ops::Ctx;
use holo_hash::{AgentPubKeyB64, DnaHashB64};
use serde::{Deserialize, Serialize};
use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

/// Raise it when an older file must not be used. It is then read again from the start.
const FORMAT: u32 = 1;
const LIMIT: u64 = 512 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Saved<B> {
    checkpoint: u32,
    /// So that a key used on two networks cannot mix them up.
    network: DnaHashB64,
    account: B,
}

/// `$XDG_STATE_HOME/hctk/<environment>/checkpoints/<network>.<agent>.json`.
fn path(cx: &Ctx, network: &DnaHashB64, agent: &AgentPubKeyB64) -> Option<PathBuf> {
    let folder = cx.profile.state_dir()?.join("checkpoints");
    Some(folder.join(format!("{network}.{agent}.json")))
}

/// `None` for anything that cannot be used: it is only a cache.
pub(crate) fn load(cx: &Ctx, network: &DnaHashB64, agent: &AgentPubKeyB64) -> Option<Book> {
    let file = File::open(path(cx, network, agent)?).ok()?;
    let mut text = String::new();
    file.take(LIMIT).read_to_string(&mut text).ok()?;
    // By way of a `Value`, as in `Source::recording`.
    let saved: serde_json::Value = serde_json::from_str(&text).ok()?;
    let saved: Saved<Book> = serde_json::from_value(saved).ok()?;
    let book = saved.account;
    let ours = saved.checkpoint == FORMAT && saved.network == *network && book.agent == *agent;
    (ours && book.verify().is_ok()).then_some(book)
}

/// Replaces the checkpoint in one step, so that a reader never sees half of one.
pub(crate) fn save(cx: &Ctx, network: &DnaHashB64, book: &Book) -> std::io::Result<()> {
    let path = path(cx, network, &book.agent).ok_or(std::io::ErrorKind::NotFound)?;
    let folder = path.parent().expect("it is in a folder");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let partial = path.with_extension(format!("{}.partial", std::process::id()));
    let saved = Saved {
        checkpoint: FORMAT,
        network: network.clone(),
        account: book,
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&partial)?;
    let text = serde_json::to_vec(&saved).map_err(std::io::Error::other)?;
    let written = file
        .write_all(&text)
        .and_then(|()| std::fs::rename(&partial, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}
