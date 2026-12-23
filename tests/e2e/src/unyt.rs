//! A local Unyt network of named agents, each on its own conductor. They find each other
//! through a server on this machine.

use crate::root;
use anyhow::{ensure, Context, Result};
use hctk_test_harness::{Conductors, LocalNetwork, Sandbox};
use hctk_unyt_types::engine::entries::global::lanes::{
    AddressBook, CommonRAVEAgreements, CommonSpecialAgents, LaneBasicProperties, LaneDefinition,
    UnitIssuerMap,
};
use hctk_unyt_types::engine::entries::{
    AcceptInput, AgreementDefInput, CodeTemplate, CommitmentInput, ExecutionEngine, ExecutorRules,
    FeeTerms, GlobalDefinition, MigrationConfig, Oracles, OtherOptions, ReceiptInput,
    SmartAgreement, SystemRAVEAgreements, TransactionFeeCompute, UnitDefinition,
};
use hctk_unyt_types::engine::{
    InitializeGlobalDefinition, LaneInit, NewUnit, UnitIndexMap, UnitMap,
};
use hctk_unyt_types::Fraction;
use holo_hash::{ActionHash, ActionHashB64, AgentPubKey};
use holochain_client::{
    AdminWebsocket, AllowedOrigins, AppWebsocket, AuthorizeSigningCredentialsPayload, CellId,
    CellInfo, ClientAgentSigner, ExternIO, InstallAppPayload, ZomeCallTarget,
};
use holochain_types::app::{AppBundleSource, RoleSettings};
use holochain_zome_types::prelude::Timestamp;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt::Debug;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const UNYT_ROLE: &str = "alliance";
pub const UNYT_ZOME: &str = "transactor";
/// The lane that [`UnytNetwork::start`] creates, and the symbol of its only unit.
pub const LANE: &str = "Test lane";
pub const SERVICE_UNIT: &str = "SVC";

/// Long enough that no definition expires during a test.
const WINDOW: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const VISIBLE: Duration = Duration::from_secs(60);

/// A file that `cargo xtask unyt fetch` put in place.
pub fn unyt_file(name: &str) -> PathBuf {
    let path = root().join(".hctk/unyt").join(name);
    assert!(
        path.exists(),
        "{} is missing: run `cargo xtask unyt fetch` first",
        path.display()
    );
    path
}

/// One agent, with a key that may call everything. Only the tests hold one of these.
pub struct UnytAgent {
    pub app_id: String,
    pub admin_port: u16,
    pub app_port: u16,
    pub key: AgentPubKey,
    cell: CellId,
    signer: ClientAgentSigner,
    app: AppWebsocket,
}

impl UnytAgent {
    pub async fn call<I, O>(&self, function: &str, input: I) -> Result<O>
    where
        I: Serialize + Debug,
        O: DeserializeOwned + Debug,
    {
        let output = self
            .app
            .call_zome(
                ZomeCallTarget::CellId(self.cell.clone()),
                UNYT_ZOME.into(),
                function.into(),
                ExternIO::encode(input)?,
            )
            .await
            .map_err(|e| anyhow::anyhow!("{} calling {function}: {e:?}", self.app_id))?;
        Ok(output.decode()?)
    }

    pub fn cell(&self) -> &CellId {
        &self.cell
    }

    /// Connects again after a restart, which ends the app token. The key and its grant
    /// are still good, so this writes nothing.
    async fn reconnect(&mut self) -> Result<()> {
        let admin = AdminWebsocket::connect((Ipv4Addr::LOCALHOST, self.admin_port), None).await?;
        // The admin interface answers before the app is running again.
        self.app = until("the app accepts connections", || {
            connect(&admin, &self.app_id, self.app_port, &self.signer)
        })
        .await?;
        Ok(())
    }
}

pub struct UnytNetwork {
    /// The progenitor first. It also collects the fees.
    agents: Vec<UnytAgent>,
    /// The hash of the lane's definition, which a transaction names.
    pub lane: ActionHash,
    // Last, so that the connections close first.
    conductors: Conductors,
}

/// One agent on a network of its own, with nothing defined. Enough to call the zomes.
pub struct LoneAgent {
    pub agent: UnytAgent,
    pub sandbox: Sandbox,
    // Last, so that the conductor stops first.
    _local: LocalNetwork,
}

