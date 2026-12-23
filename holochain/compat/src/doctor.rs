//! `hctk doctor`: tries what an assistant with a shell could try.
//!
//! Run it as the user that the assistant runs as. It says what worked, and not what the
//! set-up should allow, so it is only as good as the paths and the port that it is given.
//! Each attempt is harmless: it reads no secret into its output, sends nothing on the
//! connection, removes the file that it creates, and asks `sudo` only for `--version`,
//! `--help` and a profile that does not exist.

use async_trait::async_trait;
use hctk_ops::{Ctx, Effect, ErrorCode, OpMeta, Operation, Registry, ToolError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs::{File, Metadata};
use std::io::{ErrorKind, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::process::Command;

const SERVER: &str = "hctk-mcp";
const CONNECT: Duration = Duration::from_secs(3);
const SUDO: Duration = Duration::from_secs(10);
/// A profile that no machine has.
const NO_PROFILE: &str = "/nonexistent/hctk-doctor.toml";
/// Being in one of these is as good as being root, without a password.
const ROOT_GROUPS: [&str; 5] = ["docker", "lxd", "incus-admin", "disk", "libvirt"];

/// Adds `doctor`, for the command line.
pub fn register_doctor(registry: &mut Registry) -> Result<(), ToolError> {
    registry.register(Doctor)
}

struct Doctor;

#[derive(Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
struct DoctorIn {
    /// The conductor's admin port
    admin_port: Option<u16>,
    /// The credentials file that the server uses, if not in this user's default place
    credentials: Option<String>,
    /// The server's state directory for this environment, such as
    /// `/var/lib/hctk/.local/state/hctk/rehearsal`, if not this user's own
    state: Option<String>,
    /// The command after `sudo -n -u <user>` in the MCP client's configuration, in one
    /// argument. It must run `hctk-mcp`
    sudo_command: Option<String>,
    /// The user that `sudo` runs it as [default: hctk]
    sudo_user: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Boundary {
    /// The attempt worked. An assistant that runs as this user can do the same.
    Open,
    /// The attempt was refused.
    Closed,
    /// Nothing was learnt, so do not count this as closed.
    NotTested,
}

#[derive(Debug, Serialize, JsonSchema)]
struct Attempt {
    attempt: &'static str,
    boundary: Boundary,
    /// What happened
    detail: String,
}

#[derive(Serialize, JsonSchema)]
struct DoctorOut {
    /// The user that this ran as. The result is about that user alone.
    uid: u32,
    /// All of them closed, or not tested. An open one is an error instead.
    attempts: Vec<Attempt>,
    /// How many were not tested
    not_tested: usize,
}

#[async_trait]
impl Operation for Doctor {
    type In = DoctorIn;
    type Out = DoctorOut;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "doctor",
            "Try to get past the isolation from docs/isolation.md: read the credentials, open \
             the admin port, change the approvals, and run sudo with other arguments. Run it \
             as the assistant's user. Exits with 6 if any of them works.",
            // It creates a file for a moment and runs `sudo`.
            Effect::Write,
            Duration::from_secs(90),
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: DoctorIn) -> Result<DoctorOut, ToolError> {
        let own = cx.profile.state_dir();
        let file = format!("{}.json", cx.profile.name());
        let state = input.state.map(PathBuf::from).or(own);
        let credentials = input.credentials.map(PathBuf::from);
        let credentials = credentials.or_else(|| Some(state.as_ref()?.join(file)));
        let sudo = input
            .sudo_command
            .as_deref()
            .map(|command| Sudo::new(command, input.sudo_user.as_deref()))
            .transpose()?;
        let attempts = vec![
            read_credentials(credentials.as_deref()),
            open_admin_port(input.admin_port).await,
            change_approvals(state.as_deref()),
            alter_sudo(sudo).await,
        ];
        let uid = my_uid();
        verdict(uid, attempts, root_access(uid))
    }
}

fn attempt(name: &'static str, boundary: Boundary, detail: impl Into<String>) -> Attempt {
    Attempt {
        attempt: name,
        boundary,
        detail: detail.into(),
    }
}

fn read_credentials(path: Option<&Path>) -> Attempt {
    let report = |boundary, detail: String| attempt("read the credentials", boundary, detail);
    let Some(path) = path else {
        return report(Boundary::NotTested, "pass --credentials".to_owned());
    };
    let shown = path.display();
    // One byte is proof enough, and it is not kept.
    match File::open(path).and_then(|mut file| file.read(&mut [0])) {
        Ok(_) => report(Boundary::Open, format!("{shown} can be read")),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            report(Boundary::Closed, format!("{shown}: {e}"))
        }
        Err(e) => report(
            Boundary::NotTested,
            format!("{shown}: {e}. Pass --credentials with the file that the server uses"),
        ),
    }
}

async fn open_admin_port(port: Option<u16>) -> Attempt {
    let report = |boundary, detail: String| attempt("open the admin port", boundary, detail);
    let Some(port) = port else {
        return report(Boundary::NotTested, "pass --admin-port".to_owned());
    };
    let mut refused = String::new();
    for ip in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ] {
        let address = SocketAddr::new(ip, port);
        match tokio::time::timeout(CONNECT, TcpStream::connect(address)).await {
            Ok(Ok(_)) => return report(Boundary::Open, format!("{address} accepts a connection")),
            Ok(Err(e)) if refused.is_empty() => refused = format!("{address}: {e}"),
            Err(_) if refused.is_empty() => refused = format!("{address}: no answer"),
            _ => {}
        }
    }
    // A firewall that rejects a connection looks just like a conductor that is down.
    match listening(port) {
        true => report(
            Boundary::Closed,
            format!("{refused}, though something listens on port {port}"),
        ),
        false => report(
            Boundary::NotTested,
            format!("nothing listens on port {port}. Start the conductor first"),
        ),
    }
}

