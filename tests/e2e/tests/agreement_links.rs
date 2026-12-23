//! Definition of done for the agreement links and `unyt.draft_match`, with real agreements
//! and real payments. Both programs only read and draft: every write here is by the test's
//! own key, in the place of a person who uses Unyt.

use hctk_e2e::*;
use hctk_unyt_types::engine::entries::SmartAgreementExt;
use hctk_unyt_types::engine::GlobalDefinitionExt;
use holo_hash::ActionHashB64;
use serde_json::{json, Value};
use std::path::PathBuf;

struct Alice {
    args: [String; 4],
    mcp: McpClient,
}

impl Alice {
    fn ask(&mut self, tool: &str, input: Value) -> Result<Value, Value> {
        self.mcp
            .call(tool, input)
            .map(|answer| answer["result"].clone())
    }

    /// Drafts a payment into an agreement.
    fn pay_into(&mut self, agreement: &ActionHashB64, more: Value) -> Result<Value, Value> {
        let mut input = json!({
            "kind": "agreement_pay", "agreement": agreement.to_string(), "role": "spender",
            "amounts": [{ "unit": "ZF", "amount": "2" }],
        });
        for (name, value) in more.as_object().unwrap() {
            input[name] = value.clone();
        }
        self.ask("unyt_payment_draft", input)
    }

    fn refused(&mut self, agreement: &ActionHashB64, more: Value, expected: &str) {
        let error = self.pay_into(agreement, more).unwrap_err();
        assert_eq!(error["code"], "INVALID_INPUT", "{error}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains(expected),
            "`{expected}` is not in: {message}"
        );
    }

