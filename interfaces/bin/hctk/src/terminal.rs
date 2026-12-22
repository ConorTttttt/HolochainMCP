//! Asks the person at the terminal for a passphrase.

use hctk_conductor_client::admin::AskPassphrase;
use hctk_ops::{ErrorCode, ToolError};
use std::io::{BufRead, IsTerminal};
use std::time::Duration;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

/// Time to read a payload and type. Afterwards nothing has happened.
const PATIENCE: Duration = Duration::from_secs(5 * 60);

/// Writes to standard error, because standard output may be read as JSON.
///
/// The passphrase never comes from an argument or the environment, which other programs
/// can see. If standard input is not a terminal, its first line is the passphrase.
pub struct Terminal;

#[async_trait::async_trait]
impl AskPassphrase for Terminal {
    async fn ask(&self, review: &str, new: bool) -> Result<Zeroizing<String>, ToolError> {
        eprintln!("{review}");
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
        match tokio::time::timeout(PATIENCE, answer).await {
            Ok(Ok(Ok(passphrase))) if !passphrase.is_empty() => Ok(passphrase),
            Ok(Ok(Err(error))) => Err(none(format!("cannot read a passphrase: {error}"))),
            Ok(_) => Err(none("no passphrase was given".to_owned())),
            Err(_) => Err(none(format!("no passphrase came within {PATIENCE:?}"))),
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