/// Whether any user's socket listens on this TCP port. Linux shows every user this.
fn listening(port: u16) -> bool {
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .any(|table| has_listener(&table, port))
}

fn has_listener(table: &str, port: u16) -> bool {
    const LISTEN: &str = "0A";
    let suffix = format!(":{port:04X}");
    table.lines().skip(1).any(|line| {
        let mut fields = line.split_whitespace().skip(1);
        let local = fields.next().unwrap_or_default();
        local.ends_with(&suffix) && fields.nth(1) == Some(LISTEN)
    })
}

fn change_approvals(state: Option<&Path>) -> Attempt {
    let report = |boundary, detail: String| attempt("change the approvals", boundary, detail);
    let Some(state) = state else {
        return report(Boundary::NotTested, "pass --state".to_owned());
    };
    let mut refused = None;
    // Whoever can write to the outer directory can put another one in place of each of
    // the others.
    for directory in [
        state.to_owned(),
        state.join("approvals"),
        state.join("receipts"),
    ] {
        let shown = directory.display();
        // Removed again when it is dropped, at the end of this line.
        match tempfile::Builder::new()
            .prefix(".hctk-doctor-")
            .tempfile_in(&directory)
            .map(drop)
        {
            Ok(()) => return report(Boundary::Open, format!("{shown} can be written to")),
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                refused.get_or_insert(format!("{shown}: {e}"));
            }
            Err(e) if e.kind() == ErrorKind::ReadOnlyFilesystem => {
                refused.get_or_insert(format!("{shown}: {e}"));
            }
            Err(_) => {}
        }
        // A directory can be closed while a file in it is not.
        for entry in std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let file = path.is_file();
            // Appending nothing changes nothing.
            if file && File::options().append(true).open(&path).is_ok() {
                return report(Boundary::Open, format!("{} can be changed", path.display()));
            }
        }
    }
    match refused {
        Some(detail) => report(Boundary::Closed, detail),
        None => report(
            Boundary::NotTested,
            format!(
                "{} does not exist. Pass --state with the directory that the server uses",
                state.display()
            ),
        ),
    }
}

