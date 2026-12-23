//! Definition of done for the lab. Each network test starts its own conductors. Run them
//! inside `nix develop`, after `cargo xtask unyt fetch`.

use hctk_lab::{run, Report, Side, Verdict};
use std::process::Command;

fn verdicts(report: &Report) -> Vec<Verdict> {
    report.rounds.iter().map(|round| round.verdict).collect()
}

fn output(side: &Side) -> &serde_json::Value {
    match side {
        Side::Ran { output, .. } => output,
        Side::Refused(error) => panic!("{error}"),
    }
}

#[tokio::test]
async fn aggregate_payment_is_the_same_natively_and_on_the_network() {
    let report = run("aggregate_payment").await.unwrap();
    assert!(report.identical(), "{report}");
    let paid = output(&report.rounds[0].network)["unyt_allocation"].clone();
    assert_eq!(paid[0]["amounts"]["0"], "20.5", "{report}");
    assert_eq!(paid[1]["amounts"]["0"], "0.000001", "{report}");
}

#[tokio::test]
async fn lockbox_carries_its_lock_from_one_run_to_the_next() {
    let report = run("lockbox").await.unwrap();
    assert!(report.identical(), "{report}");
    let locked = |round: usize| output(&report.rounds[round].network)["locked"].clone();
    assert_eq!(locked(0)["0"], "900", "{report}");
    // Nothing was paid in before the second run, so this came from the first.
    assert_eq!(locked(1)["0"], "599.5", "{report}");
    assert!(locked(2).is_null(), "{report}");
}

#[tokio::test]
async fn what_only_the_network_refuses_is_reported_as_that() {
    let report = run("pays_twice").await.unwrap();
    assert!(!report.identical());
    assert_eq!(report.native_problems, Vec::<String>::new());
    assert_eq!(report.publishing_refused, None);
    assert_eq!(
        verdicts(&report),
        [Verdict::RefusedByNetworkOnly],
        "{report}"
    );
    let Side::Refused(error) = &report.rounds[0].network else {
        panic!("{report}")
    };
    let text = report.to_string();
    assert!(text.contains("but the network refuses it"), "{text}");
    assert!(text.contains(error.as_str()), "{text}");
    eprintln!("{text}");
}

#[test]
fn the_program_takes_nothing_that_could_point_it_somewhere() {
    for flags in [
        &["lockbox", "--port", "1234"][..],
        &["lockbox", "--admin-port=1234"],
        &["lockbox", "--url", "ws://localhost:1234"],
        &["lockbox", "--profile", "unyt-1.0"],
        &["lockbox", "localhost:1234"],
        &["--credentials", "x"],
        &[],
    ] {
        let program = env!("CARGO_BIN_EXE_hctk-lab");
        let output = Command::new(program).args(flags).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{flags:?}");
        assert!(output.stdout.is_empty(), "{flags:?}");
    }
    let unknown = Command::new(env!("CARGO_BIN_EXE_hctk-lab"))
        .arg("../lockbox")
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(2));
    let text = String::from_utf8(unknown.stderr).unwrap();
    assert!(text.contains("no scenario"), "{text}");
}
