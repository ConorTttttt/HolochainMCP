//! Fetches the Unyt files that the tests run. None of them is committed: the hApp and
//! `unyt_cli` are under FSL-1.1, and the tests only run them.

use anyhow::{ensure, Context, Result};
use hctk_docs_index::build::{cargo_home, export, git_checkout, run};
use hctk_profile::{Profile, DEFAULT_PROFILE};
use sha2::{Digest, Sha256};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const RELEASES: &str = "https://github.com/unytco/unyt-sandbox/releases/download";

/// Release, file and SHA-256 digest. The hApp is the one that Unyt 1.0.3 ships, and
/// the command line is the version that section 5 of the Phase 1 plan pins.
const FILES: [(&str, &str, &str); 2] = [
    (
        "v1.0.3",
        "unyt.happ",
        "e8a283195718bbad94d746ab31cf9a67d452f593ebb67bd8697c36d9aaf72dcd",
    ),
    (
        "cli-v1.0.0.0",
        "unyt_cli",
        "9f2a3932676d1447930d5ed2ed58a47b19ac443ab8626768f1adc1084655b9a9",
    ),
];

/// What a network needs before it can have a global definition.
const TEMPLATES: [&str; 2] = [
    "library/__system_credit_limit_computation",
    "library/__system_transaction_fee_collection",
];

pub fn fetch(root: &Path) -> Result<()> {
    let to = root.join(".hctk/unyt");
    std::fs::create_dir_all(&to)?;
    for (release, name, expected) in FILES {
        let path = to.join(name);
        if digest(&path).is_ok_and(|found| found == expected) {
            continue;
        }
        let partial = to.join(format!("{name}.partial"));
        run(Command::new("curl")
            .args(["--fail", "--location", "--silent", "--show-error"])
            .args(["--retry", "3", "--output"])
            .arg(&partial)
            .arg(format!("{RELEASES}/{release}/{name}")))?;
        let found = digest(&partial)?;
        if found != expected {
            std::fs::remove_file(&partial)?;
        }
        ensure!(
            found == expected,
            "{name} from {release} has SHA-256 {found}, not {expected}"
        );
        // Renamed only now, so that a file of this name has always been checked.
        std::fs::rename(&partial, &path)?;
    }
    let cli = to.join("unyt_cli");
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755))?;

    let profile = Profile::load(&root.join(format!("profiles/{DEFAULT_PROFILE}.toml")))?;
    let checkout = git_checkout(&cargo_home()?, "unyt-app", &profile.library.unyt_app)?;
    export(
        &checkout.join("smart_agreement_library"),
        &profile.library.smart_agreement_library,
        &TEMPLATES,
        &to,
    )?;
    println!("{}: hApp, unyt_cli and templates", to.display());
    Ok(())
}

/// Checks what [`fetch`] left, without the network. Someone can have edited a file since.
pub fn verify(root: &Path) -> Result<String> {
    let from = root.join(".hctk/unyt");
    let again = "run `cargo xtask unyt fetch`";
    for (_, name, expected) in FILES {
        let path = from.join(name);
        let found = digest(&path).with_context(|| format!("{name} is missing: {again}"))?;
        ensure!(
            found == expected,
            "{} has SHA-256 {found}, not {expected}: {again}",
            path.display()
        );
    }
    for template in TEMPLATES {
        let code = from.join(template).join("execution_code.rhai");
        ensure!(code.is_file(), "{} is missing: {again}", code.display());
    }
    Ok(format!("{} are the pinned ones", from.display()))
}

fn digest(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| path.display().to_string())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
