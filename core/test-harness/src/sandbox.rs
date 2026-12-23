//! One sandbox conductor, from start to certain death, and a network to join two.

use crate::fixture_happ;
use anyhow::{bail, ensure, Context, Result};
use hctk_conductor_client::admin::AdminClient;
use std::fs::File;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// The installed app ID of the fixture.
pub const APP_ID: &str = "fixture";
/// Its only role.
pub const ROLE: &str = "fixture";

/// Where an empty sandbox keeps its conductor, inside its own directory.
const CONDUCTOR: &str = "conductor";

/// What docs/unyt-standalone.md tells a person to fill in, so that the tests run it.
const STANDALONE_CONFIG: &str = include_str!("../../../contrib/standalone/conductor-config.yaml");

/// Runs a conductor beside a Lair of its own, as the units in `contrib/standalone` do.
/// Lair's socket file outlives it, so only its log says that it is ready.
const STANDALONE: &str = r#"
lair-keystore --lair-root lair server --piped <passphrase >lair.log 2>&1 &
until grep -q 'lair-keystore running' lair.log; do
    kill -0 "$!" || { cat lair.log; exit 1; }
    sleep 0.1
done
exec holochain --piped --config-path conductor/conductor-config.yaml
"#;

const START_DEADLINE: Duration = Duration::from_secs(90);
const STOP_DEADLINE: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(100);

/// Nothing listens here. `hc sandbox` otherwise uses public bootstrap and relay
/// servers, even with its in-memory network.
const NO_NETWORK: &str = "http://127.0.0.1:9";

/// Runs a program in the background, and kills the whole process group once standard
/// input closes. That happens on drop, and also if the test is itself killed.
/// Killing `hc` alone would leave its `holochain` child running.
const SUPERVISOR: &str = r#"
{ "$@" <passphrase >>conductor.log 2>&1; echo "$?" >exited; } &
while read -r _; do :; done
trap '' TERM
kill -TERM 0
wait
kill -KILL 0
"#;

/// A conductor with the fixture hApp installed, in its own directory and on its own
/// ports. It stops, and its files go, when this is dropped.
#[derive(Debug)]
pub struct Sandbox {
    admin_port: u16,
    app_port: u16,
    supervisor: Option<Child>,
    /// Whether the fixture app is in it, and so has to be ready too.
    fixture: bool,
    /// Whether it runs without `hc sandbox`, and with a Lair of its own.
    standalone: bool,
    // Last, so that the conductor has stopped before its files go.
    dir: TempDir,
}

impl Sandbox {
    /// Creates a sandbox and waits until its app is ready.
    pub async fn start() -> Result<Self> {
        let happ = fixture_happ()?;
        let mut sandbox = Self::prepare(true)?;
        let app_port = sandbox.app_port;
        let root = sandbox.dir.path().to_owned();
        sandbox.spawn(|command| {
            command
                .args(["generate", "--in-process-lair", "--app-id", APP_ID])
                .arg("--root")
                .arg(&root)
                .arg(format!("-r={app_port}"))
                .arg(&happ)
                .args(["network", "-b", NO_NETWORK, "quic", NO_NETWORK]);
        })?;
        sandbox.ready().await?;
        Ok(sandbox)
    }

