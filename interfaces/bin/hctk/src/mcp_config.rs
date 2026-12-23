//! `hctk mcp-config`: what to give an MCP client so that it starts a server.
//!
//! It prints only the command or the JSON, so that it can be copied or piped. Everything
//! else goes to standard error.

use crate::{server, Access};
use clap::{value_parser, Arg, ArgMatches, Command};
use hctk_cli_host::{failure, Outcome};
use hctk_compat::changeable_by_others_than_root;
use hctk_happ_manifest::Bundle;
use hctk_ops::{Ctx, ToolError};
use hctk_profile::{Profile, DEFAULT_PROFILE};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const NAME: &str = "mcp-config";
const CLAUDE_CODE: &str = "claude-code";
const CLAUDE_DESKTOP: &str = "claude-desktop";

pub fn command() -> Command {
    let path = |name: &'static str, help: &'static str| {
        Arg::new(name)
            .long(name)
            .value_name("PATH")
            .value_parser(value_parser!(PathBuf))
            .help(help)
    };
    Command::new(NAME)
        .about("Print what an MCP client needs to start a server, with absolute paths")
        .arg(
            Arg::new("server")
                .value_name("SERVER")
                .value_parser(["docs", "runtime", "unyt", "agreements", "happ"])
                .default_value("unyt")
                .help("The group of tools to serve"),
        )
        .arg(
            Arg::new("client")
                .long("client")
                .required(true)
                .value_parser([CLAUDE_CODE, CLAUDE_DESKTOP])
                .help("A `claude mcp add` command, or a JSON entry for the desktop app"),
        )
        .arg(
            Arg::new("sudo-user")
                .long("sudo-user")
                .value_name("USER")
                .help("Start the server as this user, as docs/isolation.md describes"),
        )
        .arg(path(
            "command",
            "The hctk-mcp program, if not the one beside this one",
        ))
        .arg(path(
            "credentials",
            "The credentials file, if not in the default place of the server's user",
        ))
        .arg(path("bundle", "Directory of the bundle. For `happ`"))
        .arg(path(
            "templates",
            "Directory of templates. For `agreements`",
        ))
}

pub fn run(outer: &ArgMatches, matches: &ArgMatches, json: bool) -> Outcome {
    match entry(outer, matches) {
        Ok(entry) => entry.outcome(matches, json),
        Err(error) => failure(&error, json),
    }
}

/// How a client starts one server.
struct Entry {
    name: String,
    command: String,
    args: Vec<String>,
    warnings: Vec<String>,
}

