//! Checks that need the whole dependency graph. `sources` has the ones that read files.

use anyhow::{ensure, Context, Result};
use hctk_docs_index::pins;
use hctk_profile::Profile;
use serde_json::Value;
use std::path::Path;
use std::process::Command;

/// Features that hold power over a source chain, and the packages that may turn each on.
/// Every other package is refused, so no library can pass one on to `hctk-mcp`.
const GUARDED: [(&str, &str, &[&str]); 2] = [
    (
        "hctk-conductor-client",
        "admin",
        &["hctk", "hctk-test-harness", "hctk-e2e"],
    ),
    ("hctk-approval", "execute", &["hctk"]),
];

/// The programs that people install.
pub const SHIPPED: [&str; 2] = ["hctk", "hctk-mcp"];

/// Test code that starts conductors and signs transactions. No shipped program may
/// contain it.
const TEST_ONLY: [&str; 4] = [
    "hctk-lab",
    "hctk-unyt-network",
    "hctk-e2e",
    "hctk-test-harness",
];

/// A crate and its features, for `cargo tree`.
const FEATURES: &str = "{p}|{f}";

/// Two versions of any of these compile, then fail at run time.
const SINGLE: [&str; 5] = [
    "hdi",
    "hdk",
    "holo_hash",
    "holochain_client",
    "holochain_wasmer_common",
];

pub fn check(root: &Path) -> Result<()> {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--locked", "--format-version=1"])
        .current_dir(root)
        .stderr(std::process::Stdio::inherit())
        .output()?;
    ensure!(output.status.success(), "cargo metadata failed");
    let metadata: Value = serde_json::from_slice(&output.stdout)?;
    let mut problems = check_versions(&metadata)?;
    problems.extend(check_folders(&metadata, root)?);
    problems.extend(check_profiles(&metadata, root)?);
    problems.extend(check_server(root)?);
    for program in SHIPPED {
        problems.extend(shipped_problems(
            program,
            &tree(root, program, FEATURES, &[])?,
        )?);
    }
    problems.extend(crate::sources::check(root)?);
    ensure!(problems.is_empty(), "{}", problems.join("\n"));
    println!("pins and dependency rules hold");
    Ok(())
}

fn packages(metadata: &Value) -> Result<&Vec<Value>> {
    metadata["packages"].as_array().context("no packages")
}

fn versions<'a>(metadata: &'a Value, name: &str) -> Result<Vec<&'a str>> {
    Ok(packages(metadata)?
        .iter()
        .filter(|package| package["name"] == name)
        .filter_map(|package| package["version"].as_str())
        .collect())
}

fn check_versions(metadata: &Value) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    for name in SINGLE {
        let found = versions(metadata, name)?;
        if found.len() != 1 {
            problems.push(format!("expected one version of {name}, found {found:?}"));
        }
    }
    Ok(problems)
}

/// The library line is shared, so every profile must agree with `Cargo.lock`.
fn check_profiles(metadata: &Value, root: &Path) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    for entry in std::fs::read_dir(root.join("profiles"))? {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "toml") {
            continue;
        }
        let profile = Profile::load(&path).with_context(|| path.display().to_string())?;
        let name = profile.name();
        let engine = ("rave_engine", profile.profile.rave_engine.as_str());
        let crates = pins(&profile).into_iter().take(3).chain([engine]);
        for (dependency, expected) in crates {
            let found = versions(metadata, dependency)?;
            if found != [expected] {
                problems.push(format!(
                    "profile {name} pins {dependency} {expected}, but Cargo.lock has {found:?}"
                ));
            }
        }
        let engine_source = packages(metadata)?
            .iter()
            .find(|package| package["name"] == "rave_engine")
            .and_then(|package| package["source"].as_str())
            .unwrap_or_default();
        if !engine_source.ends_with(&format!("#{}", profile.library.unyt_app)) {
            problems.push(format!(
                "profile {name} pins unyt-app {}, but Cargo.lock has {engine_source}",
                profile.library.unyt_app
            ));
        }
    }
    Ok(problems)
}

/// Section 2 of the Phase 1 plan: which folders may depend on which.
fn check_folders(metadata: &Value, root: &Path) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    for package in packages(metadata)? {
        if !package["source"].is_null() {
            continue;
        }
        let name = package["name"].as_str().unwrap_or_default();
        let folder = folder_of(root, package["manifest_path"].as_str())?;
        for dependency in package["dependencies"].as_array().into_iter().flatten() {
            let target = dependency["name"].as_str().unwrap_or_default();
            // `path` is a directory, so add a file name for `folder_of` to drop.
            let path = dependency["path"]
                .as_str()
                .map(|p| format!("{p}/Cargo.toml"));
            let target_folder = match &path {
                Some(path) => Some(folder_of(root, Some(path))?),
                None => None,
            };
            if !allowed(name, &folder, target, target_folder.as_deref()) {
                problems.push(format!("{name} ({folder}/) must not depend on {target}"));
            }
            for (guarded, feature, _) in GUARDED {
                let features = dependency["features"].as_array().into_iter().flatten();
                let on = features.into_iter().any(|found| found == feature);
                if target == guarded && on && !may_enable(name, guarded) {
                    problems.push(format!(
                        "{name} must not enable the {feature} feature of {target}"
                    ));
                }
            }
            let dev = dependency["kind"] == "dev";
            if target == "hctk-test-harness" && !dev && folder != "tests" {
                problems.push(format!("{name} may use {target} in tests only"));
            }
        }
    }
    Ok(problems)
}

