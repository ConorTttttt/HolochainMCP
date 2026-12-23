use super::*;

const NET: &str = "uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw";
const AGENT: &str = "uhCAktHkOcfbVNJAPGlL5ATeoyYIUsfoGt9B4z9jN6Z2pYvesBxlC";

/// Every example in `docs/app-links.md` of the pinned unyt-app commit (5df508c).
const PUBLISHED: [&str; 7] = [
    "https://link.unyt.co/uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw/pay?to=uhCAktHkOcfbVNJAPGlL5ATeoyYIUsfoGt9B4z9jN6Z2pYvesBxlC&amount=25%20HF&memo=Order%201042",
    "unyt://uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw/request?amount=12.50%20HF&memo=Table%204",
    "https://link.unyt.co/uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw/trade?to=uhCAktHkOcfbVNJAPGlL5ATeoyYIUsfoGt9B4z9jN6Z2pYvesBxlC&give=30625%20HF&get=100%20HOT",
    "https://link.unyt.dev/uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw/view?transaction=uhCkkp2noIic3fywIvGEEe9u5a1jT0l4MYZKckIlkwhySDsfXSpaY",
    "https://link.unyt.dev/uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw/agreement-pay?agreement=uhCkkRiIkoTiKc0Kg-trjRBeW0X7Kl3CgW-J2QzCmWbtcUeIYzJUq&role=spender&amount=100%20HF&inputs=%7B%22receiver%22%3A%22uhCAktHkOcfbVNJAPGlL5ATeoyYIUsfoGt9B4z9jN6Z2pYvesBxlC%22%7D",
    "https://link.unyt.dev/uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw/agreement-request?agreement=uhCkk_2grdkNtdWcuaSZIBDBmThXJOM7ve3-vMOP5xo5HgohHrOIq&role=requestor&amount=25%20HF&inputs=%7B%22receiver%22%3A%22uhCAktHkOcfbVNJAPGlL5ATeoyYIUsfoGt9B4z9jN6Z2pYvesBxlC%22%7D",
    "https://link.unyt.co/uhC0kA2HVDi-ANZP1D1H6cNSZTmdKwVEXba0Aa6DtW2f0NtknqBNw/pay?to=uhCAktHkOcfbVNJAPGlL5ATeoyYIUsfoGt9B4z9jN6Z2pYvesBxlC&price=49%20USD&unit=HF&memo=Membership%20order%201042",
];

fn pay(extra: &str) -> String {
    format!("https://link.unyt.dev/{NET}/pay?to={AGENT}&amount=1%20HF{extra}")
}

#[test]
fn every_published_example_parses_and_round_trips() {
    for text in PUBLISHED {
        let link = parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
        // Written back, it reads as the same link. The text may differ in how it
        // escapes a character that never needs it.
        assert_eq!(parse(&link.to_text()).unwrap(), link, "{text}");
    }
    let simple = parse(PUBLISHED[0]).unwrap();
    assert_eq!(simple.to_text(), PUBLISHED[0]);
    assert_eq!(simple.param("memo"), Some("Order 1042"));
}

#[test]
fn a_plus_reads_as_a_space_and_an_unknown_name_is_ignored() {
    let link = parse(&pay("&memo=a+b&colour=red")).unwrap();
    assert_eq!(link.param("memo"), Some("a b"));
    assert_eq!(link.param("colour"), None);
}

#[test]
fn the_scheme_and_domain_are_matched_in_any_case() {
    let text = format!("UNYT-APP-DEV://{NET}/pay?amount=1%20HF");
    assert_eq!(parse(&text).unwrap().base, "unyt-app-dev://");
    let text = format!("https://LINK.UNYT.DEV/{NET}/pay?amount=1%20HF");
    assert_eq!(parse(&text).unwrap().base, "https://link.unyt.dev");
}

#[test]
fn a_link_over_two_thousand_characters_is_refused() {
    let at_limit = format!(
        "{}{}",
        pay("&memo="),
        "a".repeat(MAX_LENGTH - pay("&memo=").len())
    );
    assert_eq!(at_limit.len(), MAX_LENGTH);
    parse(&at_limit).unwrap();
    let error = parse(&format!("{at_limit}a")).unwrap_err();
    assert!(error.0.contains("2000"), "{error}");
}

