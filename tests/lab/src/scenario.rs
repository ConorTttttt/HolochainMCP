//! What to do with a template: `scenarios/<template>.json`.

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub about: String,
    /// A file in the template's `agreements` folder
    pub agreement: String,
    /// Whether the agreement must name its executor. One that locks funds must.
    #[serde(default)]
    pub only_executor: bool,
    /// The runs of the agreement, one after the other
    pub rounds: Vec<Round>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Round {
    /// Payments into the agreement before it runs
    #[serde(default)]
    pub spends: Vec<Spend>,
    /// What the executor gives. `@alice` stands for the key of the agent `alice`.
    #[serde(default)]
    pub inputs: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spend {
    /// The agent's name
    pub by: String,
    pub role: String,
    /// By unit index
    pub amount: BTreeMap<String, String>,
}

fn folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

pub fn names() -> Vec<String> {
    let entries = std::fs::read_dir(folder()).into_iter().flatten().flatten();
    let stem = |path: PathBuf| {
        path.file_stem()
            .map(|name| name.to_string_lossy().into_owned())
    };
    let mut names: Vec<String> = entries.filter_map(|entry| stem(entry.path())).collect();
    names.sort();
    names
}

impl Scenario {
    pub fn load(template: &str) -> Result<Self> {
        let known = names();
        ensure!(
            known.iter().any(|name| name == template),
            "no scenario for `{template}`. There is one for each of: {}",
            known.join(", ")
        );
        let path = folder().join(format!("{template}.json"));
        let text = std::fs::read_to_string(&path)?;
        serde_json::from_str(&text).with_context(|| path.display().to_string())
    }

    /// Everybody that the scenario names, the executor first.
    pub fn agents(&self) -> Vec<String> {
        let mut names = vec![crate::EXECUTOR.to_owned()];
        for round in &self.rounds {
            let payers = round.spends.iter().map(|spend| spend.by.as_str());
            let named = round.inputs.values().filter_map(Value::as_str);
            let named = named.filter_map(|text| text.strip_prefix('@'));
            for name in payers.chain(named) {
                if !names.iter().any(|known| known == name) {
                    names.push(name.to_owned());
                }
            }
        }
        names
    }
}