/// Everything that goes into a program, one crate to a line. Development dependencies are
/// left out.
pub fn tree(root: &Path, program: &str, format: &str, more: &[&str]) -> Result<String> {
    let output = Command::new(env!("CARGO"))
        .args(["tree", "--locked", "-p", program, "-e", "normal,build"])
        .args(["--prefix", "none", "--format", format])
        .args(more)
        .current_dir(root)
        .stderr(std::process::Stdio::inherit())
        .output()?;
    ensure!(output.status.success(), "cargo tree failed");
    Ok(String::from_utf8(output.stdout)?)
}

fn shipped_problems(program: &str, tree: &str) -> Result<Vec<String>> {
    let names: Vec<&str> = tree.lines().filter_map(|l| l.split(' ').next()).collect();
    // As below, this must not pass by finding nothing.
    ensure!(names.contains(&program), "no tree for {program}");
    let found = TEST_ONLY.iter().filter(|name| names.contains(name));
    Ok(found
        .map(|name| format!("{program} is shipped, and must not contain {name}"))
        .collect())
}

/// The features that the server really gets. The rule above reads only what each
/// manifest asks for, and one feature can also turn on another.
fn check_server(root: &Path) -> Result<Vec<String>> {
    server_problems(&tree(root, "hctk-mcp", FEATURES, &[])?)
}

fn server_problems(tree: &str) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    for (package, feature, _) in GUARDED {
        let name = format!("{package} ");
        let lines: Vec<&str> = tree.lines().filter(|l| l.starts_with(&name)).collect();
        // If the name changes, this must fail and not pass by finding nothing.
        ensure!(!lines.is_empty(), "hctk-mcp has no {package}");
        let on = lines.iter().any(|line| {
            let features = line.split('|').nth(1).unwrap_or_default();
            let features = features.trim_end_matches(" (*)");
            features.split(',').any(|found| found == feature)
        });
        if on {
            problems.push(format!("hctk-mcp gets the {feature} feature of {package}"));
        }
    }
    Ok(problems)
}

fn may_enable(name: &str, target: &str) -> bool {
    GUARDED
        .iter()
        .any(|(guarded, _, allowed)| *guarded == target && allowed.contains(&name))
}

/// The top-level folder of a workspace manifest.
fn folder_of(root: &Path, manifest: Option<&str>) -> Result<String> {
    let manifest = Path::new(manifest.context("no manifest path")?);
    let relative = manifest.strip_prefix(root)?;
    let first = relative.components().next().context("empty path")?;
    Ok(first.as_os_str().to_string_lossy().into_owned())
}

