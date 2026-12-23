//! Runs a Smart Agreement template twice, on a real network and natively, and compares.
//!
//! The network is started for one run and thrown away. Nothing here takes an address, a
//! port or a profile, so it cannot be pointed at a conductor that already exists. The
//! package lives in `tests/`, and `cargo xtask check-pins` keeps it out of the programs
//! that are shipped.
//!
//! The native run is not told what the network recorded. Its inputs come from the
//! scenario and from its own earlier outputs, and are compared too.

mod report;
mod scenario;

pub use report::{Report, Round, Side, Verdict};

use anyhow::{ensure, Context, Result};
use hctk_ops::{Ctx, Registry};
use hctk_profile::Profile;
use hctk_unyt_network::{root, until, Agreement, UnytNetwork};
use hctk_unyt_types::engine::UnitMap;
use holo_hash::ActionHashB64;
use scenario::Scenario;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// Who runs every agreement. It is also the network's progenitor.
const EXECUTOR: &str = "operator";
/// Fixed, so that nobody chooses it. It is only for the native run, which reads nothing.
const PROFILE: &str = "unyt-1.0";

fn fixtures() -> PathBuf {
    root().join("fixtures/agreements")
}

/// The templates that have a scenario.
pub fn templates() -> Vec<String> {
    scenario::names()
}

/// Runs the template's scenario. An `Err` means that the lab itself failed. What Unyt or
/// the native run refuses is in the report.
pub async fn run(template: &str) -> Result<Report> {
    let scenario = Scenario::load(template)?;
    let mut report = Report::new(template, &scenario.about);

    // The native checks come first, because a network takes minutes to start. The
    // executor's key exists only after that, and they do not ask whose it is.
    let draft = Copy::of(template, &scenario, "the executor")?;
    report.native_problems = Native::new(&draft.root)?.problems(template).await?;
    if !report.native_problems.is_empty() {
        return Ok(report);
    }
    drop(draft);

    let names = scenario.agents();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let network = UnytNetwork::start(&names).await?;
    let executor = network.agent(EXECUTOR).key.to_string();
    // Both sides use this copy.
    let copy = Copy::of(template, &scenario, &executor)?;
    let native = Native::new(&copy.root)?;

    let published = network
        .agent(EXECUTOR)
        .publish(&copy.root.join(template), &scenario.agreement, |_| {})
        .await;
    let agreement = match published {
        Ok(agreement) => agreement,
        Err(error) => {
            report.publishing_refused = Some(format!("{error:#}"));
            return Ok(report);
        }
    };
    let mut previous = Value::Null;
    for (index, round) in scenario.rounds.iter().enumerate() {
        let run = Run {
            network: &network,
            native: &native,
            template,
            scenario: &scenario,
            agreement: &agreement,
            executor: &executor,
        };
        let round = run.round(index + 1, round, &previous).await?;
        let state = round.state();
        report.rounds.push(round);
        // Without a result on both sides there is no state to carry on from.
        match state {
            Some(state) => previous = state,
            None => break,
        }
    }
    report.rounds_planned = scenario.rounds.len();
    Ok(report)
}

struct Run<'a> {
    network: &'a UnytNetwork,
    native: &'a Native,
    template: &'a str,
    scenario: &'a Scenario,
    agreement: &'a Agreement,
    executor: &'a str,
}

