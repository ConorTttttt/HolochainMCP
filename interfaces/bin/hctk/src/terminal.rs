//! Asks the person at the terminal for a passphrase.

use hctk_conductor_client::admin::AskPassphrase;
use hctk_ops::{ErrorCode, ToolError};
use std::fs::File;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

/// Time to read a payload and type. Afterwards nothing has happened.
const PATIENCE: Duration = Duration::from_secs(5 * 60);
/// Shortens [`PATIENCE`] for the tests, in seconds. A release build does not read it.
const SHORTER: &str = "HCTK_TEST_PATIENCE";

fn patience() -> Duration {
    let given = std::env::var(SHORTER)
        .ok()
        .filter(|_| cfg!(debug_assertions));
    let given = given.and_then(|seconds| seconds.parse().ok());
    given.map_or(PATIENCE, |seconds| {
        Duration::from_secs(seconds).min(PATIENCE)
    })
}

/// Runs `stty` on the terminal, and returns what it printed.
fn stty(arguments: &[&str]) -> Option<String> {
    let output = Command::new("stty")
        .args(arguments)
        .stdin(File::open("/dev/tty").ok()?)
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    String::from_utf8(output.stdout).ok()
}

/// The terminal with its echo off, until this is dropped.
///
/// `rpassword` shows its prompt before it turns the echo off, so the first keys of someone
/// quick would show. Here the echo goes first, and stays off between two entries.
struct Quiet {
    before: String,
}

impl Quiet {
    fn new() -> std::io::Result<Self> {
        let failed = || std::io::Error::other("cannot turn off the echo of this terminal");
        let before = stty(&["-g"]).ok_or_else(failed)?;
        // `rpassword` handles each key itself, Ctrl-C too.
        let keys = [
            "-echo", "-echonl", "-icanon", "-isig", "min", "1", "time", "0",
        ];
        stty(&keys).ok_or_else(failed)?;
        Ok(Self { before })
    }

    fn restore(&self) {
        let _ = stty(&[self.before.trim()]);
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        self.restore();
    }
}

struct Keyboard {
    terminal: File,
    quiet: Rc<Quiet>,
}

impl Read for Keyboard {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        const CTRL_C: u8 = 3;
        let length = self.terminal.read(buffer)?;
        if buffer[..length].contains(&CTRL_C) {
            // `rpassword` ends the program next, and then nothing is dropped.
            eprintln!();
            self.quiet.restore();
        }
        Ok(length)
    }
}

fn prompt(text: &str, quiet: &Rc<Quiet>) -> std::io::Result<Zeroizing<String>> {
    let terminal = File::options().read(true).write(true).open("/dev/tty")?;
    (&terminal).write_all(text.as_bytes())?;
    let keyboard = Keyboard {
        terminal: terminal.try_clone()?,
        quiet: quiet.clone(),
    };
    let config = rpassword::ConfigBuilder::new()
        .input_reader(keyboard)
        .output_discard()
        .build();
    let typed = rpassword::read_password_with_config(config).map(Zeroizing::new);
    (&terminal).write_all(b"\n")?;
    typed
}

/// Writes to standard error, because standard output may be read as JSON.
///
/// The passphrase never comes from an argument or the environment, which other programs
/// can see. If standard input is not a terminal, its first line is the passphrase.
pub struct Terminal;

#[async_trait::async_trait]
impl AskPassphrase for Terminal {
    async fn ask(&self, review: &str, new: bool) -> Result<Zeroizing<String>, ToolError> {
        eprintln!("{review}");
        let settings = std::io::stdin()
            .is_terminal()
            .then(|| stty(&["-g"]))
            .flatten();
        let (send, answer) = oneshot::channel();
        // A thread of its own, which cannot keep the program from ending.
        std::thread::spawn(move || {
            let _ = send.send(read(new));
        });
        let none = |reason: String| {
            ToolError::new(
                ErrorCode::ApprovalRequired,
                format!("{reason}, so nothing was sent"),
            )
            .with_hint("Run it again, and enter the passphrase.")
        };
        let patience = patience();
        match tokio::time::timeout(patience, answer).await {
            Ok(Ok(Ok(passphrase))) if !passphrase.is_empty() => Ok(passphrase),
            Ok(Ok(Err(error))) => Err(none(format!("cannot read a passphrase: {error}"))),
            Ok(_) => Err(none("no passphrase was given".to_owned())),
            Err(_) => {
                // The other thread still waits with the echo off, and ends with the program.
                // Without this, what the person types next in the shell would not show.
                if let Some(settings) = settings {
                    let _ = stty(&[settings.trim()]);
                }
                Err(none(format!("no passphrase came within {patience:?}")))
            }
        }
    }
}

fn read(new: bool) -> std::io::Result<Zeroizing<String>> {
    if !std::io::stdin().is_terminal() {
        let mut line = Zeroizing::new(String::new());
        std::io::stdin().lock().read_line(&mut line)?;
        let length = line.trim_end_matches(['\r', '\n']).len();
        line.truncate(length);
        return Ok(line);
    }
    let quiet = Rc::new(Quiet::new()?);
    let passphrase = prompt("Passphrase for the write key: ", &quiet)?;
    if new && *prompt("The same again: ", &quiet)? != *passphrase {
        return Err(std::io::Error::other("the two did not match"));
    }
    Ok(passphrase)
}
