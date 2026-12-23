//! Records real accounts for the auditor's tests, each from a local network of its own.
//! Only needed if a new Unyt release changes its types. Inside `nix develop`, after
//! `cargo xtask unyt fetch`:
//!
//! `cargo nextest run -p hctk-e2e --test recordings --run-ignored only`
//!
//! Nothing here checks a rule. `unyt/auditor` does that with the files.

use hctk_conductor_client::Session;
use hctk_e2e::*;
use hctk_ledger::{Head, Source};
use hctk_ops::Ctx;
use hctk_profile::Profile;
use hctk_unyt_types::engine::{GlobalDefinitionExt, UnitMap};
use serde_json::json;
use std::sync::Arc;

/// The progenitor, who collects the fees and runs agreements, and the two who trade.
const AGENTS: [&str; 3] = ["operator", "alice", "bob"];

/// What `alice` gives and gets.
fn offer(gives: &str, gets: &str) -> UnitMap {
    amount(&[(0, &format!("-{gives}")), (1, gets)])
}

/// The same, as `bob` sees it.
fn answer(gets: &str, gives: &str) -> UnitMap {
    amount(&[(0, gets), (1, &format!("-{gives}"))])
}

/// Writes `fixtures/unyt/<scenario>/<agent>.json` for each agent.
async fn record(network: &UnytNetwork, scenario: &str, agents: &[&str]) {
    let folder = root().join("fixtures/unyt").join(scenario);
    std::fs::create_dir_all(&folder).unwrap();
    for name in agents {
        let credentials = grant(network, network.agent(name));
        let source = Source::Conductor(Arc::new(Session::new(Some(credentials))));
        let cx = Ctx::new(Profile::resolve(UNYT_PROFILE).unwrap());
        let started = std::time::Instant::now();
        let read = until("the network has seen the whole chain", || async {
            let (book, reading) = source.book(&cx, true).await?;
            let chain = book.chain.as_ref().expect("a live account has a chain");
            let newest = chain.records[0].position;
            anyhow::ensure!(chain.head == Head::Seen { position: newest });
            anyhow::ensure!(
                book.complete && book.unread().is_empty(),
                "{:?}",
                book.unread()
            );
            Ok((book, reading))
        });
        let (book, reading) = read.await.unwrap();
        eprintln!("{scenario}/{name}: {reading:?} in {:?}", started.elapsed());
        let mut book = Arc::into_inner(book).unwrap();
        for tx in &book.history {
            let state = source.state(&cx, &tx.id.clone().into()).await.unwrap();
            book.states.insert(tx.id.to_string(), state);
        }
        let text = serde_json::to_string_pretty(&book).unwrap();
        std::fs::write(folder.join(format!("{name}.json")), text + "\n").unwrap();
    }
}

#[tokio::test]
#[ignore = "overwrites committed files"]
async fn proposal_and_commitment() {
    let network = UnytNetwork::start(&AGENTS).await.unwrap();
    let (alice, bob) = (network.agent("alice"), network.agent("bob"));
    let proposal = alice.propose(bob, offer("10", "5"), &network.lane).await;
    let commitment = bob.commit_to(&proposal.unwrap()).await.unwrap();
    let accept = alice.accept(&commitment).await.unwrap();
    bob.receipt(&accept).await.unwrap();
    record(&network, "proposal_and_commitment", &AGENTS[1..]).await;
}

#[tokio::test]
#[ignore = "overwrites committed files"]
async fn proposal_and_rejection() {
    let network = UnytNetwork::start(&AGENTS).await.unwrap();
    let (alice, bob) = (network.agent("alice"), network.agent("bob"));
    let proposal = alice.propose(bob, offer("10", "5"), &network.lane).await;
    let rejection = bob.reject(&proposal.unwrap()).await.unwrap();
    alice.reclaim(&rejection).await.unwrap();
    record(&network, "proposal_and_rejection", &AGENTS[1..]).await;
}

