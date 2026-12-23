//! What the lab found.

use serde::Serialize;
use serde_json::{json, Value};
use std::fmt;

#[derive(Debug, Serialize)]
pub struct Report {
    pub template: String,
    pub about: String,
    /// The errors of `agreements.validate`. With any, nothing was run.
    pub native_problems: Vec<String>,
    /// Unyt's error, if it did not take the template or the agreement.
    pub publishing_refused: Option<String>,
    pub rounds_planned: usize,
    pub rounds: Vec<Round>,
}

/// How one run ended, on one side.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Ran {
        inputs: Value,
        output: Value,
        /// The record of the run. Only on the network.
        #[serde(skip_serializing_if = "Option::is_none")]
        run: Option<String>,
    },
    /// The error, as it was given.
    Refused(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The same inputs and the same output.
    Identical,
    /// Both ran, with other inputs or another output.
    Different,
    /// It passes every native check and runs natively, and the network refuses it.
    RefusedByNetworkOnly,
    RefusedNativelyOnly,
    RefusedByBoth,
}

#[derive(Debug, Serialize)]
pub struct Round {
    pub number: usize,
    pub verdict: Verdict,
    pub native: Side,
    pub network: Side,
}

impl Round {
    pub fn new(number: usize, native: Side, network: Side) -> Self {
        let verdict = match (&native, &network) {
            (
                Side::Ran { inputs, output, .. },
                Side::Ran {
                    inputs: recorded,
                    output: given,
                    ..
                },
            ) if inputs == recorded && output == given => Verdict::Identical,
            (Side::Ran { .. }, Side::Ran { .. }) => Verdict::Different,
            (Side::Ran { .. }, Side::Refused(_)) => Verdict::RefusedByNetworkOnly,
            (Side::Refused(_), Side::Ran { .. }) => Verdict::RefusedNativelyOnly,
            (Side::Refused(_), Side::Refused(_)) => Verdict::RefusedByBoth,
        };
        Self {
            number,
            verdict,
            native,
            network,
        }
    }

    /// What the next native run gets as the previous execution: its own output, and the
    /// hash that the network gave this run.
    pub(crate) fn state(&self) -> Option<Value> {
        match (&self.native, &self.network) {
            (Side::Ran { output, .. }, Side::Ran { run, .. }) => {
                Some(json!({ "id": run, "output": output }))
            }
            _ => None,
        }
    }
}

impl Report {
    pub(crate) fn new(template: &str, about: &str) -> Self {
        Self {
            template: template.to_owned(),
            about: about.to_owned(),
            native_problems: Vec::new(),
            publishing_refused: None,
            rounds_planned: 0,
            rounds: Vec::new(),
        }
    }

    /// Whether every planned round ran, and gave the same on both sides.
    pub fn identical(&self) -> bool {
        let same = |round: &Round| round.verdict == Verdict::Identical;
        self.rounds_planned > 0
            && self.rounds.len() == self.rounds_planned
            && self.rounds.iter().all(same)
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}: {}", self.template, self.about)?;
        if !self.native_problems.is_empty() {
            writeln!(f, "It fails the native checks, so nothing was run:")?;
            for problem in &self.native_problems {
                writeln!(f, "  {problem}")?;
            }
            return Ok(());
        }
        writeln!(f, "It passes the native checks.")?;
        if let Some(error) = &self.publishing_refused {
            return writeln!(
                f,
                "The network refused to publish it. Unyt says:\n  {error}"
            );
        }
        for round in &self.rounds {
            write!(f, "Round {}: ", round.number)?;
            match (round.verdict, &round.native, &round.network) {
                (Verdict::Identical, _, Side::Ran { output, .. }) => {
                    writeln!(f, "identical natively and on the network")?;
                    writeln!(f, "  output: {output}")?;
                }
                (_, native, network) => {
                    let headline = match round.verdict {
                        Verdict::RefusedByNetworkOnly => {
                            "passes the native checks and runs natively, but the network refuses it"
                        }
                        Verdict::RefusedNativelyOnly => {
                            "runs on the network, but the native run refuses it"
                        }
                        Verdict::RefusedByBoth => "refused natively and by the network",
                        _ => "the two runs differ",
                    };
                    writeln!(f, "{headline}")?;
                    writeln!(f, "  native: {native}")?;
                    writeln!(f, "  network: {network}")?;
                }
            }
        }
        if self.rounds.len() < self.rounds_planned {
            let left = self.rounds_planned - self.rounds.len();
            writeln!(
                f,
                "Not run: {left} more, which build on the one that was refused"
            )?;
        }
        Ok(())
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ran { inputs, output, .. } => write!(f, "inputs {inputs}, output {output}"),
            Self::Refused(error) => write!(f, "refused, and says: {error}"),
        }
    }
}