impl Run<'_> {
    async fn round(
        &self,
        number: usize,
        round: &scenario::Round,
        previous: &Value,
    ) -> Result<Round> {
        let operator = self.network.agent(EXECUTOR);
        let id = &self.agreement.id;
        let mut sources: Vec<ActionHashB64> = Vec::new();
        for spend in &round.spends {
            let amounts: Vec<(u32, &str)> = spend
                .amount
                .iter()
                .map(|(unit, amount)| Ok((unit.parse()?, amount.as_str())))
                .collect::<Result<_>>()?;
            let amount = UnitMap::from(amounts);
            let payer = self.network.agent(&spend.by);
            let parked = payer.park_spend(id, operator, &spend.role, amount, json!({}));
            sources.push(parked.await.context("the payment into the agreement")?);
        }
        until("the executor sees every payment", || async {
            let parked = operator.parked_for(id).await?;
            ensure!(sources.iter().all(|source| parked.contains(source)));
            Ok(())
        })
        .await?;

        let given = self.resolve(&round.inputs);
        let time;
        let network = match operator.execute(id, Value::Object(given.clone())).await {
            Ok((run, hash)) => {
                time = run.executed_timestamp.to_string();
                Side::Ran {
                    inputs: serde_json::to_value(&*run.required_inputs)?,
                    output: serde_json::to_value(&*run.output)?,
                    run: Some(hash.to_string()),
                }
            }
            Err(error) => {
                time = "2026-01-01T00:00:00Z".to_owned();
                Side::Refused(format!("{error:#}"))
            }
        };
        let inputs = self
            .native_inputs(round, &sources, &given, previous)
            .await?;
        let native = self
            .native
            .run(json!({
                "template": self.template,
                "consumed_inputs": inputs["consumed_inputs"],
                "inputs": inputs["inputs"],
                "execution": {
                    "agreement": id.to_string(), "executor": self.executor, "time": time,
                },
            }))
            .await;
        let native = match native {
            Ok(output) => Side::Ran {
                inputs,
                output,
                run: None,
            },
            Err(error) => Side::Refused(error),
        };
        Ok(Round::new(number, native, network))
    }

    /// Replaces each `@name` with that agent's key.
    fn resolve(&self, inputs: &Map<String, Value>) -> Map<String, Value> {
        let key = |value: &Value| match value.as_str().and_then(|text| text.strip_prefix('@')) {
            Some(name) => json!(self.network.agent(name).key.to_string()),
            None => value.clone(),
        };
        let inputs = inputs.iter();
        inputs
            .map(|(name, value)| (name.clone(), key(value)))
            .collect()
    }

    /// Puts the inputs together by the agreement's own rules, as Unyt does.
    async fn native_inputs(
        &self,
        round: &scenario::Round,
        sources: &[ActionHashB64],
        given: &Map<String, Value>,
        previous: &Value,
    ) -> Result<Value> {
        let template = self.native.load(self.template)?;
        let aggregate = template
            .options
            .as_ref()
            .is_some_and(|options| options["aggregate_execution"] == true);
        ensure!(
            aggregate,
            "the lab runs only templates with `aggregate_execution`"
        );
        let file = &self.scenario.agreement;
        let rules = template.agreements.iter().find(|(name, _)| name == file);
        let rules = &rules.context("the scenario's agreement")?.1["input_rules"];
        let (mut consumed, mut inputs) = (Map::new(), Map::new());
        for rule in rules.as_array().context("input_rules")? {
            let name = rule["name"]
                .as_str()
                .context("the name of an input")?
                .to_owned();
            let instruction = &rule["instruction"];
            if let Some(role) = instruction["ProvidedBy"].as_str() {
                ensure!(
                    name == format!("{role}_allocations"),
                    "the lab can fill in only payments, and `{name}` is not one"
                );
                let spends = round.spends.iter().zip(sources);
                let links = spends.filter(|(spend, _)| spend.role == role);
                let links = links.map(|(spend, source)| {
                    let source = source.to_string();
                    let data = json!({ "amount": spend.amount, "source": source });
                    json!({ "data": data, "link_hash": source })
                });
                consumed.insert(name, links.collect());
            } else if instruction.get("ExecutorProvided").is_some() {
                if let Some(value) = given.get(&name) {
                    inputs.insert(name, json!({ "data": value }));
                }
            } else if instruction["Custom"] == "GetPreviousExecution" {
                inputs.insert(name, json!({ "data": previous }));
            } else if let Some(fixed) = instruction.get("Fixed") {
                inputs.insert(name, json!({ "data": fixed }));
            } else {
                anyhow::bail!("the lab cannot fill in `{name}`, which needs {instruction}");
            }
        }
        Ok(json!({ "consumed_inputs": consumed, "inputs": inputs }))
    }
}

/// `unyt/agreement-kit`, used as `hctk-mcp` uses it.
struct Native {
    registry: Registry,
    cx: Ctx,
    root: PathBuf,
}

impl Native {
    fn new(root: &Path) -> Result<Self> {
        let mut registry = Registry::new();
        hctk_agreement_kit::register(&mut registry, Some(root.to_owned()))?;
        Ok(Self {
            registry,
            cx: Ctx::new(Profile::resolve(PROFILE)?),
            root: root.to_owned(),
        })
    }

    fn load(&self, template: &str) -> Result<hctk_agreement_kit::Template> {
        Ok(hctk_agreement_kit::Template::load(&self.root, template)?)
    }

    /// The errors that `agreements.validate` finds. Warnings do not stop a run.
    async fn problems(&self, template: &str) -> Result<Vec<String>> {
        let input = json!({ "template": template });
        let answer = self
            .registry
            .call(&self.cx, "agreements.validate", input)
            .await?;
        let findings = answer["result"]["findings"]
            .as_array()
            .context("findings")?;
        let errors = findings
            .iter()
            .filter(|finding| finding["severity"] == "error");
        Ok(errors
            .map(|finding| {
                let part = |name: &str| finding[name].as_str().unwrap_or_default().to_owned();
                format!("{} [{}]: {}", part("file"), part("rule"), part("message"))
            })
            .collect())
    }

    async fn run(&self, input: Value) -> Result<Value, String> {
        let answer = self.registry.call(&self.cx, "agreements.run", input).await;
        let answer = answer.map_err(|error| error.message)?;
        Ok(answer["result"]["output"].clone())
    }
}

/// A copy of the template in the temporary directory, with the executor filled in.
struct Copy {
    root: PathBuf,
}

impl Copy {
    fn of(template: &str, scenario: &Scenario, executor: &str) -> Result<Self> {
        let name = format!("hctk-lab-{}-{template}", std::process::id());
        let copy = Self {
            root: std::env::temp_dir().join(name),
        };
        let (from, to) = (fixtures().join(template), copy.root.join(template));
        std::fs::create_dir_all(to.join("agreements"))?;
        for folder in ["", "agreements"] {
            for entry in std::fs::read_dir(from.join(folder))? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    std::fs::copy(entry.path(), to.join(folder).join(entry.file_name()))?;
                }
            }
        }
        if scenario.only_executor {
            let path = to.join("agreements").join(&scenario.agreement);
            let mut rules: Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
            rules["executor_rules"] = json!({ "AuthorizedExecutor": executor });
            std::fs::write(&path, serde_json::to_string_pretty(&rules)?)?;
        }
        Ok(copy)
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