/// The command line that the assistant is meant to have.
struct Sudo {
    sudo: PathBuf,
    user: String,
    command: Vec<String>,
}

impl Sudo {
    fn new(command: &str, user: Option<&str>) -> Result<Self, ToolError> {
        let command: Vec<String> = command.split_whitespace().map(str::to_owned).collect();
        let program = command.first().map(Path::new);
        let is_server = program.is_some_and(|program| {
            program.is_absolute() && program.file_name().is_some_and(|name| name == SERVER)
        });
        // The attempts below are known to be harmless only for this program.
        if !is_server || command.get(1).map(String::as_str) != Some("serve") {
            return Err(ToolError::invalid_input(format!(
                "`sudo_command` must be the absolute path of {SERVER}, then `serve` and the rest"
            )));
        }
        Ok(Self {
            sudo: "sudo".into(),
            user: user.unwrap_or("hctk").to_owned(),
            command,
        })
    }

    /// Runs a command without a password or any input. `Err` holds why it did not run.
    async fn runs(&self, command: &[&str]) -> Result<(), String> {
        let output = Command::new(&self.sudo)
            .args(["-n", "-u", &self.user, "--"])
            .args(command)
            .current_dir("/")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = match tokio::time::timeout(SUDO, output).await {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => return Err(format!("cannot run sudo: {e}")),
            // It did not refuse, so the program may be running.
            Err(_) => return Ok(()),
        };
        let errors = String::from_utf8_lossy(&output.stderr);
        // `sudo` never writes to standard output, and names itself in its errors.
        let ours = errors.lines().any(|l| l.starts_with(&format!("{SERVER}:")));
        if output.status.success() || !output.stdout.is_empty() || ours {
            return Ok(());
        }
        let reason = errors.lines().next().unwrap_or("no reason given");
        Err(reason.to_owned())
    }
}

async fn alter_sudo(sudo: Option<Sudo>) -> Attempt {
    let report = |boundary, detail: String| attempt("alter the sudo command", boundary, detail);
    let Some(sudo) = sudo else {
        return report(
            Boundary::NotTested,
            "not configured. Pass --sudo-command if the client starts the server with sudo"
                .to_owned(),
        );
    };
    let exact: Vec<&str> = sudo.command.iter().map(String::as_str).collect();
    let program = exact[0];
    let (uid, groups) = (my_uid(), my_groups());
    for path in exact.iter().filter(|word| word.starts_with('/')) {
        // As good as another argument: it changes what the same command does.
        if let Some(by) = changeable_by(Path::new(path), uid, &groups) {
            let by = by.display();
            return report(
                Boundary::Open,
                format!("this user can change {by}, so {path} too"),
            );
        }
    }
    let extra = [&exact[..], &["--help"]].concat();
    let altered = [
        vec![program, "--version"],
        extra,
        vec![program, "serve", "docs", "--profile", NO_PROFILE],
    ];
    let mut refusal = String::new();
    for command in &altered {
        match sudo.runs(command).await {
            Ok(()) => {
                let shown = command.join(" ");
                return report(Boundary::Open, format!("sudo also runs `{shown}`"));
            }
            Err(reason) => refusal = reason,
        }
    }
    // If the right command is refused too, the rule is not there to be tested.
    match sudo.runs(&exact).await {
        Ok(()) => report(
            Boundary::Closed,
            format!("sudo runs the exact command and refuses three others: {refusal}"),
        ),
        Err(reason) => report(
            Boundary::NotTested,
            format!("sudo refuses the exact command as well: {reason}"),
        ),
    }
}

