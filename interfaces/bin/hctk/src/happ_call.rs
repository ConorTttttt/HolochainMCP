//! `hctk happ call <bundle> <tool>`: the bundle decides what the arguments are, so they
//! are parsed in a second pass.

use crate::{global_arguments, usage, CREDENTIALS};
use clap::parser::ValueSource;
use clap::{Arg, ArgMatches, Command};
use hctk_cli_host::{add_group, failure, run_group, Outcome};
use hctk_conductor_client::Session;
use hctk_happ_manifest::Bundle;
use hctk_ops::{Ctx, Registry, ToolError};
use hctk_profile::{Profile, DEFAULT_PROFILE};
use std::path::PathBuf;
use std::sync::Arc;

pub fn command() -> Command {
    Command::new("call")
        .about("Call one tool of a bundle, as `hctk-mcp serve happ` would")
        .arg(
            Arg::new("bundle")
                .required(true)
                .value_name("BUNDLE")
                .value_parser(clap::value_parser!(PathBuf))
                .help("Directory of the bundle"),
        )
        .arg(
            Arg::new("tool")
                .value_name("TOOL")
                .num_args(1..)
                .trailing_var_arg(true)
                .allow_hyphen_values(true)
                .help("The tool and its arguments. Leave it out to list the tools"),
        )
}

/// `outer` holds the arguments of the whole command, and `call` those after `call`.
pub async fn run(outer: &ArgMatches, call: &ArgMatches, json: bool) -> Outcome {
    match try_run(outer, call, json).await {
        Ok(outcome) => outcome,
        Err(error) => failure(&error, json),
    }
}

async fn try_run(outer: &ArgMatches, call: &ArgMatches, json: bool) -> Result<Outcome, ToolError> {
    let path = call.get_one::<PathBuf>("bundle").expect("required");
    let bundle = Arc::new(Bundle::load(path)?);
    // The tools need their session only when they run, so parse with a first one.
    let command = add_group(
        global_arguments(Command::new("hctk"))
            .bin_name(format!("hctk happ call {}", path.display()))
            .arg(CREDENTIALS.arg()),
        &registry(&bundle, None)?,
        bundle.name(),
        &[CREDENTIALS.name],
    );
    let arguments = call.get_many::<String>("tool").into_iter().flatten();
    let arguments = std::iter::once("hctk").chain(arguments.map(String::as_str));
    let inner = match command.try_get_matches_from(arguments) {
        Ok(inner) => inner,
        Err(error) => return Ok(usage(&error, json)),
    };

    // A flag may stand before the tool or after it.
    let given = |name: &str| inner.value_source(name) == Some(ValueSource::CommandLine);
    let profile = if given("profile") { &inner } else { outer };
    let profile = profile.get_one::<String>("profile");
    let profile = Profile::resolve(profile.map_or(DEFAULT_PROFILE, String::as_str))?;
    let holder = if given(CREDENTIALS.name) {
        &inner
    } else {
        call
    };
    let credentials = holder.get_one::<PathBuf>(CREDENTIALS.name).cloned();

    let cx = Ctx::new(profile);
    bundle.check_profile(&cx)?;
    let registry = registry(&bundle, credentials)?;
    Ok(run_group(&registry, &cx, &inner, bundle.name(), json).await)
}

fn registry(bundle: &Arc<Bundle>, credentials: Option<PathBuf>) -> Result<Registry, ToolError> {
    let mut registry = Registry::new();
    let session = Arc::new(Session::new(credentials));
    hctk_happ_manifest::register(&mut registry, bundle, &session)?;
    Ok(registry)
}
