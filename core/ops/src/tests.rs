use super::*;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

struct Probe {
    meta: OpMeta,
    delay: Duration,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProbeIn {
    n: u32,
}

#[derive(Serialize, JsonSchema)]
struct Inner {
    n: u32,
}

#[derive(Serialize, JsonSchema)]
struct ProbeOut {
    inner: Inner,
}

#[async_trait]
impl Operation for Probe {
    type In = ProbeIn;
    type Out = ProbeOut;
    fn meta(&self) -> &OpMeta {
        &self.meta
    }
    async fn run(&self, _: &Ctx, input: ProbeIn) -> Result<ProbeOut, ToolError> {
        tokio::time::sleep(self.delay).await;
        Ok(ProbeOut {
            inner: Inner { n: input.n },
        })
    }
}

fn probe(name: &'static str, effect: Effect, delay: u64) -> Probe {
    Probe {
        meta: OpMeta::new(name, "A probe.", effect, Duration::from_secs(5)),
        delay: Duration::from_secs(delay),
    }
}

fn cx() -> Ctx {
    let profile = include_str!("../../../profiles/unyt-1.0.toml");
    Ctx::new(Profile::parse(profile).expect("shipped profile"))
}

fn registry(ops: Vec<Probe>) -> Registry {
    let mut registry = Registry::new();
    for op in ops {
        registry.register(op).unwrap();
    }
    registry
}

#[test]
fn mcp_refuses_any_write_operation() {
    let reads = vec![
        probe("a.local", Effect::ReadLocal, 0),
        probe("a.network", Effect::ReadNetwork, 0),
        probe("a.draft", Effect::Draft, 0),
    ];
    let mut registry = registry(reads);
    assert!(registry.clone().for_mcp().is_ok());

    registry
        .register(probe("a.spend", Effect::Write, 0))
        .unwrap();
    let error = registry.for_mcp().err().expect("must refuse");
    assert_eq!(error.code, ErrorCode::PolicyDenied);
    assert!(error.message.contains("a.spend"));
}

#[test]
fn clashing_and_invalid_names_are_refused() {
    let mut registry = registry(vec![probe("a.b", Effect::ReadLocal, 0)]);
    for name in ["a.b", "a_b", "A.c", "a..c", "", "a b", "1.a"] {
        assert!(
            registry
                .register(probe(name, Effect::ReadLocal, 0))
                .is_err(),
            "accepted {name:?}"
        );
    }
}

#[tokio::test]
async fn results_and_errors_name_the_environment() {
    let registry = registry(vec![probe("a.b", Effect::ReadLocal, 0)]);
    assert_eq!(
        registry
            .call(&cx(), "a.b", json!({ "n": 7 }))
            .await
            .unwrap(),
        json!({ "environment": "sandbox", "profile": "unyt-1.0", "result": { "inner": { "n": 7 } } })
    );
    for input in [json!({ "n": -1 }), json!({ "n": 1, "x": 2 }), json!(null)] {
        let error = registry.call(&cx(), "a.b", input).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidInput);
        assert_eq!(error.context["environment"], "sandbox");
    }
    let missing = registry.call(&cx(), "nope", json!({})).await.unwrap_err();
    assert_eq!(missing.code, ErrorCode::InvalidInput);
}

#[tokio::test(start_paused = true)]
async fn a_timed_out_write_has_an_unknown_outcome() {
    let registry = registry(vec![
        probe("a.read", Effect::ReadNetwork, 60),
        probe("a.write", Effect::Write, 60),
    ]);
    let read = registry
        .call(&cx(), "a.read", json!({ "n": 1 }))
        .await
        .unwrap_err();
    assert_eq!(
        (read.code, read.retry),
        (ErrorCode::RequestTimeout, Retry::AfterBackoff)
    );
    let write = registry
        .call(&cx(), "a.write", json!({ "n": 1 }))
        .await
        .unwrap_err();
    assert_eq!(
        (write.code, write.retry),
        (ErrorCode::OutcomeUnknown, Retry::Never)
    );
    assert_eq!(
        ToolError::request_timeout(Effect::Write, "").retry,
        Retry::Never
    );
}