    /// Creates a sandbox with no apps, on a local network with others. The caller
    /// installs them, and opens [`Sandbox::app_port`], through the admin interface.
    pub async fn start_empty(network: &LocalNetwork) -> Result<Self> {
        let mut sandbox = Self::prepare(false)?;
        let output = Command::new("hc")
            .args(["sandbox", "--piped", "create", "--in-process-lair"])
            .args(["--directories", CONDUCTOR])
            .arg("--root")
            .arg(sandbox.dir.path())
            .args(["network", "-b", network.url(), "quic", network.url()])
            .current_dir(sandbox.dir.path())
            .stdin(File::open(sandbox.dir.path().join("passphrase"))?)
            .output()
            .context("cannot run hc; use `nix develop`")?;
        ensure!(
            output.status.success(),
            "`hc sandbox create` failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        hurry(sandbox.dir.path())?;
        sandbox.resume().await?;
        Ok(sandbox)
    }

    /// The same, but set up as docs/unyt-standalone.md says: the stock `holochain`
    /// program, the configuration in `contrib/standalone`, and Lair in its own process.
    pub async fn start_standalone(network: &LocalNetwork) -> Result<Self> {
        let mut sandbox = Self::prepare(false)?;
        sandbox.standalone = true;
        let root = sandbox.dir.path().to_owned();
        for name in ["lair", CONDUCTOR, "data"] {
            std::fs::create_dir(root.join(name))?;
        }
        let lair = |arguments: &[&str]| -> Result<String> {
            let output = Command::new("lair-keystore")
                .args(["--lair-root", "lair"])
                .args(arguments)
                .current_dir(&root)
                .stdin(File::open(root.join("passphrase"))?)
                .output()
                .context("cannot run lair-keystore; use `nix develop`")?;
            ensure!(
                output.status.success(),
                "`lair-keystore {arguments:?}` failed:\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok(String::from_utf8(output.stdout)?.trim().to_owned())
        };
        lair(&["init", "--piped"])?;
        let config = STANDALONE_CONFIG
            .replace("@ROOT@", root.to_str().context("a path in UTF-8")?)
            .replace("@LAIR_URL@", &lair(&["url"])?)
            .replace("@ADMIN_PORT@", &sandbox.admin_port.to_string())
            .replace("@BOOTSTRAP_URL@", network.url())
            .replace("@RELAY_URL@", network.url());
        // Only a relay on this machine goes without TLS.
        let plain = "  advanced:\n    irohTransport: { relayAllowPlainText: true }\n";
        std::fs::write(sandbox.config(), config + plain)?;
        hurry(&root)?;
        sandbox.resume().await?;
        Ok(sandbox)
    }

    fn prepare(fixture: bool) -> Result<Self> {
        let dir = tempfile::Builder::new().prefix("hctk-sandbox-").tempdir()?;
        // In-process Lair wants a passphrase. This one protects nothing.
        std::fs::write(dir.path().join("passphrase"), "sandbox-only\n")?;
        let (admin_port, app_port) = free_ports()?;
        Ok(Self {
            admin_port,
            app_port,
            supervisor: None,
            fixture,
            standalone: false,
            dir,
        })
    }

    /// Stops the conductor and starts the same one again, on the same ports.
    pub async fn restart(&mut self) -> Result<()> {
        self.stop()?;
        self.resume().await
    }

    /// Starts the conductor again after [`Sandbox::stop`].
    pub async fn resume(&mut self) -> Result<()> {
        ensure!(self.supervisor.is_none(), "the sandbox is running");
        if self.standalone {
            self.spawn_program(|command| {
                command.args(["sh", "-c", STANDALONE]);
            })?;
            return self.ready().await;
        }
        // No `-p`: the app port was saved, and asking for it again fails with
        // `AddrInUse`. The admin port is not saved, so `spawn` repeats it.
        self.spawn(|command| {
            command.args(["run", "0"]);
        })?;
        self.ready().await
    }

    /// Stops the conductor and keeps its files.
    pub fn stop(&mut self) -> Result<()> {
        let Some(mut supervisor) = self.supervisor.take() else {
            return Ok(());
        };
        drop(supervisor.stdin.take());
        supervisor.wait()?;
        // The rest of the group was killed with it. Wait until that shows.
        let deadline = Instant::now() + STOP_DEADLINE;
        for port in [self.admin_port, self.app_port] {
            while TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err() {
                ensure!(Instant::now() < deadline, "port {port} is still in use");
                std::thread::sleep(POLL);
            }
        }
        Ok(())
    }

    pub fn admin_port(&self) -> u16 {
        self.admin_port
    }

    pub fn app_port(&self) -> u16 {
        self.app_port
    }

    /// The sandbox's own directory. Tests may keep files here.
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// The conductor's configuration. `hc sandbox generate` puts it elsewhere.
    pub fn config(&self) -> PathBuf {
        self.dir
            .path()
            .join(CONDUCTOR)
            .join("conductor-config.yaml")
    }

    /// The passphrase of the keystore, which protects nothing.
    pub fn passphrase(&self) -> PathBuf {
        self.dir.path().join("passphrase")
    }

    fn spawn(&mut self, arguments: impl FnOnce(&mut Command)) -> Result<()> {
        let port = format!("-f={}", self.admin_port);
        self.spawn_program(|command| {
            command.args(["hc", "sandbox", "--piped", &port]);
            arguments(command);
        })
    }

    fn spawn_program(&mut self, program: impl FnOnce(&mut Command)) -> Result<()> {
        let _ = std::fs::remove_file(self.dir.path().join("exited"));
        File::create(self.dir.path().join("conductor.log"))?;
        // `hc sandbox` keeps its list of sandboxes in the current directory.
        let supervisor = supervise(self.dir.path(), program)?;
        self.supervisor = Some(supervisor);
        Ok(())
    }

    /// Waits until the conductor answers and the fixture app, if any, can be used.
    async fn ready(&self) -> Result<()> {
        let deadline = Instant::now() + START_DEADLINE;
        loop {
            let problem = match self.probe().await {
                Ok(true) => return Ok(()),
                Ok(false) => "the app port is not open".to_owned(),
                Err(error) => error.to_string(),
            };
            if let Ok(status) = std::fs::read_to_string(self.dir.path().join("exited")) {
                bail!(
                    "the conductor ended with status {}; are you in `nix develop`?\n{}",
                    status.trim(),
                    self.log()
                );
            }
            ensure!(
                Instant::now() < deadline,
                "the sandbox was not ready in {START_DEADLINE:?}: {problem}\n{}",
                self.log()
            );
            tokio::time::sleep(POLL).await;
        }
    }

    async fn probe(&self) -> Result<bool> {
        let admin = AdminClient::connect(self.admin_port, Duration::from_secs(5)).await?;
        if !self.fixture {
            return Ok(true);
        }
        admin.cell(APP_ID, ROLE).await?;
        // `hc sandbox generate` runs the conductor once to install the app, and
        // again to use it. Only the second run has the app port.
        Ok(admin.app_ports(APP_ID).await?.contains(&self.app_port))
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("conductor.log")).unwrap_or_default()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            eprintln!("the sandbox did not stop cleanly: {error}");
        }
    }
}

