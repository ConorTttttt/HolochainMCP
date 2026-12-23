//! Checks the installed Holochain tools against the active profile, and the isolation of
//! an assistant from what it must not reach.

mod doctor;

pub use doctor::{changeable_by_others_than_root, register_doctor};

use async_trait::async_trait;
use hctk_ops::{Ctx, Effect, ErrorCode, OpMeta, Operation, Registry, ToolError};
use hctk_profile::Profile;
use schemars::JsonSchema;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// Adds `compat.check`.
pub fn register(registry: &mut Registry) -> Result<(), ToolError> {
    registry.register(Check)
}

struct Check;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CheckIn {}

#[derive(Serialize, JsonSchema)]
struct CheckOut {
    /// Every tool, all matching. A mismatch is an error instead.
    tools: Vec<ToolStatus>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
struct ToolStatus {
    tool: &'static str,
    expected: String,
    /// Absent if the tool is not on the path or printed no version.
    found: Option<String>,
    matches: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

#[async_trait]
impl Operation for Check {
    type In = CheckIn;
    type Out = CheckOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "compat.check",
            "Check that the installed holochain, hc, lair-keystore and rustc have the exact \
             versions that the active profile pins.",
            Effect::ReadLocal,
            Duration::from_secs(20),
        );
        META
    }

    async fn run(&self, cx: &Ctx, _: CheckIn) -> Result<CheckOut, ToolError> {
        let mut tools = Vec::new();
        for (tool, expected) in expected(&cx.profile) {
            tools.push(status(tool, expected, probe(tool).await));
        }
        verdict(cx.profile.name(), tools)
    }
}

fn expected(profile: &Profile) -> [(&'static str, &str); 4] {
    [
        ("holochain", &profile.profile.holochain),
        ("hc", &profile.toolchain.hc),
        ("lair-keystore", &profile.toolchain.lair_keystore),
        ("rustc", &profile.toolchain.rustc),
    ]
}

/// Runs `<tool> --version` and returns what it printed.
async fn probe(tool: &str) -> Result<String, String> {
    let output = Command::new(tool)
        .arg("--version")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "not found on the path".to_owned(),
            _ => format!("cannot run: {e}"),
        })?;
    if !output.status.success() {
        return Err(format!("`{tool} --version` failed with {}", output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn status(tool: &'static str, expected: &str, printed: Result<String, String>) -> ToolStatus {
    let version = printed.and_then(|text| {
        parse_version(&text).ok_or_else(|| format!("`{tool} --version` printed no version"))
    });
    let (found, problem) = match version {
        Ok(version) => (Some(version.to_string()), None),
        Err(problem) => (None, Some(problem)),
    };
    ToolStatus {
        tool,
        expected: expected.to_owned(),
        matches: found.as_deref() == Some(expected),
        found,
        problem,
    }
}

/// The first version in a line such as `rustc 1.95.0 (59807616e 2026-04-14)`.
fn parse_version(text: &str) -> Option<Version> {
    text.split_whitespace()
        .find_map(|word| Version::parse(word).ok())
}

fn verdict(profile: &str, tools: Vec<ToolStatus>) -> Result<CheckOut, ToolError> {
    let problems: Vec<String> = tools
        .iter()
        .filter(|tool| !tool.matches)
        .map(|tool| {
            let found = match (&tool.found, &tool.problem) {
                (Some(found), _) => format!("is {found}"),
                (None, Some(problem)) => problem.clone(),
                (None, None) => "is unknown".to_owned(),
            };
            format!("{} {found}, expected {}", tool.tool, tool.expected)
        })
        .collect();
    if problems.is_empty() {
        return Ok(CheckOut { tools });
    }
    Err(ToolError::new(
        ErrorCode::VersionMismatch,
        format!(
            "profile `{profile}` does not match: {}",
            problems.join("; ")
        ),
    )
    .with_hint("Run inside `nix develop`, or choose the profile for the installed versions.")
    .with_context("tools", json!(tools)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_each_tools_version_line() {
        for (line, expected) in [
            ("holochain 0.7.2\n", "0.7.2"),
            ("holochain_cli 0.7.2\n", "0.7.2"),
            ("lair_keystore 0.9.0\n", "0.9.0"),
            ("rustc 1.95.0 (59807616e 2026-04-14)\n", "1.95.0"),
            ("holochain 0.7.3-rc.1\n", "0.7.3-rc.1"),
        ] {
            assert_eq!(parse_version(line).unwrap().to_string(), expected);
        }
        assert_eq!(parse_version("no version here"), None);
    }

    #[test]
    fn a_mismatch_names_every_tool_that_differs() {
        let tools = vec![
            status("holochain", "0.7.2", Ok("holochain 0.6.1".into())),
            status("hc", "0.7.2", Ok("holochain_cli 0.7.2".into())),
            status(
                "lair-keystore",
                "0.9.0",
                Err("not found on the path".into()),
            ),
        ];
        let error = verdict("p", tools).err().unwrap();
        assert_eq!(error.exit_code(), 3);
        assert_eq!(
            error.message,
            "profile `p` does not match: holochain is 0.6.1, expected 0.7.2; \
             lair-keystore not found on the path, expected 0.9.0"
        );
        assert_eq!(error.context["tools"][1]["matches"], true);
    }

    #[test]
    fn a_pre_release_is_not_a_match() {
        assert!(!status("hc", "0.7.3", Ok("hc 0.7.3-rc.1".into())).matches);
    }

    #[tokio::test]
    async fn a_missing_tool_is_reported() {
        let error = probe("hctk-no-such-tool").await.unwrap_err();
        assert_eq!(error, "not found on the path");
    }
}
