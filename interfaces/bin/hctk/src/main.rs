//! The `hctk` command line.

mod approve;
mod happ_call;
mod mcp_config;
mod pins;
mod receipts;
mod server;
mod status;
mod terminal;
mod verify;

use clap::{value_parser, Arg, ArgMatches, Command};
use hctk_cli_host::{add_commands, failure, run, Outcome};
use hctk_conductor_client::Session;
use hctk_docs_index::IndexHandle;
use hctk_ledger::Source;
use hctk_ops::{Ctx, Registry, ToolError};
use hctk_profile::{Profile, DEFAULT_PROFILE};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

fn command() -> Command {
    let command = Command::new("hctk")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Holochain and Unyt toolkit")
        .after_help(
            "Exit codes: 0 success, 1 internal failure, 2 invalid input or unknown symbol, \
             3 version mismatch, 4 conductor unavailable, 5 timeout, 6 refused, 7 approval \
             needed, 8 outcome unknown, 9 zome or decoding error.",
        );
    global_arguments(command)
}

/// The flags that every command takes.
fn global_arguments(command: Command) -> Command {
    command
        .arg(
            Arg::new("profile")
                .long("profile")
                .global(true)
                .env("HCTK_PROFILE")
                .default_value(DEFAULT_PROFILE)
                .value_name("NAME|PATH")
                .help("Version and environment profile"),
        )
        .arg(
            Arg::new("index")
                .long("index")
                .global(true)
                .env("HCTK_DOCS_INDEX")
                .value_name("PATH")
                .value_parser(value_parser!(PathBuf))
                .help("Documentation index, if not in the default place"),
        )
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let outcome = execute().await;
    // A closed pipe, as in `hctk ... | head`, is not a failure.
    let _ = std::io::stdout().write_all(outcome.stdout.as_bytes());
    let _ = std::io::stderr().write_all(outcome.stderr.as_bytes());
    ExitCode::from(outcome.exit_code)
}

async fn execute() -> Outcome {
    // Known before parsing, so that a usage error can also be JSON.
    let json = std::env::args_os().any(|arg| arg == "--json");

    // Operations need the index path only when they run, but the commands are
    // generated from them, so read that flag after parsing a first time. The same
    // goes for the credentials.
    let mut registry = match operations(None, Access::default()) {
        Ok(registry) => registry,
        Err(error) => return failure(&error, json),
    };
    let matches = match commands(&registry).try_get_matches() {
        Ok(matches) => matches,
        Err(error) => return usage(&error, json),
    };
    if let Some(("happ", happ)) = matches.subcommand() {
        if let Some(("call", call)) = happ.subcommand() {
            return happ_call::run(&matches, call, json).await;
        }
    }
    if let Some((mcp_config::NAME, config)) = matches.subcommand() {
        return mcp_config::run(&matches, config, json);
    }
    let index = matches.get_one::<PathBuf>("index");
    let access = Access::given(&matches);
    if index.is_some() || access != Access::default() {
        registry = match operations(index.cloned(), access) {
            Ok(registry) => registry,
            Err(error) => return failure(&error, json),
        };
    }
    let name = matches
        .get_one::<String>("profile")
        .map_or(DEFAULT_PROFILE, String::as_str);
    match Profile::resolve(name) {
        Ok(profile) => run(&registry, &Ctx::new(profile), &matches).await,
        Err(error) => failure(&error.into(), json),
    }
}

/// Reports arguments that do not parse, or prints the help that they ask for.
fn usage(error: &clap::Error, json: bool) -> Outcome {
    if json && error.use_stderr() {
        let text = error.render().to_string();
        let message = text.lines().next().unwrap_or_default();
        let message = message.trim_start_matches("error: ");
        return failure(&ToolError::invalid_input(message), true);
    }
    let _ = error.print();
    Outcome {
        stdout: String::new(),
        stderr: String::new(),
        exit_code: error.exit_code() as u8,
    }
}

/// A flag that names a file.
struct FileFlag {
    name: &'static str,
    help: &'static str,
}

