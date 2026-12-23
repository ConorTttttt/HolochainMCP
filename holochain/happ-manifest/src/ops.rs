//! `happ check` and `happ build`, for the command line.

use crate::{Bundle, Tool};
use async_trait::async_trait;
use hctk_ops::{Ctx, Effect, OpMeta, Operation, Registry, ToolError};
use hctk_profile::Profile;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LOCAL: Duration = Duration::from_secs(10);

/// Finds the `hctk-mcp` program.
pub type FindServer = fn() -> Result<PathBuf, ToolError>;

/// Adds the operations that work on files. `profile` is what the person passed as
/// `--profile`, and goes into the client configuration with the path of the server.
pub fn register_files(
    registry: &mut Registry,
    profile: String,
    server: FindServer,
) -> Result<(), ToolError> {
    registry.register(Check)?;
    registry.register(Build { profile, server })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CheckIn {
    /// Path of the YAML manifest
    manifest: String,
}

#[derive(Serialize, JsonSchema)]
struct CheckOut {
    app: String,
    role: String,
    dna_hashes: Vec<String>,
    tools: Vec<ToolLine>,
    /// Functions that this profile's grants leave out. The conductor would refuse them.
    not_granted: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
struct ToolLine {
    name: String,
    /// `read`, or `write`, which needs a person's approval.
    effect: String,
    calls: String,
}

fn summary(bundle: &Bundle, cx: &Ctx) -> CheckOut {
    let granted = |tool: &Tool| {
        let Some(grant) = &cx.profile.grant else {
            return false;
        };
        let zomes = match tool.writes {
            true => &grant.write_functions,
            false => &grant.functions,
        };
        zomes
            .get(&tool.zome)
            .is_some_and(|functions| functions.contains(&tool.function))
    };
    let calls = |tool: &Tool| format!("{}.{}", tool.zome, tool.function);
    let tools = bundle.tools().iter();
    CheckOut {
        app: bundle.name().to_owned(),
        role: bundle.role().to_owned(),
        dna_hashes: bundle.dna_hashes().to_vec(),
        not_granted: tools.clone().filter(|t| !granted(t)).map(calls).collect(),
        tools: tools
            .map(|tool| ToolLine {
                name: tool.name.clone(),
                effect: if tool.writes { "write" } else { "read" }.to_owned(),
                calls: calls(tool),
            })
            .collect(),
    }
}

struct Check;

#[async_trait]
impl Operation for Check {
    type In = CheckIn;
    type Out = CheckOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "happ.check",
            "Check a hApp's manifest against the rules and this profile.",
            Effect::ReadLocal,
            LOCAL,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: CheckIn) -> Result<CheckOut, ToolError> {
        let bundle = Bundle::from_manifest(Path::new(&input.manifest))?;
        bundle.check_profile(cx)?;
        Ok(summary(&bundle, cx))
    }
}

/// It has [`Effect::Write`] because it writes files where it is told to, which no
/// assistant should be able to ask for.
struct Build {
    profile: String,
    server: FindServer,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BuildIn {
    /// Path of the YAML manifest
    manifest: String,
    /// Directory for the bundle
    out: String,
}

#[derive(Serialize, JsonSchema)]
struct BuildOut {
    bundle: PathBuf,
    sha256: String,
    /// Configuration to copy into an MCP client.
    client_config: PathBuf,
    server: String,
    #[serde(flatten)]
    summary: CheckOut,
}

#[async_trait]
impl Operation for Build {
    type In = BuildIn;
    type Out = BuildOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "happ.build",
            "Check a manifest and lock it into a bundle that `hctk-mcp serve happ` serves. \
             Also writes a configuration for an MCP client.",
            Effect::Write,
            LOCAL,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: BuildIn) -> Result<BuildOut, ToolError> {
        let bundle = Bundle::from_manifest(Path::new(&input.manifest))?;
        bundle.check_profile(cx)?;
        let profile = Profile::portable_name(&self.profile)?;
        let server = (self.server)()?;
        let out = Path::new(&input.out);
        let [path, client_config] = bundle.save(cx, out, &profile, &server)?;
        Ok(BuildOut {
            bundle: path,
            sha256: bundle.sha256().to_owned(),
            client_config,
            server: bundle.server_name(cx),
            summary: summary(&bundle, cx),
        })
    }
}