#[test]
fn each_rule_of_the_form_is_enforced() {
    let cases = [
        // Form.
        (pay("#top"), "`#`"),
        (
            pay("").replace("link.unyt.dev", "user@link.unyt.dev"),
            "no user",
        ),
        (
            pay("").replace("link.unyt.dev", "link.unyt.dev:443"),
            "no user",
        ),
        (
            pay("").replace("link.unyt.dev", "link.unyt.dev.example"),
            "not a Unyt link domain",
        ),
        (pay("").replace("https", "http"), "not a Unyt link scheme"),
        (pay("").replace("pay?", "send?"), "not an action"),
        (pay("&memo=a%zz"), "percent-encoded"),
        (pay("&memo=%FF"), "percent-encoded"),
        (pay("").replace("uhC0k", "uhC0K"), "network"),
        (pay("").replace(AGENT, "uhCAkshort"), "`to`"),
        // Repeats.
        (pay("&memo=a&memo=b"), "twice"),
        (pay("&amount=2%20HF"), "unit `HF` twice"),
        // Values.
        (pay("&memo=a%E2%80%AEb"), "direction"),
        (pay("&memo=a%00b"), "control"),
        (pay("").replace("1%20HF", "0%20HF"), "above zero"),
        (pay("").replace("1%20HF", "1e3%20HF"), "above zero"),
        (pay("").replace("1%20HF", "1HF"), "a number, a space"),
        (pay("&price=5%20USD&unit=HF"), "takes the place"),
        (
            pay("").replace("amount=1%20HF", "price=5%20USD"),
            "go together",
        ),
        // Agreements.
        (PUBLISHED[4].replace("spender", "executor"), "executor"),
        (
            PUBLISHED[4].replace("&role=spender", ""),
            "`role` is required",
        ),
        (
            PUBLISHED[4].replace(
                "%7B%22receiver",
                "%7B%22return_address%22%3A%221%22%2C%22receiver",
            ),
            "return_address",
        ),
        (
            PUBLISHED[4]
                .replace("%7B%22receiver%22%3A", "%5B")
                .replace("%7D", "%5D"),
            "JSON object",
        ),
        (
            PUBLISHED[3].replace("?transaction", "?x"),
            "`transaction` is required",
        ),
    ];
    for (text, expected) in cases {
        let error = parse(&text).expect_err(&text);
        assert!(
            error.0.contains(expected),
            "{text}: {error} (wanted {expected})"
        );
    }
}

fn agreement(inputs: &str) -> String {
    let mut encoded = String::new();
    encode(inputs, &mut encoded);
    let start = PUBLISHED[4].split_once("&inputs=").unwrap().0;
    format!("{start}&inputs={encoded}")
}

/// The app reads the text of `inputs` for what `JSON.parse` hides.
#[test]
fn inputs_hold_only_what_the_form_would_show() {
    for good in [
        "{}",
        r#"{"a":1,"b":{"a":1},"c":[{"a":1},{"a":2}]}"#,
        r#"{"n":120.50,"m":-0.0,"k":1e3,"big":9007199254740992,"s":"a \\ \" {,}:"}"#,
        r#"{"n":1e21,"m":0.000001,"k":1.5e-7}"#,
    ] {
        parse(&agreement(good)).unwrap_or_else(|e| panic!("{good}: {e}"));
    }
    for (bad, expected) in [
        (r#"{"a":1,"a":2}"#, "twice"),
        (r#"{"a":1,"\u0061":2}"#, "twice"),
        (r#"{"x":[{"b":1,"b":1}]}"#, "twice"),
        (r#"{"n":9007199254740993}"#, "9007199254740993"),
        (r#"{"n":1e999}"#, "out of range"),
        (r#"{"n":0.10000000000000000001}"#, "0.10000000000000000001"),
        (r#"{"s":"a\u202eb"}"#, "direction"),
        (r#"{"a\u0000b":1}"#, "control"),
        (r#"{"receiver":7}"#, "inputs.receiver"),
        (r#"{"a":}"#, "not valid JSON"),
    ] {
        let error = parse(&agreement(bad)).expect_err(bad);
        assert!(error.0.contains(expected), "{bad}: {error}");
    }
}

#[test]
fn a_name_may_be_encoded_and_a_value_left_out() {
    let link = parse(&pay("&m%65mo=hello")).unwrap();
    assert_eq!(link.param("memo"), Some("hello"));
    assert_eq!(parse(&pay("&memo")).unwrap().param("memo"), Some(""));
    assert!(parse(&pay("&m%65mo=a&memo=b")).is_err());
}

#[test]
fn a_trade_cannot_name_one_unit_on_both_sides() {
    let trade = |query: &str| parse(&format!("https://link.unyt.dev/{NET}/trade?{query}"));
    trade("give=1%20HF&get=2%20HOT").unwrap();
    trade("give_price=5%20USD&give_unit=HF&get=2%20HOT").unwrap();
    for query in [
        "give=1%20HF&get=2%20HF",
        "give=1%20HF&get_price=5%20USD&get_unit=HF",
        "give_price=5%20USD&give_unit=HF&get=2%20HF",
    ] {
        let error = trade(query).unwrap_err();
        assert!(error.0.contains("both"), "{query}: {error}");
    }
}

#[test]
fn build_checks_what_it_writes() {
    let params = vec![
        ("to".to_owned(), AGENT.to_owned()),
        ("amount".to_owned(), "25 HF".to_owned()),
        ("memo".to_owned(), "50% & more\nnext".to_owned()),
    ];
    let link = Link::build("unyt-app-dev://", NET, Action::Pay, params.clone()).unwrap();
    assert_eq!(parse(&link.to_text()).unwrap(), link);
    assert_eq!(link.param("memo"), Some("50% & more\nnext"));
    assert!(link
        .to_text()
        .starts_with(&format!("unyt-app-dev://{NET}/pay?to=")));

    let mut bad = params;
    bad.push(("colour".to_owned(), "red".to_owned()));
    assert!(Link::build("unyt-app-dev://", NET, Action::Pay, bad).is_err());
}
