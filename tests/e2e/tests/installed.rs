//! How an installed copy finds its files, what it tells an MCP client, and the templates in
//! `contrib/isolation`. No conductor runs here.

use hctk_e2e::{hctk, index, installed, program, root, CliOutput, McpClient};
use holo_hash::DnaHash;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

const SHIPPED: &str = "profiles/unyt-1.0.toml";
const INSTALLED_PROFILE: &str = "/etc/hctk/profiles/unyt-rehearsal.toml";

fn template(name: &str) -> String {
    std::fs::read_to_string(root().join("contrib/isolation").join(name)).unwrap()
}

/// What is left without the comments.
fn rules(text: &str) -> Vec<&str> {
    let lines = text.lines().map(str::trim);
    lines
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

/// Copies the shipped profile, with a change.
fn copy_profile(to: &Path, from: &str, with: &str) {
    let text = std::fs::read_to_string(root().join(SHIPPED)).unwrap();
    assert!(text.contains(from), "{from}");
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::write(to, text.replace(from, with)).unwrap();
}

#[test]
fn a_profile_in_the_current_directory_is_never_used() {
    let dir = tempfile::tempdir().unwrap();
    let hostile = dir.path().join("hostile");
    // It parses, and names another app. A refusal to read it would prove less.
    copy_profile(
        &hostile.join(SHIPPED),
        "holochain = \"0.7.3\"",
        "holochain = \"6.6.6\"",
    );
    std::fs::create_dir(hostile.join(".hctk")).unwrap();
    std::fs::copy(index(), hostile.join(".hctk/docs-index.json")).unwrap();
    let below = hostile.join("a/b");
    std::fs::create_dir_all(&below).unwrap();
    let home = dir.path().join("home");
    let trusted = dir.path().join("trusted");
    copy_profile(&trusted.join(SHIPPED), "0.7.3", "0.7.3");

    for cwd in [&hostile, &below] {
        for name in ["hctk", "hctk-mcp"] {
            let run = |trust: bool, installed_copy: bool| {
                let mut command = installed(name, cwd, &home);
                if trust {
                    command.env("HCTK_HOME", &trusted);
                }
                if !installed_copy {
                    command.env_remove("HCTK_INSTALLED");
                }
                let arguments = match name {
                    "hctk" => &["compat", "check"][..],
                    _ => &["serve", "docs"],
                };
                let output = CliOutput::of(command.args(arguments));
                format!("{}{}", output.stdout, output.stderr)
            };
            // A checkout does look around it, so the test can tell the two apart.
            let checkout = run(false, false);
            assert!(
                name == "hctk-mcp" || checkout.contains("6.6.6"),
                "{checkout}"
            );
            let alone = run(false, true);
            assert!(alone.contains("no profile named `unyt-1.0`"), "{alone}");
            assert!(!alone.contains(hostile.to_str().unwrap()), "{alone}");
            let trusted = run(true, true);
            assert!(!trusted.contains("6.6.6"), "{trusted}");
            assert!(!trusted.contains("no profile named"), "{trusted}");
            // Nor is an index taken from here.
            if name == "hctk-mcp" {
                assert!(trusted.contains("hctk index build"), "{trusted}");
            }
        }
    }
}

#[test]
fn an_installed_copy_refuses_a_relative_home() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = installed("hctk", dir.path(), dir.path());
    let output = CliOutput::of(command.env("HCTK_HOME", ".").args(["compat", "check"]));
    assert_ne!(output.exit_code, 0);
    assert!(output.stderr.contains("absolute"), "{}", output.stderr);
}

/// Starts exactly what is printed, from another directory and without this environment.
#[test]
fn a_client_can_start_what_mcp_config_prints() {
    let dir = tempfile::tempdir().unwrap();
    // The space must survive a shell.
    let profile = dir.path().join("my profiles/unyt.toml");
    copy_profile(&profile, "0.7.3", "0.7.3");
    let print = |client: &str| {
        let index = index();
        let arguments = ["mcp-config", "docs", "--client", client, "--profile"];
        let paths = [
            profile.to_str().unwrap(),
            "--index",
            index.to_str().unwrap(),
        ];
        let output = hctk(&[&arguments[..], &paths].concat(), &[]);
        assert_eq!((output.exit_code, output.stderr.as_str()), (0, ""));
        output.stdout
    };

    let desktop: Value = serde_json::from_str(&print("claude-desktop")).unwrap();
    let entry = &desktop["mcpServers"]["hctk-docs-sandbox"];
    assert_eq!(entry["command"], program("hctk-mcp").to_str().unwrap());
    let arguments = entry["args"].as_array().unwrap();
    let mut from_desktop = Command::new(entry["command"].as_str().unwrap());
    from_desktop.args(arguments.iter().map(|word| word.as_str().unwrap()));

    let code = print("claude-code");
    let command = code.strip_prefix("claude mcp add hctk-docs-sandbox -- ");
    let mut from_code = Command::new("sh");
    from_code.args(["-c", &format!("exec {}", command.unwrap())]);

    for command in [&mut from_desktop, &mut from_code] {
        let command = command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .current_dir("/");
        let mut mcp = McpClient::launch(command);
        let found = mcp.call("docs_lookup", json!({ "symbol": "create_entry" }));
        assert!(found.is_ok(), "{found:?}");
        assert!(mcp.close());
    }
}