fn allowed(name: &str, folder: &str, target: &str, target_folder: Option<&str>) -> bool {
    if matches!(target, "rave_engine" | "zfuel") {
        return name == "hctk-unyt-types";
    }
    // It re-exports all of `rave_engine`, so naming it is as good as naming that.
    if target == "hctk-unyt-types" {
        return matches!(folder, "unyt" | "tests");
    }
    if target_folder == Some("tests") && folder != "tests" {
        return false;
    }
    let library = matches!(folder, "core" | "holochain" | "unyt");
    match target_folder {
        None => !(library && matches!(target, "rmcp" | "clap")),
        Some(target) => match folder {
            "core" => target == "core",
            "holochain" | "unyt" => target == "core" || target == folder,
            _ => true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{allowed, check_folders, may_enable, server_problems, shipped_problems};
    use serde_json::{json, Value};
    use std::path::Path;

    #[test]
    fn only_the_command_line_and_tests_may_enable_guarded_features() {
        for (name, admin, execute) in [
            ("hctk", true, true),
            ("hctk-test-harness", true, false),
            ("hctk-e2e", true, false),
            ("hctk-mcp", false, false),
            ("hctk-mcp-host", false, false),
            ("hctk-runtime", false, false),
            ("hctk-happ-manifest", false, false),
        ] {
            assert_eq!(may_enable(name, "hctk-conductor-client"), admin, "{name}");
            assert_eq!(may_enable(name, "hctk-approval"), execute, "{name}");
        }
    }

    #[test]
    fn a_guarded_feature_from_anywhere_is_reported() {
        let problems = |tree: &str| server_problems(tree).unwrap().len();
        let client = "hctk-conductor-client v0.1.0 (/w/core/conductor-client)";
        let approval = "hctk-approval v0.1.0 (/w/core/approval)";
        assert_eq!(
            problems(&format!("hctk-mcp v0.1.0|\n{client}|\n{approval}|")),
            0
        );
        assert_eq!(
            problems(&format!("{client}|\n{client}| (*)\n{approval}|")),
            0
        );
        assert_eq!(problems(&format!("{client}|admin\n{approval}|")), 1);
        assert_eq!(
            problems(&format!("{client}|admin,default (*)\n{approval}|")),
            1
        );
        assert_eq!(problems(&format!("{client}|\n{approval}|execute (*)")), 1);
        assert_eq!(problems(&format!("{client}|admin\n{approval}|execute")), 2);
        assert!(server_problems("hctk-mcp v0.1.0|").is_err());
        assert!(server_problems(&format!("{client}|")).is_err());
    }

    #[test]
    fn a_forbidden_feature_or_test_dependency_is_reported() {
        let problems = |target: &str, kind: Value, features: Value| {
            let metadata = json!({ "packages": [{
                "name": "hctk-mcp",
                "source": null,
                "manifest_path": "/w/interfaces/bin/hctk-mcp/Cargo.toml",
                "dependencies": [{
                    "name": target, "path": "/w/core/x", "kind": kind, "features": features,
                }],
            }]});
            check_folders(&metadata, Path::new("/w")).unwrap().len()
        };
        assert_eq!(problems("hctk-conductor-client", json!(null), json!([])), 0);
        let admin = json!(["admin"]);
        assert_eq!(problems("hctk-conductor-client", json!(null), admin), 1);
        let execute = json!(["execute"]);
        assert_eq!(problems("hctk-approval", json!(null), execute), 1);
        assert_eq!(problems("hctk-test-harness", json!("dev"), json!([])), 0);
        assert_eq!(problems("hctk-test-harness", json!(null), json!([])), 1);
    }

    #[test]
    fn test_code_in_a_shipped_program_is_reported() {
        let clean = "hctk v0.1.0 (/w/interfaces/bin/hctk)|\nhctk-ops v0.1.0 (/w/core/ops)|";
        let problems = |tree: &str| shipped_problems("hctk", tree).unwrap().len();
        assert_eq!(problems(clean), 0);
        let lab = format!("{clean}\nhctk-lab v0.1.0 (/w/tests/lab)|");
        assert_eq!(problems(&lab), 1);
        let both = format!("{lab}\nhctk-unyt-network v0.1.0 (/w/tests/unyt-network)| (*)");
        assert_eq!(problems(&both), 2);
        assert!(shipped_problems("hctk-mcp", clean).is_err());
    }

    #[test]
    fn folder_rules() {
        for (name, folder, target, target_folder, expected) in [
            ("hctk-ops", "core", "hctk-profile", Some("core"), true),
            ("hctk-ops", "core", "hctk-compat", Some("holochain"), false),
            ("hctk-compat", "holochain", "hctk-ops", Some("core"), true),
            (
                "hctk-ledger",
                "unyt",
                "hctk-compat",
                Some("holochain"),
                false,
            ),
            ("hctk-ledger", "unyt", "hctk-unyt-types", Some("unyt"), true),
            (
                "hctk-compat",
                "holochain",
                "hctk-cli-host",
                Some("interfaces"),
                false,
            ),
            ("hctk-compat", "holochain", "clap", None, false),
            ("hctk-ops", "core", "rmcp", None, false),
            ("hctk", "interfaces", "clap", None, true),
            ("hctk-unyt-types", "unyt", "rave_engine", None, true),
            ("hctk-ledger", "unyt", "rave_engine", None, false),
            ("hctk", "interfaces", "rave_engine", None, false),
            ("hctk-ledger", "unyt", "zfuel", None, false),
            (
                "hctk-ledger",
                "unyt",
                "hctk-conductor-client",
                Some("core"),
                true,
            ),
            ("hctk", "interfaces", "hctk-ledger", Some("unyt"), true),
            ("hctk", "interfaces", "hctk-unyt-types", Some("unyt"), false),
            ("hctk-ops", "core", "hctk-unyt-types", Some("unyt"), false),
            (
                "hctk-runtime",
                "holochain",
                "hctk-unyt-types",
                Some("unyt"),
                false,
            ),
            ("hctk-e2e", "tests", "hctk-unyt-types", Some("unyt"), true),
            (
                "hctk-lab",
                "tests",
                "hctk-unyt-network",
                Some("tests"),
                true,
            ),
            ("hctk", "interfaces", "hctk-lab", Some("tests"), false),
            ("xtask", "xtask", "hctk-lab", Some("tests"), false),
            ("hctk-ledger", "unyt", "hctk-lab", Some("tests"), false),
        ] {
            assert_eq!(
                allowed(name, folder, target, target_folder),
                expected,
                "{name} -> {target}"
            );
        }
    }
}
