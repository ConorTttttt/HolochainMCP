//! Runs `hctk` in a pseudo-terminal, as a person would. A pipe takes another path
//! through the program, on which nothing is ever echoed.

use crate::command;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(60);
/// Printed after the program ends, with its exit code and then the terminal's settings.
const ENDED: &str = "program-ended-with:";

/// `script` from util-linux, which gives its child a real terminal.
pub struct Terminal {
    child: Child,
    keyboard: ChildStdin,
    screen: Receiver<Vec<u8>>,
    seen: String,
}

/// All that a terminal showed, and how it was left.
pub struct Session {
    pub exit_code: i32,
    pub shown: String,
    /// Whether typing shows again, as it did before.
    pub echoes: bool,
}

impl Terminal {
    /// Runs `hctk` with extra environment variables.
    pub fn hctk(args: &[&str], env: &[(&str, &str)]) -> Self {
        let inner = command("hctk");
        let mut words = vec![inner.get_program().to_str().unwrap()];
        words.extend(args);
        let mut outer = Command::new("script");
        for (name, value) in inner.get_envs() {
            match value {
                Some(value) => outer.env(name, value),
                None => outer.env_remove(name),
            };
        }
        outer.envs(env.iter().copied());
        Self::spawn(outer, &words)
    }

    /// Runs any program, to test this harness itself.
    pub fn program(words: &[&str]) -> Self {
        Self::spawn(Command::new("script"), words)
    }

    fn spawn(mut script: Command, words: &[&str]) -> Self {
        let quoted = words.iter().map(|word| {
            assert!(!word.contains('\''), "cannot quote {word}");
            format!("'{word}'")
        });
        let quoted: Vec<String> = quoted.collect();
        // The trap keeps this shell alive after Ctrl-C, which goes to both.
        let line = format!("trap : INT; {}; echo {ENDED}$?; stty -a", quoted.join(" "));
        let mut child = script
            .args(["--quiet", "--flush"])
            // Standard input is a pipe, and `script` then turns the echo off. The tests
            // would pass whatever the program did.
            .args(["--echo", "always"])
            .args(["--command", &line, "/dev/null"])
            .env("SHELL", "/bin/sh")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("`script` runs; are you in `nix develop`?");
        let mut output = child.stdout.take().expect("piped");
        let (send, screen) = channel();
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(length @ 1..) = output.read(&mut buffer) {
                if send.send(buffer[..length].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self {
            keyboard: child.stdin.take().expect("piped"),
            child,
            screen,
            seen: String::new(),
        }
    }

    /// Waits until the screen shows this text for the first time, and types only then.
    /// What is typed before a prompt is echoed, as in any terminal.
    pub fn answer(&mut self, prompt: &str, keys: &str) {
        self.wait_for(prompt);
        self.keyboard.write_all(keys.as_bytes()).expect("it reads");
        self.keyboard.flush().expect("it reads");
    }

    pub fn wait_for(&mut self, text: &str) {
        let deadline = Instant::now() + DEADLINE;
        while !self.seen.contains(text) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.screen.recv_timeout(left) {
                Ok(bytes) => self.seen.push_str(&String::from_utf8_lossy(&bytes)),
                Err(error) => panic!("no `{text}`: {error}\n{}", self.seen),
            }
        }
    }

    /// Waits for the end.
    pub fn finish(mut self) -> Session {
        // The last line that `stty -a` prints.
        self.wait_for("echoctl");
        drop(self.keyboard);
        while let Ok(bytes) = self.screen.recv_timeout(DEADLINE) {
            self.seen.push_str(&String::from_utf8_lossy(&bytes));
        }
        self.child.wait().expect("`script` ends");
        let (shown, rest) = self.seen.split_once(ENDED).expect("the program ended");
        let (exit_code, settings) = rest.split_once('\n').expect("an exit code");
        Session {
            exit_code: exit_code.trim().parse().expect("an exit code"),
            shown: shown.to_owned(),
            echoes: settings.split_whitespace().any(|word| word == "echo"),
        }
    }
}