/// Makes a new conductor look for its peers, and compare data with them, every second
/// or so. The defaults suit a large network, and take minutes.
fn hurry(root: &Path) -> Result<()> {
    const SECTION: &str = "\n  advanced:\n";
    const TIMERS: &str = "    coreBootstrap: { backoffMinMs: 500, backoffMaxMs: 1000 }
    k2Gossip: { initialInitiateIntervalMs: 500, initiateIntervalMs: 1000, \
         initiateJitterMs: 100, minInitiateIntervalMs: 500 }
";
    let path = root.join(CONDUCTOR).join("conductor-config.yaml");
    let config = std::fs::read_to_string(&path).context("no conductor configuration")?;
    ensure!(
        config.matches(SECTION).count() == 1,
        "cannot tune the network in {config}"
    );
    std::fs::write(
        &path,
        config.replace(SECTION, &format!("{SECTION}{TIMERS}")),
    )?;
    Ok(())
}

/// Runs a program in `dir` under [`SUPERVISOR`]. `arguments` adds its name first.
fn supervise(dir: &Path, arguments: impl FnOnce(&mut Command)) -> Result<Child> {
    let mut command = Command::new("sh");
    command.args(["-c", SUPERVISOR, "sh"]);
    arguments(&mut command);
    command
        .current_dir(dir)
        // glibc otherwise keeps a heap for each thread, and compiling the zomes fills them
        // all. This took the peak of a Unyt conductor on 12 cores from over 2.2 GiB to
        // 1.3 GiB, and no longer to run.
        .env("MALLOC_ARENA_MAX", "2")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Its own group, so that killing the group cannot reach the test.
        .process_group(0)
        .spawn()
        .context("cannot run sh")
}

/// A bootstrap and relay server on this machine, so that sandboxes can find each
/// other and nobody else. It stops when this is dropped.
///
/// Agents who read each other's chains need a conductor each: Holochain asks the
/// network for another agent's activity, and never answers that from the same one.
#[derive(Debug)]
pub struct LocalNetwork {
    url: String,
    supervisor: Child,
    // Last, so that the server has stopped before its files go.
    dir: TempDir,
}

impl LocalNetwork {
    pub async fn start() -> Result<Self> {
        let dir = tempfile::Builder::new().prefix("hctk-network-").tempdir()?;
        // The supervisor feeds every program this file.
        File::create(dir.path().join("passphrase"))?;
        let (port, _) = free_ports()?;
        let address = format!("127.0.0.1:{port}");
        let supervisor = supervise(dir.path(), |command| {
            command.args(["kitsune2-bootstrap-srv", "--listen", &address]);
        })?;
        let network = Self {
            url: format!("http://{address}"),
            supervisor,
            dir,
        };
        let deadline = Instant::now() + START_DEADLINE;
        while TcpStream::connect(&address).is_err() {
            let ended = network.dir.path().join("exited").exists();
            ensure!(
                !ended && Instant::now() < deadline,
                "no local bootstrap server; are you in `nix develop`?\n{}",
                std::fs::read_to_string(network.dir.path().join("conductor.log"))
                    .unwrap_or_default()
            );
            tokio::time::sleep(POLL).await;
        }
        Ok(network)
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for LocalNetwork {
    fn drop(&mut self) {
        drop(self.supervisor.stdin.take());
        if let Err(error) = self.supervisor.wait() {
            eprintln!("the local network did not stop cleanly: {error}");
        }
    }
}

/// Two ports that are free now. Both stay bound until both are known.
fn free_ports() -> Result<(u16, u16)> {
    let bind = || TcpListener::bind((Ipv4Addr::LOCALHOST, 0));
    let (admin, app) = (bind()?, bind()?);
    Ok((admin.local_addr()?.port(), app.local_addr()?.port()))
}