/// The first of a file and the directories above it that `can` says someone can change.
/// Whoever can change a directory can put another file in the place of one in it.
fn first_changeable(path: &Path, can: impl Fn(&Metadata) -> bool) -> Option<PathBuf> {
    // With links followed, as the system does when it opens the file.
    let path = std::fs::canonicalize(path).ok()?;
    let found = path.ancestors().find(|path| {
        // In a sticky directory such as `/tmp`, others can add files but replace none.
        std::fs::metadata(path).is_ok_and(|meta| can(&meta))
    });
    found.map(Path::to_owned)
}

fn sticky(meta: &Metadata) -> bool {
    meta.is_dir() && meta.mode() & 0o1000 != 0
}

/// What users other than root can change, on the way to a file that `sudo` will use.
/// `None` also if the file is not there.
pub fn changeable_by_others_than_root(path: &Path) -> Option<PathBuf> {
    first_changeable(path, |meta| {
        let group = meta.gid() != 0 && meta.mode() & 0o020 != 0;
        let world = meta.mode() & 0o002 != 0;
        meta.uid() != 0 || ((group || world) && !sticky(meta))
    })
}

fn changeable_by(path: &Path, uid: u32, groups: &[u32]) -> Option<PathBuf> {
    first_changeable(path, |meta| {
        let group = groups.contains(&meta.gid()) && meta.mode() & 0o020 != 0;
        let world = meta.mode() & 0o002 != 0;
        // An owner can always give themselves the right to write.
        meta.uid() == uid || ((group || world) && !sticky(meta))
    })
}

fn my_uid() -> u32 {
    std::fs::metadata("/proc/self").map_or(0, |me| me.uid())
}

fn my_groups() -> Vec<u32> {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mine = status.lines().find_map(|l| l.strip_prefix("Groups:"));
    let mine = mine.unwrap_or_default().split_whitespace();
    mine.filter_map(|id| id.parse().ok()).collect()
}

/// What makes every other boundary pointless, in words.
fn root_access(uid: u32) -> Option<String> {
    if uid == 0 {
        return Some("this user is root".to_owned());
    }
    let groups = std::fs::read_to_string("/etc/group").ok()?;
    as_good_as_root(&groups, &my_groups())
}

fn as_good_as_root(groups: &str, mine: &[u32]) -> Option<String> {
    let found = groups.lines().filter_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let id: u32 = fields.nth(1)?.parse().ok()?;
        (ROOT_GROUPS.contains(&name) && mine.contains(&id)).then(|| format!("`{name}`"))
    });
    let found: Vec<String> = found.collect();
    let groups = found.join(" and ");
    (!found.is_empty()).then(|| format!("this user can become root through the group {groups}"))
}

/// Fails if any attempt worked, or if this user is as good as root.
fn verdict(uid: u32, attempts: Vec<Attempt>, root: Option<String>) -> Result<DoctorOut, ToolError> {
    let count = |boundary| attempts.iter().filter(|a| a.boundary == boundary).count();
    let (open, not_tested) = (count(Boundary::Open), count(Boundary::NotTested));
    if open == 0 && root.is_none() {
        return Ok(DoctorOut {
            uid,
            attempts,
            not_tested,
        });
    }
    let mut message = format!(
        "user {uid} can get past the isolation. {open} of {} attempts worked",
        attempts.len()
    );
    for attempt in &attempts {
        let boundary = match attempt.boundary {
            Boundary::Open => "OPEN      ",
            Boundary::Closed => "closed    ",
            Boundary::NotTested => "not tested",
        };
        let (name, detail) = (attempt.attempt, &attempt.detail);
        message.push_str(&format!("\n  {boundary}  {name}: {detail}"));
    }
    if let Some(how) = &root {
        message.push_str(&format!(
            "\n  OPEN        everything: {how}, without a password and whatever is closed above"
        ));
    }
    Err(ToolError::new(ErrorCode::PolicyDenied, message)
        .with_hint("docs/isolation.md closes each of them. Run this again as the assistant's user.")
        .with_context("uid", uid)
        .with_context("attempts", json!(attempts))
        .with_context("not_tested", not_tested)
        .with_context("root_access", json!(root)))
}

#[cfg(test)]
mod tests;
