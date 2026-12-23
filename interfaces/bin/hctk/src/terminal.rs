//! Asks the person at the terminal for a passphrase.

use hctk_conductor_client::admin::AskPassphrase;
use hctk_ops::{ErrorCode, ToolError};
use std::fs::File;
use std::io::{BufRead, IsTerminal};
use std::process::Command;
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
    let prompt = |text: &str| rpassword::prompt_password(text).map(Zeroizing::new);
    let passphrase = prompt("Passphrase for the write key: ")?;
    if new && *prompt("The same again: ")? != *passphrase {
        return Err(std::io::Error::other("the two did not match"));
    }
    Ok(passphrase)
}
