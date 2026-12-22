//! `hctk happ verify`: calls each read once, and checks that the chain does not grow.

use async_trait::async_trait;
use hctk_conductor_client::admin::AdminClient;
use hctk_conductor_client::{AppClient, Session};
use hctk_happ_manifest::Bundle;
use hctk_ops::{Ctx, Effect, ErrorCode, OpMeta, Operation, ToolError};
use hctk_profile::Environment;
use holochain_client::ExternIO;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const REQUEST: Duration = Duration::from_secs(60);
const OPERATION: Duration = Duration::from_secs(10 * 60);

/// It has [`Effect::Write`] because the manifest's word that a function only reads is
/// what is being tested.
pub struct Verify;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerifyIn {
    /// Directory of the bundle
    bundle: String,
    /// The conductor's admin port. Used once and not stored
    admin_port: u16,
    /// Inputs by tool name, for tools that need one, such as '{"get_note": {"hash": "uhCkk..."}}'
    #[serde(default)]
    inputs: BTreeMap<String, Value>,
    /// The credentials file, if not in the default place
    credentials: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct VerifyOut {
    /// Whether every read was called and did as the manifest says.
    complete: bool,
    /// Called, with no growth of the chain and output of the declared type.
    verified: Vec<String>,
    /// Not proved, and why.
    unverified: Vec<Unverified>,
}

#[derive(Serialize, JsonSchema)]
struct Unverified {
    tool: String,
    reason: String,
}

#[async_trait]
impl Operation for Verify {
    type In = VerifyIn;
    type Out = VerifyOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "happ.verify",
            "Call each read tool of a bundle on a sandbox, and check that none of them writes \
             to the source chain.",
            Effect::Write,
            OPERATION,
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: VerifyIn) -> Result<VerifyOut, ToolError> {
        if cx.profile.environment() != Environment::Sandbox {
            return Err(ToolError::new(
                ErrorCode::PolicyDenied,
                "a read that turns out to write would stay on a shared network for ever",
            )
            .with_hint("Verify on a sandbox profile."));
        }
        let bundle = Bundle::load(Path::new(&input.bundle))?;
        bundle.check_profile(cx)?;
        for name in input.inputs.keys() {
            if bundle.tool(name).is_none_or(|tool| tool.writes()) {
                return Err(ToolError::invalid_input(format!(
                    "`{name}` is not a read tool of this bundle"
                )));
            }
        }
        let credentials = Session::new(input.credentials.map(PathBuf::from)).credentials(cx)?;
        bundle.check_cell(&credentials)?;
        let cell = credentials.cell_id();
        let admin = AdminClient::connect(input.admin_port, REQUEST).await?;
        let app = AppClient::connect(&credentials, REQUEST).await?;

        let (mut verified, mut unverified, mut writers) = (Vec::new(), Vec::new(), Vec::new());
        let mut length = admin.chain(cell).await?.length;
        for tool in bundle.tools().iter().filter(|tool| !tool.writes()) {
            let short = tool.name().split_once('.').map_or("", |(_, short)| short);
            let given = input.inputs.get(short).or(input.inputs.get(tool.name()));
            let prepared = match tool.prepare(given.unwrap_or(&json!({}))) {
                Ok(prepared) => prepared,
                Err(error) => {
                    unverified.push(Unverified {
                        tool: tool.name().to_owned(),
                        reason: format!("not called: {}. Pass --inputs", error.message),
                    });
                    continue;
                }
            };
            let payload = ExternIO::from(prepared.encoded);
            let (zome, function) = (tool.zome(), tool.function());
            let answer = app
                .call_raw(zome, function, Effect::Write, payload, tool.timeout())
                .await
                .and_then(|output| tool.read_output(&output));
            let after = admin.chain(cell).await?.length;
            if after != length {
                writers.push(tool.name());
            } else if let Err(error) = answer {
                unverified.push(Unverified {
                    tool: tool.name().to_owned(),
                    reason: error.message,
                });
            } else {
                verified.push(tool.name().to_owned());
            }
            length = after;
        }
        if !writers.is_empty() {
            return Err(ToolError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "the source chain grew during tools that the manifest calls reads: {}",
                    writers.join(", ")
                ),
            )
            .with_hint(
                "Give them `effect: write` and `approval: required`, and take their functions \
                 out of [grant.functions].",
            ));
        }
        Ok(VerifyOut {
            complete: unverified.is_empty(),
            verified,
            unverified,
        })
    }
}