#[test]
fn a_bundle_names_the_server_by_its_absolute_path() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("dist");
    let manifest = dir.path().join("fixture.yaml");
    let text = std::fs::read_to_string(root().join("fixtures/manifests/fixture.yaml")).unwrap();
    let hash = DnaHash::from_raw_32(vec![7; 32]).to_string();
    std::fs::write(&manifest, text.replace("DNA_HASH", &hash)).unwrap();
    let profile = root().join("fixtures/spike-happ/profile.toml");
    let paths = [&manifest, &out, &profile].map(|path| path.to_str().unwrap());
    let built = hctk(
        &[
            "happ",
            "build",
            paths[0],
            paths[1],
            "--json",
            "--profile",
            paths[2],
        ],
        &[],
    );
    assert_eq!(built.exit_code, 0, "{}", built.stdout);
    let config = PathBuf::from(built.json()["result"]["client_config"].as_str().unwrap());
    let config: Value = serde_json::from_str(&std::fs::read_to_string(config).unwrap()).unwrap();
    let servers = config["mcpServers"].as_object().unwrap();
    let entry = servers.values().next().unwrap();
    assert_eq!(entry["command"], program("hctk-mcp").to_str().unwrap());

    // `mcp-config` gives the same entry for it.
    let same = hctk(
        &[
            "mcp-config",
            "happ",
            "--client",
            "claude-desktop",
            "--bundle",
            paths[1],
            "--profile",
            paths[2],
        ],
        &[],
    );
    assert_eq!(same.json(), config, "{}", same.stderr);
}

#[test]
fn the_isolation_templates_agree_with_each_other_and_with_mcp_config() {
    let sudoers = template("sudoers");
    let [rule] = rules(&sudoers)[..] else {
        panic!("expected one rule in {sudoers}");
    };
    let command = rule
        .strip_prefix("assistant ALL = (hctk) NOPASSWD: ")
        .unwrap();
    // Each of these would let the assistant choose part of the command.
    assert!(
        !rule.contains(['*', '?', '[', '!', '\\', '^', ',']),
        "{rule}"
    );
    assert!(
        command.starts_with("/usr/local/bin/hctk-mcp serve "),
        "{command}"
    );

    let dir = tempfile::tempdir().unwrap();
    let profile = dir
        .path()
        .canonicalize()
        .unwrap()
        .join("unyt-rehearsal.toml");
    copy_profile(&profile, "0.7.3", "0.7.3");
    let profile = profile.to_str().unwrap();
    let printed = hctk(
        &[
            "mcp-config",
            "unyt",
            "--client",
            "claude-code",
            "--sudo-user",
            "hctk",
            "--command",
            "/usr/local/bin/hctk-mcp",
            "--profile",
            profile,
        ],
        &[],
    );
    let printed_command = printed.stdout.trim_end().split_once(" -- sudo -n -u hctk ");
    let printed_command = printed_command.unwrap().1;
    assert_eq!(printed_command.replace(profile, INSTALLED_PROFILE), command);
    assert!(
        printed.stderr.contains(printed_command),
        "{}",
        printed.stderr
    );
    // The copy in a temporary directory belongs to this user.
    let warning = format!("{profile} is not safe behind sudo");
    assert!(printed.stderr.contains(&warning), "{}", printed.stderr);

    let firewall = template("isolation.nft");
    let firewall = rules(&firewall);
    assert!(!firewall.iter().any(|line| line.contains("flush")));
    assert!(firewall.contains(&"define admin_port = 4444"));
    let tables = firewall.iter().filter(|line| line.contains("table "));
    for table in tables {
        assert!(table.contains("table inet hctk_isolation"), "{table}");
    }
    let refresh = template("hctk-token-refresh.service");
    let start =
        format!("ExecStart=/usr/local/bin/hctk token refresh 4444 --profile {INSTALLED_PROFILE}");
    assert!(rules(&refresh).contains(&start.as_str()), "{refresh}");
    assert!(rules(&refresh).contains(&"User=hctk"), "{refresh}");
}

#[test]
fn status_lists_every_profile_even_one_that_cannot_be_used() {
    let dir = tempfile::tempdir().unwrap();
    copy_profile(&dir.path().join(SHIPPED), "0.7.3", "0.7.3");
    std::fs::write(dir.path().join("profiles/broken.toml"), "not a profile").unwrap();
    let mut command = installed("hctk", dir.path(), &dir.path().join("home"));
    command.env("HCTK_HOME", dir.path());
    let output = CliOutput::of(command.args(["status", "--json"]));
    assert_eq!(output.exit_code, 0, "{}", output.stdout);
    let profiles = output.json()["result"]["profiles"]
        .as_array()
        .unwrap()
        .clone();
    let token = |name: &str| {
        let mut found = profiles.iter().filter(|line| line["profile"] == name);
        found.next().map(|line| line["token"].clone())
    };
    assert_eq!(token("unyt-1.0"), Some(json!("no_credentials")));
    assert_eq!(token("broken"), Some(json!("unusable")));
}