impl LoneAgent {
    pub async fn start() -> Result<Self> {
        let local = LocalNetwork::start().await?;
        let sandbox = Sandbox::start_empty(&local).await?;
        let admin = open(&sandbox).await?;
        let key = admin.generate_agent_pub_key().await?;
        let name = key.to_string();
        let agent = install(&sandbox, &admin, "lone", Some(key), &name).await?;
        Ok(Self {
            agent,
            sandbox,
            _local: local,
        })
    }
}

/// The three transactions of one completed exchange.
#[derive(Debug)]
pub struct Exchange {
    pub commitment: ActionHashB64,
    pub accept: ActionHashB64,
    pub receipt: ActionHashB64,
}

impl UnytNetwork {
    /// A network with one lane, one service unit and a 1% fee on the base unit. Each
    /// name becomes an agent, whose app has that name too. The first is the progenitor.
    pub async fn start(names: &[&str]) -> Result<Self> {
        let mut conductors = Conductors::new().await?;
        let mut agents: Vec<UnytAgent> = Vec::new();
        for name in names {
            let sandbox = conductors.add(name).await?;
            let admin = open(sandbox).await?;
            // The DNA names its progenitor, so that key has to exist first.
            let key = admin.generate_agent_pub_key().await?;
            let progenitor = agents.first().map_or(&key, |agent| &agent.key).to_string();
            // This compiles the zomes, and ends before the next conductor starts.
            agents.push(install(sandbox, &admin, name, Some(key), &progenitor).await?);
        }
        let progenitor = agents.first().context("a network needs an agent")?;
        define_network(progenitor).await?;
        let lane = define_lane(progenitor).await?;
        let network = Self {
            agents,
            lane,
            conductors,
        };
        for name in names {
            network.sees_the_lane(name).await?;
        }
        Ok(network)
    }

    pub fn agent(&self, name: &str) -> &UnytAgent {
        let found = self.agents.iter().find(|agent| agent.app_id == name);
        found.unwrap_or_else(|| panic!("no agent `{name}`"))
    }

    pub fn sandbox(&self, name: &str) -> &Sandbox {
        self.conductors.get(name).expect("an agent's name")
    }

    /// Restarts one agent's conductor, and waits until the agent can be used again.
    pub async fn restart(&mut self, name: &str) -> Result<()> {
        self.conductors.restart(name).await?;
        let agent = self.agents.iter_mut().find(|agent| agent.app_id == name);
        agent.context("an agent's name")?.reconnect().await?;
        self.sees_the_lane(name).await
    }

    async fn sees_the_lane(&self, name: &str) -> Result<()> {
        let agent = self.agent(name);
        until("the lane is visible", || async {
            let lanes: Vec<Value> = agent.call("get_all_lane", ()).await?;
            ensure!(lanes.len() == 1, "{name} sees {} lanes", lanes.len());
            let _: Value = agent.call("get_current_global_definition", ()).await?;
            Ok(())
        })
        .await
    }

    /// `payer` gives 10 of the base unit to `payee`, and gets 5 of the service unit.
    pub async fn exchange(&self, payer: &str, payee: &str, note: &str) -> Result<Exchange> {
        let (payer, payee) = (self.agent(payer), self.agent(payee));
        let commitment: ActionHashB64 = payer
            .call(
                "create_commitment",
                CommitmentInput {
                    counterparty: payee.key.clone().into(),
                    amount: UnitMap::from(vec![(0, "-10"), (1, "5")]),
                    note: Some(note.to_owned()),
                    lane_definitions: vec![self.lane.clone()],
                },
            )
            .await?;
        let accept: ActionHashB64 = until("the commitment can be accepted", || {
            payee.call(
                "create_accept",
                AcceptInput {
                    commitment: commitment.clone(),
                    note: None,
                },
            )
        })
        .await?;
        let receipt: ActionHashB64 = until("the accept can be receipted", || {
            payer.call(
                "create_receipt_for_accept",
                ReceiptInput {
                    hash: accept.clone(),
                    note: None,
                },
            )
        })
        .await?;
        Ok(Exchange {
            commitment,
            accept,
            receipt,
        })
    }
}

