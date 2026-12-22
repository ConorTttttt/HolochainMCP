//! Drives the built `hctk` and `hctk-mcp` programs as a user and a client would.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::OnceLock;
use std::time::Duration;

const REPLY_DEADLINE: Duration = Duration::from_secs(30);

pub fn root() -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    here.ancestors().nth(2).expect("workspace root").to_owned()
}

/// The path of a program in this workspace, built if it is out of date.
pub fn program(name: &str) -> PathBuf {
    static BUILT: OnceLock<()> = OnceLock::new();
    BUILT.get_or_init(|| {
        let status = Command::new(env!("CARGO"))
            .args([
                "build", "--locked", "--quiet", "-p", "hctk", "-p", "hctk-mcp",
            ])
            .current_dir(root())
            .status()
            .expect("cargo runs");
        assert!(status.success(), "the programs did not build");
    });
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

pub struct CliOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CliOutput {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("{e}\n{}\n{}", self.stdout, self.stderr))
    }
}

/// Runs `hctk`, with extra environment variables.
pub fn hctk(args: &[&str], env: &[(&str, &str)]) -> CliOutput {
    let output = command("hctk")
        .args(args)
        .envs(env.iter().copied())
        .output()
        .expect("hctk runs");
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
    next_id: u64,
    /// Sent with each request in revision 2026-07-28, which has no handshake.
    meta: Option<Value>,
}

impl McpClient {
    fn spawn(env: &[(&str, &str)]) -> Self {
        let mut child = command("hctk-mcp")
            .args(["serve", "docs"])
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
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
        Self {
            stdin: child.stdin.take(),
            child,
            lines,
            next_id: 0,
            meta: None,
        }
    }

    /// Connects with the 2025-11-25 handshake.
    pub fn connect(env: &[(&str, &str)]) -> Self {
        let mut client = Self::spawn(env);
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
        let mut client = Self::spawn(&[]);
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
    pub fn request(&mut self, method: &str, mut params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        if let Some(meta) = &self.meta {
            params["_meta"] = meta.clone();
        }
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let line = self
                .lines
                .recv_timeout(REPLY_DEADLINE)
                .unwrap_or_else(|e| panic!("no reply to {method}: {e}"));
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
        let reply = self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        );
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
    pub fn close(mut self) -> bool {
        self.stdin.take();
        self.child.wait().expect("the server ends").success()
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