fn entry(outer: &ArgMatches, matches: &ArgMatches) -> Result<Entry, ToolError> {
    let text = |name: &str| matches.get_one::<String>(name).map(String::as_str);
    let server = text("server").unwrap_or_default();
    let given = |name: &str, servers: &[&str]| match matches.get_one::<PathBuf>(name) {
        Some(_) if !servers.contains(&server) => Err(ToolError::invalid_input(format!(
            "`{server}` does not take --{name}"
        ))),
        path => path.map(|path| absolute(path)).transpose(),
    };
    let needed = |name: &str, path: Option<String>| {
        path.ok_or_else(|| ToolError::invalid_input(format!("`{server}` needs --{name}")))
    };
    let credentials = given("credentials", &["runtime", "unyt", "happ"])?;
    let bundle = given("bundle", &["happ"])?;
    let templates = given("templates", &["agreements"])?;

    let profile = Access::given(outer).profile;
    let profile = if profile.is_empty() {
        DEFAULT_PROFILE
    } else {
        &profile
    };
    let cx = Ctx::new(Profile::resolve(profile)?);
    let mut name = format!("hctk-{server}-{}", cx.profile.environment());
    let mut args = vec!["serve".to_owned(), server.to_owned()];
    let mut add = |flag: &str, value: String| args.extend([format!("--{flag}"), value]);
    match server {
        "happ" => {
            let directory = needed("bundle", bundle)?;
            let bundle = Bundle::load(Path::new(&directory))?;
            bundle.check_profile(&cx)?;
            name = bundle.server_name(&cx);
            add("bundle", directory);
        }
        "agreements" => add("templates", needed("templates", templates)?),
        "docs" => {
            if let Some(index) = outer.get_one::<PathBuf>("index") {
                add("index", absolute(index)?);
            }
        }
        _ => {}
    }
    add("profile", Profile::portable_name(profile)?);
    if let Some(credentials) = credentials {
        add("credentials", credentials);
    }
    let program = match matches.get_one::<PathBuf>("command") {
        Some(path) => absolute(path)?,
        None => utf8(server::find()?)?,
    };
    let Some(user) = text("sudo-user") else {
        return Ok(Entry {
            name,
            command: program,
            args,
            warnings: Vec::new(),
        });
    };

    // Whoever can change one of these files decides what `sudo` runs as that user.
    let files = std::iter::once(&program).chain(&args);
    let files = files.map(Path::new).filter(|path| path.is_absolute());
    let mut warnings: Vec<String> = files
        .filter_map(|path| Some((path, changeable_by_others_than_root(path)?)))
        .map(|(path, by)| {
            let (path, by) = (path.display(), by.display());
            format!(
                "{path} is not safe behind sudo: users other than root can change {by}. \
                 Install it as root first, for example in /usr/local/bin and /etc/hctk."
            )
        })
        .collect();
    let line = std::iter::once(&program).chain(&args);
    let line: Vec<&str> = line.map(String::as_str).collect();
    warnings.push(format!(
        "sudoers must allow exactly this for {user}: {}",
        line.join(" ")
    ));
    let mut through_sudo = ["-n", "-u", user].map(str::to_owned).to_vec();
    through_sudo.push(program.clone());
    through_sudo.append(&mut args);
    Ok(Entry {
        name,
        command: "sudo".to_owned(),
        args: through_sudo,
        warnings,
    })
}

/// Makes a path absolute without reading it, because it may belong to another user.
fn absolute(path: &Path) -> Result<String, ToolError> {
    let path = std::path::absolute(path)
        .map_err(|e| ToolError::invalid_input(format!("{}: {e}", path.display())))?;
    utf8(path)
}

fn utf8(path: PathBuf) -> Result<String, ToolError> {
    path.into_os_string().into_string().map_err(|path| {
        ToolError::invalid_input(format!("{} is not UTF-8", path.to_string_lossy()))
    })
}

impl Entry {
    fn outcome(&self, matches: &ArgMatches, json: bool) -> Outcome {
        let desktop = json!({ "mcpServers": { &self.name: {
            "command": self.command, "args": self.args,
        }}});
        let is_desktop = matches
            .get_one::<String>("client")
            .is_some_and(|client| client == CLAUDE_DESKTOP);
        let text = match is_desktop {
            true => format!("{desktop:#}"),
            false => self.claude_code(),
        };
        let stdout = match json {
            true => json!({
                "name": self.name, "command": self.command, "args": self.args,
                "text": Value::from(text), "warnings": self.warnings,
            })
            .to_string(),
            false => text,
        };
        let notes = self.warnings.iter().filter(|_| !json);
        Outcome {
            stdout: format!("{stdout}\n"),
            stderr: notes.map(|note| format!("note: {note}\n")).collect(),
            exit_code: 0,
        }
    }

    fn claude_code(&self) -> String {
        let words = [&self.command].into_iter().chain(&self.args);
        let words: Vec<String> = words.map(|word| quoted(word)).collect();
        format!(
            "claude mcp add {} -- {}",
            quoted(&self.name),
            words.join(" ")
        )
    }
}

/// One word for a POSIX shell.
fn quoted(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::quoted;

    #[test]
    fn a_word_survives_the_shell() {
        for word in [
            "/a/b-c.toml",
            "",
            "a b",
            "it's",
            "$HOME",
            "`x`",
            "a\"b",
            "*",
            "~/x",
        ] {
            let script = format!("printf %s {}", quoted(word));
            let output = std::process::Command::new("sh")
                .args(["-c", &script])
                .output()
                .unwrap();
            assert_eq!(String::from_utf8(output.stdout).unwrap(), word);
        }
    }
}