/// Tries until it works or the deadline passes. The DHT is only eventually consistent.
pub async fn until<T, F>(what: &str, attempt: impl Fn() -> F) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    let deadline = Instant::now() + VISIBLE;
    loop {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(error) if Instant::now() > deadline => {
                return Err(error.context(format!("waited {VISIBLE:?} until {what}")));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
        }
    }
}

/// Connects to a new sandbox and opens its app port.
async fn open(sandbox: &Sandbox) -> Result<AdminWebsocket> {
    let admin = AdminWebsocket::connect((Ipv4Addr::LOCALHOST, sandbox.admin_port()), None).await?;
    admin
        .attach_app_interface(sandbox.app_port(), None, AllowedOrigins::Any, None)
        .await?;
    Ok(admin)
}

async fn install(
    sandbox: &Sandbox,
    admin: &AdminWebsocket,
    app_id: &str,
    key: Option<AgentPubKey>,
    progenitor: &str,
) -> Result<UnytAgent> {
    let modifiers = serde_json::from_value(json!({
        "network_seed": "hctk-test",
        "properties": { "progenitor_pubkey": progenitor },
    }))?;
    let settings = RoleSettings::Provisioned {
        membrane_proof: None,
        modifiers: Some(modifiers),
        init_properties: None,
    };
    let app = admin
        .install_app(InstallAppPayload {
            source: AppBundleSource::Path(unyt_file("unyt.happ")),
            agent_key: key,
            installed_app_id: Some(app_id.to_owned()),
            network_seed: None,
            roles_settings: Some(HashMap::from([(UNYT_ROLE.to_owned(), settings)])),
            ignore_genesis_failure: false,
            restore_from_dht: false,
        })
        .await?;
    admin.enable_app(app_id.to_owned()).await?;
    let cell = match app.cell_info[UNYT_ROLE].first() {
        Some(CellInfo::Provisioned(cell)) => cell.cell_id.clone(),
        other => anyhow::bail!("{app_id} has no cell: {other:?}"),
    };
    let signer = ClientAgentSigner::default();
    signer.add_credentials(
        cell.clone(),
        admin
            .authorize_signing_credentials(AuthorizeSigningCredentialsPayload {
                cell_id: cell.clone(),
                functions: None,
            })
            .await?,
    );
    let app = connect(admin, app_id, sandbox.app_port(), &signer).await?;
    Ok(UnytAgent {
        app_id: app_id.to_owned(),
        admin_port: sandbox.admin_port(),
        app_port: sandbox.app_port(),
        key: cell.agent_pubkey().clone(),
        cell,
        signer,
        app,
    })
}

async fn connect(
    admin: &AdminWebsocket,
    app_id: &str,
    app_port: u16,
    signer: &ClientAgentSigner,
) -> Result<AppWebsocket> {
    let token = admin.issue_app_auth_token(app_id.to_owned().into()).await?;
    let address = (Ipv4Addr::LOCALHOST, app_port);
    Ok(AppWebsocket::connect(address, token.token, signer.clone().into(), None).await?)
}

/// Publishes one agreement from the pinned library.
async fn agreement(
    progenitor: &UnytAgent,
    title: &str,
    executor: Option<&AgentPubKey>,
    credit: Option<Value>,
) -> Result<ActionHashB64> {
    let dir = unyt_file("library").join(title);
    let text = |name: &str| std::fs::read_to_string(dir.join(name)).context(name.to_owned());
    let options: OtherOptions = serde_json::from_str(&text("other_options.json")?)?;
    let definition: AgreementDefInput =
        serde_json::from_str(&text("agreement_definition_input.json")?)?;
    let template: ActionHashB64 = progenitor
        .call(
            "create_code_template",
            CodeTemplate {
                version: "0.0.0".parse()?,
                title: title.to_owned(),
                execution_engine: ExecutionEngine::Rhai,
                // The engine wants the script as a MessagePack string.
                execution_code: ExternIO::encode(text("execution_code.rhai")?)?.0,
                agreement_definition_input: definition,
                runtime_input_signature: serde_json::from_str(&text(
                    "runtime_input_signature.json",
                )?)?,
                output_signature: serde_json::from_str(&text("output_signature.json")?)?,
                one_time_run: options.one_time_run,
                aggregate_execution: options.aggregate_execution,
                tags: options.tags,
                permissions: options.permissions,
            },
        )
        .await?;
    let mut rules: Value = serde_json::from_str(&text("agreements/agreement_rules_1.json")?)?;
    if let Some(credit) = credit {
        rules["input_rules"][0]["instruction"]["Fixed"] = credit;
    }
    progenitor
        .call(
            "create_smart_agreement",
            SmartAgreement {
                title: rules["title"].as_str().unwrap_or_default().to_owned(),
                version: "0.0.0".parse()?,
                code_template_id: template.into(),
                input_rules: serde_json::from_value(rules["input_rules"].clone())?,
                roles: serde_json::from_value(rules["roles"].clone())?,
                executor_rules: executor.map_or(ExecutorRules::Any, |agent| {
                    ExecutorRules::AuthorizedExecutor(agent.clone().into())
                }),
                tags: serde_json::from_value(rules["tags"].clone())?,
                permissions: serde_json::from_value(rules["permissions"].clone())?,
            },
        )
        .await
}