/// The table in section 4 of the Phase 1 plan.
#[test]
fn codes_match_the_published_table() {
    let table = [
        ("INVALID_INPUT", "after_change", 2),
        ("SYMBOL_NOT_IN_PINNED_VERSION", "after_change", 2),
        ("VERSION_MISMATCH", "never", 3),
        ("DNA_HASH_MISMATCH", "never", 3),
        ("CONDUCTOR_UNAVAILABLE", "after_backoff", 4),
        ("REQUEST_TIMEOUT", "after_backoff", 5),
        ("ZOME_CALL_UNAUTHORISED", "never", 6),
        ("POLICY_DENIED", "never", 6),
        ("ENVIRONMENT_MISMATCH", "never", 6),
        ("APPROVAL_REQUIRED", "after_change", 7),
        ("APPROVAL_EXPIRED", "after_change", 7),
        ("APPROVAL_DIGEST_MISMATCH", "after_change", 7),
        ("OUTCOME_UNKNOWN", "never", 8),
        ("ZOME_ERROR", "after_change", 9),
        ("DECODE_ERROR", "after_change", 9),
    ];
    let actual = ErrorCode::ALL.map(|code| {
        let error = ToolError::new(code, "m");
        let json = error.to_json();
        assert_eq!(json["code"], code.to_string());
        (
            json["code"].as_str().unwrap().to_owned(),
            json["retry"].as_str().unwrap().to_owned(),
            error.exit_code(),
        )
    });
    let expected = table.map(|(code, retry, exit)| (code.to_owned(), retry.to_owned(), exit));
    assert_eq!(actual, expected);
}

#[test]
fn output_schema_keeps_references_resolvable() {
    let registry = registry(vec![probe("a.b", Effect::ReadLocal, 0)]);
    let schema = Registry::output_schema(registry.get("a.b").unwrap().as_ref());
    assert_eq!(
        schema["properties"]["result"]["properties"]["inner"]["$ref"],
        "#/$defs/Inner"
    );
    assert!(schema["$defs"]["Inner"].is_object());
}

/// A live profile, with a line for its `[limits]`.
fn live(limits: &str) -> Ctx {
    let profile = include_str!("../../../profiles/unyt-1.0.toml")
        .replace("environment = \"sandbox\"", "environment = \"live\"")
        .replace(
            "link_base = \"unyt-app-dev://\"",
            "link_base = \"https://link.unyt.co\"\n\
             dna_hash = \"uhC0kr6XKA6Fbz3h7ACj09E6I7QVkXXFXb0j1JQ2Ysak4D6FRsLAZ\"",
        )
        .replace("allow_drafts = true", limits);
    Ctx::new(Profile::parse(&profile).expect("a live profile"))
}

#[tokio::test]
async fn a_live_profile_refuses_drafts_unless_it_allows_them() {
    let registry = registry(vec![
        probe("a.local", Effect::ReadLocal, 0),
        probe("a.network", Effect::ReadNetwork, 0),
        probe("a.draft", Effect::Draft, 0),
    ])
    .for_mcp()
    .expect("no writes");
    let input = || json!({ "n": 1 });

    for limits in ["", "allow_drafts = false"] {
        let error = registry
            .call(&live(limits), "a.draft", input())
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::PolicyDenied);
        assert_eq!(error.context["environment"], "live");
    }
    let allowed = live("allow_drafts = true");
    for (cx, name) in [
        (&allowed, "a.draft"),
        (&live(""), "a.local"),
        (&live(""), "a.network"),
        (&cx(), "a.draft"),
    ] {
        registry.call(cx, name, input()).await.expect(name);
    }
}
