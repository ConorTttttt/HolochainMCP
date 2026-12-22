//! The `hctk-mcp` server. Speaks MCP on stdio, and logs to standard error only.

use clap::{Args, Parser, Subcommand};
use hctk_docs_index::IndexHandle;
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

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Command::Serve {
        server: Server::Docs(args),
    } = Cli::parse().command;

    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_max_level(LevelFilter::INFO)
        .init();

    let (registry, cx) = match docs(args) {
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
    let name = format!("hctk-docs-{}", cx.profile.environment());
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
