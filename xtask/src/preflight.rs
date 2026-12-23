//! Checks the machine before a long test run. It starts no conductor.
//!
//! A conductor that runs out of disk or memory fails in ways that look like a bug in the
//! test, so it is worth a second to find out first.

use crate::unyt;
use anyhow::{ensure, Context, Result};
use std::path::Path;
use std::process::Command;

const MIB: u64 = 1024 * 1024;
/// For the databases of three conductors, with room to spare.
const TEMPORARY: u64 = 2048 * MIB;
/// For an incremental build of the workspace and its tests.
const WORKSPACE: u64 = 3072 * MIB;
/// For three conductors that run Unyt, the most that one test starts. They and the test
/// were measured at 3.4 GiB together.
const MEMORY: u64 = 4096 * MIB;

pub fn check(root: &Path) -> Result<()> {
    let temporary = std::env::temp_dir();
    let reports = [
        report("TMPDIR", temporary_directory(&temporary)),
        report("disk", room(root, WORKSPACE)),
        report("memory", memory()),
        report("Unyt files", unyt::verify(root)),
    ];
    let failed = reports.iter().filter(|passed| !**passed).count();
    ensure!(failed == 0, "{failed} of {} checks failed", reports.len());
    println!("ready for the conductor tests");
    Ok(())
}

fn report(name: &str, result: Result<String>) -> bool {
    match &result {
        Ok(found) => println!("ok    {name}: {found}"),
        Err(error) => println!("FAIL  {name}: {error:#}"),
    }
    result.is_ok()
}

/// It must exist, take a new file and have room.
fn temporary_directory(path: &Path) -> Result<String> {
    let shown = path.display();
    ensure!(
        path.is_dir(),
        "{shown} is not a directory. Set TMPDIR to one on a disk with room"
    );
    let found = room(path, TEMPORARY)?;
    let probe = path.join(format!("hctk-preflight-{}", std::process::id()));
    let written = std::fs::write(&probe, [0; 4096]);
    let _ = std::fs::remove_file(&probe);
    written.with_context(|| format!("cannot write in {shown}"))?;
    Ok(found)
}

fn room(path: &Path, needed: u64) -> Result<String> {
    let output = Command::new("df")
        .args(["--output=avail", "--block-size=1"])
        .arg(path)
        .output()
        .context("cannot run df")?;
    ensure!(
        output.status.success(),
        "df: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let text = String::from_utf8(output.stdout)?;
    let free = text.lines().last().unwrap_or_default().trim();
    let free = free.parse().context("cannot read what df printed")?;
    enough(&format!("{} has", path.display()), free, needed)
}

fn memory() -> Result<String> {
    let text = std::fs::read_to_string("/proc/meminfo").context("cannot read /proc/meminfo")?;
    enough("the machine has", available(&text)?, MEMORY)
}

/// What programs could still use, which is more than what is unused.
fn available(meminfo: &str) -> Result<u64> {
    let line = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .context("no MemAvailable in /proc/meminfo")?;
    let kib: u64 = line.trim().trim_end_matches(" kB").parse()?;
    Ok(kib * 1024)
}

fn enough(what: &str, free: u64, needed: u64) -> Result<String> {
    let (free_mib, needed_mib) = (free / MIB, needed / MIB);
    ensure!(
        free >= needed,
        "{what} {free_mib} MiB free, and the tests need {needed_mib} MiB"
    );
    Ok(format!("{what} {free_mib} MiB free"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_full_temporary_directory_is_refused() {
        let missing = Path::new("/nonexistent/hctk");
        let error = temporary_directory(missing).unwrap_err().to_string();
        assert!(
            error.contains("/nonexistent/hctk is not a directory"),
            "{error}"
        );
        // A file is no better than nothing.
        assert!(temporary_directory(Path::new("/proc/meminfo")).is_err());
        // `/proc` has no space at all, like a full disk.
        let error = temporary_directory(Path::new("/proc"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("/proc has 0 MiB free"), "{error}");
    }

    #[test]
    fn free_space_and_memory_are_compared_with_the_need() {
        assert!(enough("x has", 10 * MIB, 10 * MIB).is_ok());
        let error = enough("x has", 10 * MIB - 1, 10 * MIB)
            .unwrap_err()
            .to_string();
        assert_eq!(error, "x has 9 MiB free, and the tests need 10 MiB");
        let meminfo = "MemTotal:       32000000 kB\nMemAvailable:    2048000 kB\n";
        assert_eq!(available(meminfo).unwrap(), 2_048_000 * 1024);
        assert!(available("MemTotal: 1 kB").is_err());
    }
}
