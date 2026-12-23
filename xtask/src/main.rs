//! Developer tasks: `cargo xtask <command>`.

mod index;
mod licences;
mod pins;
mod preflight;
mod sources;
mod unyt;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "xtask", about = "Developer tasks for hctk")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// The offline documentation index
    Index {
        #[command(subcommand)]
        command: IndexCommand,
    },
    /// The pinned Unyt release that the local test network runs
    Unyt {
        #[command(subcommand)]
        command: UnytCommand,
    },
    /// Check the version pins, the dependency rules between folders, the names that
    /// sources may use and the list of Unyt functions. Needs the index
    CheckPins,
    /// List the licences in the shipped programs, as Markdown
    Licences,
    /// Check TMPDIR, disk space, memory and the Unyt files before a long test run
    Preflight,
}

#[derive(Subcommand)]
enum UnytCommand {
    /// Download the hApp, `unyt_cli` and two agreement templates to `.hctk/unyt`
    Fetch,
}

#[derive(Subcommand)]
enum IndexCommand {
    /// Build the index from the exact sources that the profile pins
    Build {
        #[arg(long, default_value = hctk_profile::DEFAULT_PROFILE)]
        profile: String,
        /// Defaults to `.hctk/docs-index.json`
        #[arg(long)]
        out: Option<PathBuf>,
        /// Fail instead of downloading a missing source
        #[arg(long)]
        offline: bool,
    },
    /// List names that an older copy of a crate had and the pinned one does not
    Diff {
        /// Crate name in the index
        #[arg(long)]
        source: String,
        /// Unpacked source of the older release
        old: PathBuf,
    },
}

/// The workspace root. xtask always runs from a checkout.
fn root() -> Result<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    Ok(root.parent().context("xtask has no parent")?.to_owned())
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Index {
            command:
                IndexCommand::Build {
                    profile,
                    out,
                    offline,
                },
        } => index::build(&root()?, &profile, out, offline),
        Command::Index {
            command: IndexCommand::Diff { source, old },
        } => index::diff(&root()?, &source, &old),
        Command::Unyt {
            command: UnytCommand::Fetch,
        } => unyt::fetch(&root()?),
        Command::CheckPins => pins::check(&root()?),
        Command::Licences => licences::report(&root()?),
        Command::Preflight => preflight::check(&root()?),
    }
}
