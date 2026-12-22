//! Builds and packs the fixture hApp.

use anyhow::{ensure, Context, Result};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

/// `fixtures/spike-happ`.
pub fn fixture_dir() -> PathBuf {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = here.ancestors().nth(2).expect("workspace root");
    root.join("fixtures/spike-happ")
}

/// The packed hApp, built first if a source is newer.
pub fn fixture_happ() -> Result<PathBuf> {
    let dir = fixture_dir();
    let happ = dir.join("workdir/fixture.happ");
    let target = dir.join("target");
    std::fs::create_dir_all(&target)?;
    // Each test is its own process, so take turns. Closing the file unlocks it.
    let lock = File::create(target.join(".hctk-fixture-lock"))?;
    lock.lock()?;
    if is_fresh(&dir, &happ)? {
        return Ok(happ);
    }
    run(Command::new("cargo")
        .args(["build", "--locked", "--release"])
        .args(["--target", "wasm32-unknown-unknown"])
        // `dna.yaml` looks for the WASM here, whatever the caller's settings.
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(&dir))?;
    // Packed under another name first, so that a failure cannot look fresh.
    let partial = dir.join("workdir/fixture.partial.happ");
    run(Command::new("hc")
        .args(["app", "pack", "--recursive", "--output"])
        .arg(&partial)
        .arg("workdir")
        .current_dir(&dir))?;
    std::fs::rename(&partial, &happ)?;
    Ok(happ)
}

fn run(command: &mut Command) -> Result<()> {
    let output = command
        .output()
        .with_context(|| format!("cannot run {command:?}; use `nix develop`"))?;
    ensure!(
        output.status.success(),
        "{command:?} failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn is_fresh(dir: &Path, happ: &Path) -> Result<bool> {
    let Ok(built) = happ.metadata().and_then(|m| m.modified()) else {
        return Ok(false);
    };
    let mut newest = SystemTime::UNIX_EPOCH;
    for source in [
        "Cargo.toml",
        "Cargo.lock",
        "workdir/dna.yaml",
        "workdir/happ.yaml",
        "zomes",
    ] {
        newest = newest.max(modified(&dir.join(source))?);
    }
    Ok(newest <= built)
}

/// The latest change to a file, or to anything in a directory.
fn modified(path: &Path) -> Result<SystemTime> {
    let metadata = path
        .metadata()
        .with_context(|| path.display().to_string())?;
    let mut newest = metadata.modified()?;
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)? {
            newest = newest.max(modified(&entry?.path())?);
        }
    }
    Ok(newest)
}