fn definition(progenitor: &AgentPubKey, credit: &ActionHashB64) -> Result<LaneDefinition> {
    let now = Timestamp::now();
    Ok(LaneDefinition {
        effective_start_date: now,
        expiration_date: (now + WINDOW)?,
        special_agents: CommonSpecialAgents {
            bridging_agent: AddressBook {
                pub_key: progenitor.clone().into(),
                address_book_data: Value::Null,
            },
            reserver: None,
            ops_accounts: Vec::new(),
            service_infrastructure_account: None,
            unit_issuers: UnitIssuerMap::new(),
        },
        rave_agreements: CommonRAVEAgreements {
            credit_limit_adjustment: Some(credit.clone()),
            bridging_agreement: None,
            proof_of_service: credit.clone(),
        },
        additional_special_agents: Vec::new(),
        additional_rave_agreements: Vec::new(),
        service_units: UnitIndexMap::new(),
    })
}

async fn define_network(progenitor: &UnytAgent) -> Result<()> {
    let limits = json!({ "0": "10000", "1": "10000" });
    let credit = agreement(
        progenitor,
        "__system_credit_limit_computation",
        None,
        Some(limits),
    )
    .await?;
    let collection = agreement(
        progenitor,
        "__system_transaction_fee_collection",
        Some(&progenitor.key),
        None,
    )
    .await?;
    let _: ActionHash = progenitor
        .call(
            "initialize_global_definition",
            InitializeGlobalDefinition {
                global_definition: GlobalDefinition {
                    lane_def: definition(&progenitor.key, &credit)?,
                    oracles: Oracles {
                        pricing_oracle: None,
                    },
                    system_rave_agreements: SystemRAVEAgreements {
                        compute_credit_limit: credit,
                        compute_transaction_fee: TransactionFeeCompute {
                            agreement: collection,
                            unit_fees: Vec::new(),
                        },
                    },
                    migration: MigrationConfig::default(),
                    unit_recovery: None,
                },
                new_unit_definitions: vec![NewUnit {
                    definition: UnitDefinition::base_unit(),
                    fee: Some(FeeTerms {
                        spender_pay_percent: Fraction::new(1, 100)?,
                        fee_cap: None,
                        fee_trigger: "1000".parse()?,
                        exempt_agents: Vec::new(),
                    }),
                }],
                migration: None,
            },
        )
        .await?;
    Ok(())
}

async fn define_lane(progenitor: &UnytAgent) -> Result<ActionHash> {
    let current: hctk_unyt_types::engine::GlobalDefinitionExt =
        progenitor.call("get_current_global_definition", ()).await?;
    let credit = current.system_rave_agreements.compute_credit_limit;
    let lane: ActionHashB64 = progenitor
        .call(
            "initialize_lane",
            LaneInit {
                basic_properties: LaneBasicProperties {
                    name: LANE.to_owned(),
                    abbreviation: "TL".to_owned(),
                    description: "A lane for the tests".to_owned(),
                    url: String::new(),
                    theme: String::new(),
                    lane_editors: Vec::new(),
                },
                definition: definition(&progenitor.key, &credit)?,
                unit_definitions: vec![UnitDefinition {
                    unit_symbol: SERVICE_UNIT.to_owned(),
                    unit_name: "Service".to_owned(),
                    unit_description: "A service unit for the tests".to_owned(),
                    ..UnitDefinition::base_unit()
                }],
            },
        )
        .await?;
    Ok(lane.into())
}
