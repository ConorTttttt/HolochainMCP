//! Drives the built `hctk` and `hctk-mcp` programs as a user and a client would.

mod notes;
mod setup;
mod terminal;

pub use hctk_unyt_network::{
    amount, root, until, unyt_file, Exchange, LoneAgent, UnytAgent, UnytNetwork, LANE, RULES,
    SERVICE_UNIT, UNYT_ROLE, UNYT_ZOME,
};
pub use notes::{refused, Files, Notes, PASSPHRASE};
pub use setup::{assert_hides_secrets, Setup, TIMEOUT, ZOME};
pub use terminal::Terminal;

use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::OnceLock;
use std::thread::JoinHandle;
use std::time::Duration;

const REPLY_DEADLINE: Duration = Duration::from_secs(30);

/// The path of a program in this workspace, built if it is out of date.
pub fn program(name: &str) -> PathBuf {
    static BUILT: OnceLock<()> = OnceLock::new();
    BUILT.get_or_init(|| build().expect("the programs build"));
    // This test runs from `<target>/<profile>/deps`.
    let test = std::env::current_exe().expect("test path");
    let path = test
        .ancestors()
        .nth(2)
        .expect("target directory")
        .join(name);
    assert!(path.is_file(), "{} is missing", path.display());
    path
}

/// Builds both programs, once for each nextest run. Every test is its own process, and
/// they would otherwise all wait for each other to find that nothing changed.
fn build() -> std::io::Result<()> {
    let test = std::env::current_exe()?;
    let stamp = test.with_file_name("hctk-e2e-built");
    let mut stamp = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(stamp)?;
    // Held until the build ends. Closing the file unlocks it.
    stamp.lock()?;
    let run = std::env::var("NEXTEST_RUN_ID").ok();
    let mut last = String::new();
    stamp.read_to_string(&mut last)?;
    if run.as_ref().is_some_and(|run| *run == last) {
        return Ok(());
    }
    // One at a time. Cargo would otherwise give the server the admin feature that the
    // command line asks for, and the tests would run another program than users do.
    for package in ["hctk", "hctk-mcp"] {
        let status = Command::new(env!("CARGO"))
            .args(["build", "--locked", "--quiet", "-p", package])
            .current_dir(root())
            .status()?;
        assert!(status.success(), "{package} did not build");
    }
    stamp.set_len(0)?;
    stamp.rewind()?;
    stamp.write_all(run.unwrap_or_default().as_bytes())
}

/// The built index. Tests do not build it, because that may need the network.
pub fn index() -> PathBuf {
    let path = root().join(".hctk/docs-index.json");
    assert!(
        path.is_file(),
        "no documentation index: run `cargo xtask index build` first"
    );
    path
}

fn command(name: &str) -> Command {
    let mut command = Command::new(program(name));
    command
        .env("HCTK_HOME", root())
        .env_remove("HCTK_PROFILE")
        .env("HCTK_DOCS_INDEX", index());
    command
}

/// An installed copy as the system or an MCP client starts it: from `directory`, with only
/// `HOME`, `PATH` and what the caller adds.
pub fn installed(name: &str, directory: &Path, home: &Path) -> Command {
    let mut command = Command::new(program(name));
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("HCTK_INSTALLED", "1")
        .current_dir(directory);
    command
}

pub struct CliOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CliOutput {
    /// Runs a program to its end, with no input.
    pub fn of(command: &mut Command) -> Self {
        let output = command.stdin(Stdio::null()).output().expect("it runs");
        Self {
            exit_code: output.status.code().expect("an exit code"),
            stdout: String::from_utf8(output.stdout).expect("UTF-8"),
            stderr: String::from_utf8(output.stderr).expect("UTF-8"),
        }
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("{e}\n{}\n{}", self.stdout, self.stderr))
    }
}

/// Runs `hctk`, with extra environment variables.
pub fn hctk(args: &[&str], env: &[(&str, &str)]) -> CliOutput {
    CliOutput::of(command("hctk").args(args).envs(env.iter().copied()))
}

/// Runs `hctk` with text on standard input, as a person would type a passphrase.
pub fn hctk_typing(args: &[&str], env: &[(&str, &str)], typed: &str) -> CliOutput {
    let mut child = command("hctk")
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("hctk runs");
    let mut stdin = child.stdin.take().expect("piped");
    // It may end without reading, which is not this function's business.
    let _ = stdin.write_all(typed.as_bytes());
    drop(stdin);
    let output = child.wait_with_output().expect("hctk ends");
    CliOutput {
        exit_code: output.status.code().expect("an exit code"),
        stdout: String::from_utf8(output.stdout).expect("UTF-8"),
        stderr: String::from_utf8(output.stderr).expect("UTF-8"),
    }
}

/// Runs `hctk-mcp` to completion with no input.
pub fn hctk_mcp(args: &[&str]) -> CliOutput {
    let output = command("hctk-mcp")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .expect("hctk-mcp runs");
    CliOutput {
        exit_code: output.status.code().expect("an exit code"),
        stdout: String::from_utf8(output.stdout).expect("UTF-8"),
        stderr: String::from_utf8(output.stderr).expect("UTF-8"),
    }
}

