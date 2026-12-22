//! The `hctk-mcp` server. Speaks MCP on stdio, and logs to standard error only.

use clap::{Args, Parser, Subcommand};
use hctk_conductor_client::Session;
use hctk_docs_index::IndexHandle;
use hctk_happ_manifest::Bundle;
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
    /// Check and run Smart Agreement templates from one directory. Needs no network
    Agreements(AgreementArgs),
    /// The tools of one hApp, from a bundle that `hctk happ build` made. A write tool only
    /// prepares an approval
    Happ(HappArgs),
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

#[derive(Args)]
struct AgreementArgs {
    /// Version and environment profile
    #[arg(long, env = "HCTK_PROFILE", default_value = DEFAULT_PROFILE, value_name = "NAME|PATH")]
    profile: String,
    /// The directory of templates, one directory each, as in Unyt's smart_agreement_library
    #[arg(long, env = "HCTK_TEMPLATES", value_name = "DIR")]
    templates: PathBuf,
}

#[derive(Args)]
struct HappArgs {
    #[command(flatten)]
    runtime: RuntimeArgs,
    /// Directory of the bundle
    #[arg(long, value_name = "PATH")]
    bundle: PathBuf,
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
        Server::Agreements(args) => ("agreements", agreements(args)),
        Server::Happ(args) => ("happ", happ(args).await),
    };
    let (registry, cx, name) = match ready {
        // The environment is in the name, so two servers cannot be confused.
        Ok(Ready { registry, cx, name }) => {
            let name = name.unwrap_or_else(|| format!("hctk-{group}-{}", cx.profile.environment()));
            (registry, cx, name)
        }
        Err(error) => {
            eprintln!("hctk-mcp: {error}");
            if let Some(hint) = &error.hint {
                eprintln!("hint: {hint}");
            }
            return ExitCode::from(error.exit_code());
        }
    };
    match serve_stdio(&name, registry, cx).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hctk-mcp: {error}");
            ExitCode::FAILURE
        }
    }
}

struct Ready {
    registry: McpRegistry,
    cx: Ctx,
    /// Instead of the group's usual name.
    name: Option<String>,
}

impl Ready {
    fn new(registry: Registry, cx: Ctx) -> Result<Self, ToolError> {
        Ok(Self {
            registry: registry.for_mcp()?,
            cx,
            name: None,
        })
    }
}

/// Loads everything now, so that a bad profile or index stops the launch.
fn docs(args: DocsArgs) -> Result<Ready, ToolError> {
    let profile = Profile::resolve(&args.profile)?;
    let index = Arc::new(IndexHandle::new(args.index));
    index.get(&profile)?;
    let mut registry = Registry::new();
    hctk_docs_index::register(&mut registry, index)?;
    hctk_compat::register(&mut registry)?;
    Ready::new(registry, Ctx::new(profile))
}

/// Checks the credentials now, so that a file for another profile stops the launch.
/// The conductor may be down: each call connects if it needs to.
fn runtime(args: RuntimeArgs) -> Result<Ready, ToolError> {
    let cx = Ctx::new(Profile::resolve(&args.profile)?);
    let session = Arc::new(Session::new(args.credentials));
    session.credentials(&cx)?;
    let mut registry = Registry::new();
    hctk_runtime::register(&mut registry, session)?;
    Ready::new(registry, cx)
}

/// Checks the credentials or the recording now, as [`runtime`] does.
fn unyt(args: UnytArgs) -> Result<Ready, ToolError> {
    let cx = Ctx::new(Profile::resolve(&args.runtime.profile)?);
    let source = match &args.recording {
        Some(path) => Source::recording(path)?,
        None => Source::Conductor(Arc::new(Session::new(args.runtime.credentials))),
    };
    source.check(&cx)?;
    let mut registry = Registry::new();
    hctk_ledger::register(&mut registry, source.clone())?;
    hctk_auditor::register(&mut registry, source.clone())?;
    // Prepares a link only. A live profile allows it with `allow_drafts = true`.
    hctk_payment_draft::register(&mut registry, source)?;
    Ready::new(registry, cx)
}

/// Reads no network and holds no credential: the profile only names the engine.
fn agreements(args: AgreementArgs) -> Result<Ready, ToolError> {
    let cx = Ctx::new(Profile::resolve(&args.profile)?);
    if !args.templates.is_dir() {
        return Err(ToolError::invalid_input(format!(
            "{} is not a directory of templates",
            args.templates.display()
        )));
    }
    let mut registry = Registry::new();
    hctk_agreement_kit::register(&mut registry, Some(args.templates))?;
    Ready::new(registry, cx)
}

/// Checks the bundle against the profile, the credentials and the running cell. The
/// conductor may be down: each call checks the cell again when it connects.
async fn happ(args: HappArgs) -> Result<Ready, ToolError> {
    let cx = Ctx::new(Profile::resolve(&args.runtime.profile)?);
    let bundle = Arc::new(Bundle::load(&args.bundle)?);
    let session = Arc::new(Session::new(args.runtime.credentials));
    if !hctk_happ_manifest::check_launch(&bundle, &session, &cx).await? {
        eprintln!("hctk-mcp: the conductor does not answer yet; each call will try again");
    }
    let mut registry = Registry::new();
    hctk_happ_manifest::register(&mut registry, &bundle, &session)?;
    hctk_approval::register(&mut registry)?;
    let name = Some(bundle.server_name(&cx));
    Ok(Ready {
        name,
        ..Ready::new(registry, cx)?
    })
}
