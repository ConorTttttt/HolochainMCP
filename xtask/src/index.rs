//! The documentation index, for developers. `hctk index build` does the same for users.

use anyhow::Result;
use hctk_docs_index::build::{build as build_index, Locked, WorkDir};
use hctk_docs_index::extract::{extract_crate, Mode};
use hctk_docs_index::DEFAULT_PATH;
use hctk_profile::Profile;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub fn build(root: &Path, profile: &str, out: Option<PathBuf>, offline: bool) -> Result<()> {
    let path = root.join("profiles").join(format!("{profile}.toml"));
    let out = out.unwrap_or_else(|| root.join(DEFAULT_PATH));
    let built = build_index(&Profile::load(&path)?, &out, offline)?;
    println!(
        "{}: {} symbols, {} guide sections, {} removed names, {} sources",
        built.index.display(),
        built.symbols,
        built.guide_sections,
        built.removed_names,
        built.sources
    );
    Ok(())
}

/// Prints names that `old` has and the pinned crate lacks, as candidates for
/// `removed.toml`.
pub fn diff(root: &Path, source: &str, old: &Path) -> Result<()> {
    let work = WorkDir::beside(&root.join(DEFAULT_PATH))?;
    let dir = Locked::find(source)?.unpack(work.path(), false)?;
    let paths = |dir: &Path| -> Result<BTreeSet<String>> {
        let symbols =
            extract_crate(source, dir, dir, Mode::PublicApi).map_err(anyhow::Error::msg)?;
        Ok(symbols.into_iter().map(|symbol| symbol.path).collect())
    };
    let new = paths(&dir)?;
    for path in paths(old)?.difference(&new) {
        println!("{path}");
    }
    Ok(())
}
