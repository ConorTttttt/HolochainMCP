//! The `hctk-mcp` server. Speaks MCP on stdio, and logs to standard error only.

use clap::{Args, Parser, Subcommand};
use hctk_conductor_client::Session;
use hctk_docs_index::IndexHandle;
use hctk_ledger::Source;
use hctk_mcp_host::serve_stdio;
use hctk_ops::{Ctx, McpRegistry, Registry, ToolError};
use hctk_profile::{Profile, DEFAULT_PROFILE};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use tracing_subscriber::filter::LevelFilter;

#[derive(Parser)]
#[command(
    name = "hctk-mcp",
    version,
    about = "Holochain and Unyt tools over MCP"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve one group of tools on stdio
    Serve {
        #[command(subcommand)]
        server: Server,
    },
}

#[derive(Subcommand)]
enum Server {
    /// Pinned documentation and version checks. Needs no network
    Docs(DocsArgs),
    /// Read-only inspection of one app in a running conductor
    Runtime(RuntimeArgs),
    /// One agent's Unyt balance and history, checked and explained. Read only
    Unyt(UnytArgs),
}

#[derive(Args)]
struct DocsArgs {
    /// Version and environment profile
    #[arg(long, env = "HCTK_PROFILE", default_value = DEFAULT_PROFILE, value_name = "NAME|PATH")]
    profile: String,
    /// Documentation index, if not in the hctk checkout
    #[arg(long, env = "HCTK_DOCS_INDEX", value_name = "PATH")]
    index: Option<PathBuf>,
}

/// There is no admin port here, and nothing in this program could use one.
#[derive(Args)]
struct RuntimeArgs {
    /// Version and environment profile
    #[arg(long, env = "HCTK_PROFILE", default_value = DEFAULT_PROFILE, value_name = "NAME|PATH")]
    profile: String,
    /// The credentials file from `hctk grant create`, if not in the default place
    #[arg(long, value_name = "PATH")]
    credentials: Option<PathBuf>,
}

#[derive(Args)]
struct UnytArgs {
    #[command(flatten)]
    runtime: RuntimeArgs,
    /// Read a recorded account and not a conductor. Sandbox profiles only
    #[arg(long, value_name = "PATH", conflicts_with = "credentials")]
    recording: Option<PathBuf>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Command::Serve { server } = Cli::parse().command;

    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_max_level(LevelFilter::INFO)
        .init();

    let (group, ready) = match server {
        Server::Docs(args) => ("docs", docs(args)),
        Server::Runtime(args) => ("runtime", runtime(args)),
        Server::Unyt(args) => ("unyt", unyt(args)),
    };
    let (registry, cx) = match ready {
        Ok(ready) => ready,
        Err(error) => {
            eprintln!("hctk-mcp: {error}");
            if let Some(hint) = &error.hint {
                eprintln!("hint: {hint}");
            }
            return ExitCode::from(error.exit_code());
        }
    };
    // The environment is in the name, so two servers cannot be confused.
    let name = format!("hctk-{group}-{}", cx.profile.environment());
    match serve_stdio(&name, registry, cx).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hctk-mcp: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Loads everything now, so that a bad profile or index stops the launch.
fn docs(args: DocsArgs) -> Result<(McpRegistry, Ctx), ToolError> {
    let profile = Profile::resolve(&args.profile)?;
    let index = Arc::new(IndexHandle::new(args.index));
    index.get(&profile)?;
    let mut registry = Registry::new();
    hctk_docs_index::register(&mut registry, index)?;
    hctk_compat::register(&mut registry)?;
    Ok((registry.for_mcp()?, Ctx::new(profile)))
}

/// Checks the credentials now, so that a file for another profile stops the launch.
/// The conductor may be down: each call connects if it needs to.
fn runtime(args: RuntimeArgs) -> Result<(McpRegistry, Ctx), ToolError> {
    let cx = Ctx::new(Profile::resolve(&args.profile)?);
    let session = Arc::new(Session::new(args.credentials));
    session.credentials(&cx)?;
    let mut registry = Registry::new();
    hctk_runtime::register(&mut registry, session)?;
    Ok((registry.for_mcp()?, cx))
}

/// Checks the credentials or the recording now, as [`runtime`] does.
fn unyt(args: UnytArgs) -> Result<(McpRegistry, Ctx), ToolError> {
    let cx = Ctx::new(Profile::resolve(&args.runtime.profile)?);
    let source = match &args.recording {
        Some(path) => Source::recording(path)?,
        None => Source::Conductor(Arc::new(Session::new(args.runtime.credentials))),
    };
    source.check(&cx)?;
    let mut registry = Registry::new();
    hctk_ledger::register(&mut registry, source.clone())?;
    hctk_auditor::register(&mut registry, source)?;
    Ok((registry.for_mcp()?, cx))
}