#[tokio::test]
#[ignore = "overwrites committed files"]
async fn counter_proposal() {
    let network = UnytNetwork::start(&AGENTS).await.unwrap();
    let (alice, bob) = (network.agent("alice"), network.agent("bob"));
    // Each has made a proposal that is over by the time that they agree.
    let first = alice.propose(bob, offer("10", "5"), &network.lane).await;
    let second = bob.counter(&first.unwrap(), answer("12", "4")).await;
    let third = alice.counter(&second.unwrap(), offer("11", "4")).await;
    let commitment = bob.commit_to(&third.unwrap()).await.unwrap();
    let accept = alice.accept(&commitment).await.unwrap();
    bob.receipt(&accept).await.unwrap();
    // And one that ends in a rejection.
    let first = alice.propose(bob, offer("3", "2"), &network.lane).await;
    let second = bob.counter(&first.unwrap(), answer("4", "2")).await;
    let rejection = alice.reject(&second.unwrap()).await.unwrap();
    bob.reclaim(&rejection).await.unwrap();
    record(&network, "counter_proposal", &AGENTS[1..]).await;
}

#[tokio::test]
#[ignore = "overwrites committed files"]
async fn rejected_commitment() {
    let network = UnytNetwork::start(&AGENTS).await.unwrap();
    let (alice, bob) = (network.agent("alice"), network.agent("bob"));
    let given = offer("10", "5");
    let direct = alice.commit(bob, given, "direct", &network.lane).await;
    let rejection = bob.reject(&direct.unwrap()).await.unwrap();
    alice.reclaim(&rejection).await.unwrap();
    // The commitment to a proposal, rejected by the one who proposed.
    let proposal = alice.propose(bob, offer("6", "3"), &network.lane).await;
    let commitment = bob.commit_to(&proposal.unwrap()).await.unwrap();
    let rejection = alice.reject(&commitment).await.unwrap();
    bob.reclaim(&rejection).await.unwrap();
    record(&network, "rejected_commitment", &AGENTS[1..]).await;
}

#[tokio::test]
#[ignore = "overwrites committed files"]
async fn parked_spend_and_run() {
    let network = UnytNetwork::start(&AGENTS).await.unwrap();
    let [operator, alice, bob] = AGENTS.map(|name| network.agent(name));
    let template = root().join("fixtures/agreements/aggregate_payment");
    let agreement = operator.publish(&template, RULES, |_| {}).await.unwrap().id;
    for (payer, paid) in [(alice, "20"), (bob, "7")] {
        let paid = amount(&[(0, paid)]);
        let spend = payer.park_spend(&agreement, operator, "spender", paid, json!({}));
        spend.await.unwrap();
    }
    let parked = until("both spends have arrived", || async {
        let parked = operator.parked_for(&agreement).await?.len();
        anyhow::ensure!(parked == 2, "{parked} of 2");
        Ok(())
    });
    parked.await.unwrap();
    let receiver = json!({ "receiver": bob.key.to_string() });
    let (_, run) = operator.execute(&agreement, receiver).await.unwrap();
    bob.collect(&run).await.unwrap();
    // Paying the fee by hand is a spend without a fee. What is owed stays owed.
    let global: GlobalDefinitionExt = alice
        .call("get_current_global_definition", ())
        .await
        .unwrap();
    let fees = global.system_rave_agreements.compute_transaction_fee;
    let paid = amount(&[(0, "0.2")]);
    let spend = alice.park_spend(&fees.agreement, operator, "spender", paid, json!({}));
    spend.await.unwrap();
    record(&network, "parked_spend_and_run", &AGENTS).await;
}

/// Unyt itself pays off the fees, just before the first spend after they reach the trigger.
#[tokio::test]
#[ignore = "overwrites committed files"]
async fn fee_collection() {
    let network = UnytNetwork::with_fee_trigger(&AGENTS, "0.15")
        .await
        .unwrap();
    let [operator, alice, _] = AGENTS.map(|name| network.agent(name));
    let template = root().join("fixtures/agreements/aggregate_payment");
    let agreement = operator.publish(&template, RULES, |_| {}).await.unwrap().id;
    for paid in ["20", "5"] {
        let paid = amount(&[(0, paid)]);
        let spend = alice.park_spend(&agreement, operator, "spender", paid, json!({}));
        spend.await.unwrap();
    }
    record(&network, "fee_collection", &["alice"]).await;
}