/// A raw MCP client, so that the bytes on the wire are what is tested.
pub struct McpClient {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    log: Option<JoinHandle<String>>,
    next_id: u64,
    /// Sent with each request in revision 2026-07-28, which has no handshake.
    meta: Option<Value>,
}

impl McpClient {
    fn spawn(server: &[&str], env: &[(&str, &str)]) -> Self {
        let mut command = command("hctk-mcp");
        command.arg("serve").args(server).envs(env.iter().copied());
        Self::start_process(&mut command)
    }

    fn start_process(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("hctk-mcp starts");
        let stdout = BufReader::new(child.stdout.take().expect("piped"));
        let (send, lines) = channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let mut stderr = child.stderr.take().expect("piped");
        let log = std::thread::spawn(move || {
            let mut text = String::new();
            stderr.read_to_string(&mut text).expect("a UTF-8 log");
            text
        });
        Self {
            stdin: child.stdin.take(),
            child,
            lines,
            log: Some(log),
            next_id: 0,
            meta: None,
        }
    }

    /// Connects to the documentation server.
    pub fn connect(env: &[(&str, &str)]) -> Self {
        Self::connect_to(&["docs"], env)
    }

    /// Connects to `hctk-mcp serve <server>` with the 2025-11-25 handshake.
    pub fn connect_to(server: &[&str], env: &[(&str, &str)]) -> Self {
        Self::spawn(server, env).handshake()
    }

    /// Connects to whatever this command starts.
    pub fn launch(command: &mut Command) -> Self {
        Self::start_process(command).handshake()
    }

    fn handshake(self) -> Self {
        let mut client = self;
        let reply = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "hctk-e2e", "version": "0" },
            }),
        );
        assert_eq!(reply["result"]["protocolVersion"], "2025-11-25", "{reply}");
        client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        client
    }

    /// Connects as a 2026-07-28 client, which describes itself in every request.
    pub fn connect_stateless() -> Self {
        let mut client = Self::spawn(&["docs"], &[]);
        client.meta = Some(json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "hctk-e2e", "version": "0" },
            "io.modelcontextprotocol/clientCapabilities": {},
        }));
        client
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("open");
        writeln!(stdin, "{message}").expect("the server reads");
        stdin.flush().expect("the server reads");
    }

    /// Sends a request and waits for its reply. Anything on standard output that is
    /// not a JSON-RPC message fails the test.
    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.start(method, params);
        self.finish(id)
    }

    /// Sends a request and returns its ID, for [`McpClient::finish`].
    pub fn start(&mut self, method: &str, mut params: Value) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        if let Some(meta) = &self.meta {
            params["_meta"] = meta.clone();
        }
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        id
    }

    /// Waits for the reply to a request.
    pub fn finish(&mut self, id: u64) -> Value {
        loop {
            let line = self
                .lines
                .recv_timeout(REPLY_DEADLINE)
                .unwrap_or_else(|e| panic!("no reply to request {id}: {e}"));
            let message: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("standard output is not protocol only: {e}: {line}"));
            assert_eq!(message["jsonrpc"], "2.0", "{line}");
            if message["id"] == id {
                return message;
            }
        }
    }

    /// Calls a tool. `Err` holds the tool error from an `isError` result.
    pub fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, Value> {
        let id = self.start_call(tool, arguments);
        self.finish_call(id)
    }

    pub fn start_call(&mut self, tool: &str, arguments: Value) -> u64 {
        let params = json!({ "name": tool, "arguments": arguments });
        self.start("tools/call", params)
    }

    pub fn finish_call(&mut self, id: u64) -> Result<Value, Value> {
        let reply = self.finish(id);
        let result = &reply["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no text in {reply}"));
        let value: Value = serde_json::from_str(text).expect("the text is JSON");
        if result["isError"] == true {
            return Err(value);
        }
        assert_eq!(result["structuredContent"], value);
        Ok(value)
    }

    /// Closes standard input and returns whether the server then ended cleanly.
    pub fn close(self) -> bool {
        self.close_with_log().0
    }

    /// Like [`McpClient::close`], and also returns all that it logged. Fails if
    /// anything but protocol messages is left on standard output.
    pub fn close_with_log(mut self) -> (bool, String) {
        self.stdin.take();
        let clean = self.child.wait().expect("the server ends").success();
        for line in self.lines.iter() {
            let message: Value = serde_json::from_str(&line).expect("protocol only");
            assert_eq!(message["jsonrpc"], "2.0", "{line}");
        }
        let log = self.log.take().expect("read once").join().expect("the log");
        (clean, log)
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The shipped profile, so that its grant list is what the tests prove sufficient.
pub const UNYT_PROFILE: &str = "unyt-1.0";

/// Creates a scoped key for one agent, as a person would.
pub fn grant(network: &UnytNetwork, agent: &UnytAgent) -> PathBuf {
    let path = network
        .sandbox(&agent.app_id)
        .path()
        .join(format!("{}.json", agent.app_id));
    let port = agent.admin_port.to_string();
    let args = ["grant", "create", &port, "--app-id", &agent.app_id];
    let file = ["--credentials", path.to_str().unwrap(), "--json"];
    let created = hctk(
        &[&args[..], &file, &["--profile", UNYT_PROFILE]].concat(),
        &[],
    );
    assert_eq!(created.exit_code, 0, "{}", created.stdout);
    path
}