const CREDENTIALS: FileFlag = FileFlag {
    name: "credentials",
    help: "The credentials file, if not in the default place",
};
const RECORDING: FileFlag = FileFlag {
    name: "recording",
    help: "Read a recorded account and not a conductor. Sandbox profiles only",
};

impl FileFlag {
    fn arg(&self) -> Arg {
        Arg::new(self.name)
            .long(self.name)
            .global(true)
            .value_name("PATH")
            .value_parser(value_parser!(PathBuf))
            .help(self.help)
    }
}

/// The files that `runtime` and `unyt` read. Whoever starts the program chooses them,
/// and never a caller, so they are flags here and not an operation's input.
#[derive(Default, PartialEq, Eq)]
struct Access {
    credentials: Option<PathBuf>,
    recording: Option<PathBuf>,
    /// The directory of Smart Agreement templates.
    templates: Option<PathBuf>,
    /// As it was given, for the client configuration that `happ build` writes.
    profile: String,
}

impl Access {
    fn given(matches: &ArgMatches) -> Self {
        let profile = matches.get_one::<String>("profile").cloned();
        let profile = profile.unwrap_or_default();
        if let Some(("agreements", matches)) = matches.subcommand() {
            return Self {
                templates: matches.get_one::<PathBuf>("templates").cloned(),
                profile,
                ..Self::default()
            };
        }
        let Some((group @ ("runtime" | "unyt"), matches)) = matches.subcommand() else {
            return Self {
                profile,
                ..Self::default()
            };
        };
        let recording = || matches.get_one::<PathBuf>("recording").cloned();
        Self {
            credentials: matches.get_one::<PathBuf>("credentials").cloned(),
            recording: (group == "unyt").then(recording).flatten(),
            templates: None,
            profile,
        }
    }
}

fn commands(registry: &Registry) -> Command {
    let recording = RECORDING.arg().conflicts_with(CREDENTIALS.name);
    add_commands(command(), registry)
        .subcommand(mcp_config::command())
        .mut_subcommand("runtime", |runtime| runtime.arg(CREDENTIALS.arg()))
        .mut_subcommand("unyt", |unyt| unyt.arg(CREDENTIALS.arg()).arg(recording))
        .mut_subcommand("agreements", |agreements| {
            agreements.arg(
                Arg::new("templates")
                    .long("templates")
                    .global(true)
                    .env("HCTK_TEMPLATES")
                    .value_name("DIR")
                    .value_parser(value_parser!(PathBuf))
                    .help("The directory of templates, one directory each"),
            )
        })
        .mut_subcommand("happ", |happ| {
            happ.subcommand(happ_call::command().arg(CREDENTIALS.arg().global(false)))
        })
}

fn operations(index: Option<PathBuf>, access: Access) -> Result<Registry, ToolError> {
    let session = Arc::new(Session::new(access.credentials));
    let source = match &access.recording {
        Some(path) => Source::recording(path)?,
        None => Source::Conductor(session.clone()),
    };
    let mut registry = Registry::new();
    hctk_docs_index::register(&mut registry, Arc::new(IndexHandle::new(index.clone())))?;
    hctk_docs_index::build::register_build(&mut registry, index)?;
    hctk_compat::register(&mut registry)?;
    hctk_compat::register_doctor(&mut registry)?;
    registry.register(status::Status)?;
    hctk_runtime::register(&mut registry, session)?;
    hctk_ledger::register(&mut registry, source.clone())?;
    hctk_auditor::register(&mut registry, source.clone())?;
    hctk_payment_draft::register(&mut registry, source)?;
    hctk_agreement_kit::register(&mut registry, access.templates)?;
    let terminal = Arc::new(terminal::Terminal);
    hctk_conductor_client::admin::register(
        &mut registry,
        terminal.clone(),
        Arc::new(pins::Bundles),
    )?;
    hctk_happ_manifest::register_files(&mut registry, access.profile, server::find)?;
    registry.register(verify::Verify)?;
    hctk_approval::register(&mut registry)?;
    hctk_approval::register_reject(&mut registry)?;
    registry.register(receipts::Verify(terminal.clone()))?;
    registry.register(approve::Approve(terminal))?;
    Ok(registry)
}