    /// The candidates for a draft, after both programs gave the same ones.
    fn candidates(&mut self, draft: &Value, since: Option<&Value>) -> Vec<String> {
        let mut input = json!({ "link": draft["link"] });
        if let Some(since) = since {
            input["since"] = since.clone();
        }
        let text = input.to_string();
        let mut args = vec!["unyt", "draft_match", "--input-json", &text, "--json"];
        args.extend(self.args.iter().map(String::as_str));
        let cli = hctk(&args, &[]);
        let found = self.ask("unyt_draft_match", input).unwrap();
        assert_eq!(cli.json()["result"], found);
        // The word appears only where it is denied.
        let meaning = found["meaning"].as_str().unwrap();
        assert!(meaning.contains("does not show"), "{meaning}");
        assert_eq!(found.to_string().matches("paid").count(), 1, "{found}");
        let found = found["candidates"].as_array().unwrap().iter();
        found
            .map(|one| one["transaction"]["id"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// `aggregate_payment`, but it runs only once.
fn runs_once() -> PathBuf {
    let from = root().join("fixtures/agreements/aggregate_payment");
    let to = std::env::temp_dir().join(format!("hctk-runs-once-{}", std::process::id()));
    std::fs::create_dir_all(to.join("agreements")).unwrap();
    for file in [
        "agreement_definition_input.json",
        "agreements/agreement_rules_1.json",
        "execution_code.rhai",
        "output_signature.json",
        "runtime_input_signature.json",
    ] {
        std::fs::copy(from.join(file), to.join(file)).unwrap();
    }
    let options = std::fs::read_to_string(from.join("other_options.json")).unwrap();
    let options = options.replace("\"one_time_run\": false", "\"one_time_run\": true");
    assert!(options.contains("true"));
    std::fs::write(to.join("other_options.json"), options).unwrap();
    to
}

#[tokio::test]
async fn only_public_agreements_are_drafted_and_every_candidate_is_returned() {
    let network = UnytNetwork::start(&["operator", "alice"]).await.unwrap();
    let (operator, alice) = (network.agent("operator"), network.agent("alice"));
    let template = root().join("fixtures/agreements/aggregate_payment");
    let public = |rules: &mut Value| rules["tags"] = json!([{ "Public": "hosting" }]);

    let open = operator.publish(&template, RULES, public).await.unwrap().id;
    let untagged = |rules: &mut Value| rules["tags"] = json!([]);
    let untagged = operator
        .publish(&template, RULES, untagged)
        .await
        .unwrap()
        .id;
    // The fixture has the tag of an example.
    let example = operator.publish(&template, RULES, |_| {}).await.unwrap().id;
    let lane = network.lane.clone();
    let of_lane = |rules: &mut Value| {
        rules["tags"] = json!([{ "Public": "hosting" }]);
        rules["permissions"] = json!({ "Lane": lane });
    };
    let of_lane = operator.publish(&template, RULES, of_lane).await.unwrap();
    // The app writes the next version without the lane's permissions.
    let edited = operator.update(&of_lane, &template, RULES, public);
    let edited = edited.await.unwrap().id;
    let of_lane = of_lane.id;
    let first = operator.publish(&template, RULES, public).await.unwrap();
    let retitled = |rules: &mut Value| {
        public(rules);
        rules["title"] = json!("Second version");
    };
    let newer = operator.update(&first, &template, RULES, retitled);
    let newer = newer.await.unwrap().id;
    let first = first.id;
    let global: GlobalDefinitionExt = operator
        .call("get_current_global_definition", ())
        .await
        .unwrap();
    let system = global.system_rave_agreements.compute_credit_limit;
    let once = runs_once();
    let once_id = operator.publish(&once, RULES, public).await.unwrap().id;
    std::fs::remove_dir_all(&once).unwrap();

    // `alice` sees them all.
    for id in [
        &open, &untagged, &example, &of_lane, &edited, &first, &newer, &once_id,
    ] {
        let visible = until("the agreement has arrived", || {
            let id: holo_hash::ActionHash = id.clone().into();
            alice.call::<_, SmartAgreementExt>("get_smart_agreement", id)
        });
        visible.await.unwrap();
    }
    let credentials = grant(&network, alice);
    let args = [
        "--profile",
        UNYT_PROFILE,
        "--credentials",
        credentials.to_str().unwrap(),
    ]
    .map(str::to_owned);
    let mut server = vec!["unyt"];
    server.extend(args.iter().map(String::as_str));
    let mcp = McpClient::connect_to(&server, &[]);
    let mut drafts = Alice { args, mcp };

    // Refused, each with its reason.
    drafts.refused(&example, json!({}), "an example agreement");
    drafts.refused(&of_lane, json!({}), "a lane agreement");
    drafts.refused(&edited, json!({}), "a lane agreement");
    drafts.refused(&system, json!({ "role": "x" }), "a system agreement");
    drafts.refused(&open, json!({ "role": "executor" }), "executor");
    drafts.refused(&open, json!({ "role": "payer" }), "It has: spender");
    drafts.refused(
        &open,
        json!({ "kind": "agreement_request" }),
        "agreement_pay",
    );
    drafts.refused(
        &open,
        json!({ "inputs": { "return_address": "x" } }),
        "return_address",
    );
    let receiver = json!({ "inputs": { "receiver": alice.key.to_string() } });
    drafts.refused(&open, receiver, "not an input");

    // A public one is drafted for the agent's own network, which nobody had to name.
    let draft = drafts.pay_into(&open, json!({})).unwrap();
    let dna = alice.cell().dna_hash();
    assert_eq!(
        draft["link"],
        format!("unyt-app-dev://{dna}/agreement-pay?agreement={open}&role=spender&amount=2%20ZF")
    );
    assert_eq!(draft["agreement"]["newest"], open.to_string());
    assert_eq!(draft["moves_funds"], false);
    let loose = drafts.pay_into(&untagged, json!({})).unwrap();
    assert!(
        loose["not_checked"].to_string().contains("newer version"),
        "{loose}"
    );
    // A link may name an old version. The form opens the newest one.
    let old = drafts.pay_into(&first, json!({})).unwrap();
    assert_eq!(old["agreement"]["named"], first.to_string(), "{old}");
    assert_eq!(old["agreement"]["newest"], newer.to_string(), "{old}");
    assert_eq!(old["agreement"]["untrusted_title"], "Second version");
    let elsewhere = json!({ "network": "uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw" });
    let error = drafts.pay_into(&open, elsewhere).unwrap_err();
    assert_eq!(error["code"], "ENVIRONMENT_MISMATCH", "{error}");

    // The one that runs once can be drafted until it has run.
    drafts.pay_into(&once_id, json!({})).unwrap();
    let two = || amount(&[(0, "2")]);
    for id in [&once_id, &open] {
        let spend = alice.park_spend(id, operator, "spender", two(), json!({}));
        spend.await.unwrap();
    }
    let arrived = until("the spend has arrived", || async {
        anyhow::ensure!(operator.parked_for(&once_id).await?.len() == 1);
        Ok(())
    });
    arrived.await.unwrap();
    let receiver = json!({ "receiver": operator.key.to_string() });
    operator.execute(&once_id, receiver).await.unwrap();
    let refused = until("alice knows that it ran", || {
        let answer = drafts_message(&drafts.args, &once_id);
        async move {
            anyhow::ensure!(answer.contains("already ran"), "{answer}");
            Ok(())
        }
    });
    refused.await.unwrap();
    drafts.refused(&once_id, json!({}), "already ran");

    // Its spend is not a candidate for the other agreement.
    assert_eq!(drafts.candidates(&draft, None).len(), 1);

    // Two payments that look the same are two candidates.
    let pay = json!({
        "kind": "pay", "to": operator.key.to_string(), "memo": "Order 7",
        "amounts": [{ "unit": "ZF", "amount": "4" }],
    });
    let first = drafts.ask("unyt_payment_draft", pay.clone()).unwrap();
    assert_eq!(drafts.candidates(&first, None), Vec::<String>::new());
    let four = || amount(&[(0, "-4")]);
    let one = alice
        .commit(operator, four(), "Order 7", &network.lane)
        .await
        .unwrap();
    let second = drafts.ask("unyt_payment_draft", pay).unwrap();
    let two = alice
        .commit(operator, four(), "Order 7", &network.lane)
        .await
        .unwrap();
    let (one, two) = (one.to_string(), two.to_string());
    assert_eq!(drafts.candidates(&first, None), [two.clone(), one]);
    assert_eq!(
        drafts.candidates(&second, Some(&second["drafted_at"])),
        [two]
    );

    // An offer to trade is matched on both of its sides.
    let offer = amount(&[(0, "-3"), (1, "1")]);
    let offer = alice.propose(operator, offer, &network.lane).await.unwrap();
    let mut trade = json!({
        "kind": "trade", "to": operator.key.to_string(),
        "give": [{ "unit": "ZF", "amount": "3" }], "get": [{ "unit": "SVC", "amount": "1" }],
    });
    let draft = drafts.ask("unyt_payment_draft", trade.clone()).unwrap();
    assert_eq!(drafts.candidates(&draft, None), [offer.to_string()]);
    trade["get"][0]["amount"] = json!("2");
    let draft = drafts.ask("unyt_payment_draft", trade).unwrap();
    assert_eq!(drafts.candidates(&draft, None), Vec::<String>::new());

    let bad = drafts.ask(
        "unyt_draft_match",
        json!({ "link": "https://example.com/x" }),
    );
    assert_eq!(bad.unwrap_err()["code"], "INVALID_INPUT");
    assert!(drafts.mcp.close(), "the server did not stop cleanly");
}

/// What `hctk` says to a draft into this agreement.
fn drafts_message(args: &[String; 4], agreement: &ActionHashB64) -> String {
    let input = json!({
        "kind": "agreement_pay", "agreement": agreement.to_string(), "role": "spender",
        "amounts": [{ "unit": "ZF", "amount": "2" }],
    });
    let text = input.to_string();
    let mut command = vec!["unyt", "payment", "draft", "--input-json", &text, "--json"];
    command.extend(args.iter().map(String::as_str));
    hctk(&command, &[]).json()["message"].to_string()
}
