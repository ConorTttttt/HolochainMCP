//! The `hctk` command line.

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
    Command::new("hctk")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Holochain and Unyt toolkit")
        .after_help(
            "Exit codes: 0 success, 1 internal failure, 2 invalid input or unknown symbol, \
             3 version mismatch, 4 conductor unavailable, 5 timeout, 6 refused, 7 approval \
             needed, 8 outcome unknown, 9 zome or decoding error.",
        )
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
                .help("Documentation index, if not in the hctk checkout"),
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
        Err(error) if json && error.use_stderr() => {
            let text = error.render().to_string();
            let message = text.lines().next().unwrap_or_default();
            let message = message.trim_start_matches("error: ");
            return failure(&ToolError::invalid_input(message), true);
        }
        Err(error) => {
            let _ = error.print();
            return Outcome {
                stdout: String::new(),
                stderr: String::new(),
                exit_code: error.exit_code() as u8,
            };
        }
    };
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

/// The files that `runtime` and `unyt` read. Whoever starts the program chooses them,
/// and never a caller, so they are flags here and not an operation's input.
#[derive(Default, PartialEq, Eq)]
struct Access {
    credentials: Option<PathBuf>,
    recording: Option<PathBuf>,
}

impl Access {
    fn given(matches: &ArgMatches) -> Self {
        let Some((group @ ("runtime" | "unyt"), matches)) = matches.subcommand() else {
            return Self::default();
        };
        let recording = || matches.get_one::<PathBuf>("recording").cloned();
        Self {
            credentials: matches.get_one::<PathBuf>("credentials").cloned(),
            recording: (group == "unyt").then(recording).flatten(),
        }
    }
}

fn commands(registry: &Registry) -> Command {
    let file = |name: &'static str, help: &'static str| {
        Arg::new(name)
            .long(name)
            .global(true)
            .value_name("PATH")
            .value_parser(value_parser!(PathBuf))
            .help(help)
    };
    let credentials = file(
        "credentials",
        "The credentials file, if not in the default place",
    );
    let recording = file(
        "recording",
        "Read a recorded account and not a conductor. Sandbox profiles only",
    )
    .conflicts_with("credentials");
    add_commands(command(), registry)
        .mut_subcommand("runtime", |runtime| runtime.arg(credentials.clone()))
        .mut_subcommand("unyt", |unyt| unyt.arg(credentials).arg(recording))
}

fn operations(index: Option<PathBuf>, access: Access) -> Result<Registry, ToolError> {
    let session = Arc::new(Session::new(access.credentials));
    let source = match &access.recording {
        Some(path) => Source::recording(path)?,
        None => Source::Conductor(session.clone()),
    };
    let mut registry = Registry::new();
    hctk_docs_index::register(&mut registry, Arc::new(IndexHandle::new(index)))?;
    hctk_compat::register(&mut registry)?;
    hctk_runtime::register(&mut registry, session)?;
    hctk_ledger::register(&mut registry, source.clone())?;
    hctk_auditor::register(&mut registry, source)?;
    hctk_conductor_client::admin::register(&mut registry)?;
    Ok(registry)
}
