//! `hctk-lab <template>`.

use std::process::ExitCode;

const USAGE: &str = "\
Runs a Smart Agreement template on a network that exists only for this run, and compares
the result with the native run in `unyt/agreement-kit`.

Usage: hctk-lab <template> [--json]

It takes no address, port or profile, so it cannot reach a conductor that is already
running. Run it inside `nix develop`, after `cargo xtask unyt fetch`. It exits with 0 only
if every round gave the same result on both.";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let mut json = false;
    let mut template = None;
    for argument in std::env::args().skip(1) {
        match argument.as_str() {
            "--json" => json = true,
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            name if !name.starts_with('-') && template.is_none() => template = Some(argument),
            _ => {
                eprintln!("`{argument}` is not something that the lab takes\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let Some(template) = template else {
        eprintln!("{USAGE}\n\nTemplates: {}", hctk_lab::templates().join(", "));
        return ExitCode::from(2);
    };
    match hctk_lab::run(&template).await {
        Ok(report) => {
            if json {
                let text = serde_json::to_string_pretty(&report);
                println!("{}", text.expect("a report is JSON"));
            } else {
                println!("{report}");
            }
            ExitCode::from(u8::from(!report.identical()))
        }
        Err(error) => {
            eprintln!("the lab could not finish: {error:#}");
            ExitCode::from(2)
        }
    }
}
