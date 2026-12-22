//! Builds the documentation index from sources that match `Cargo.lock` and the
//! profile byte for byte.

use anyhow::{bail, ensure, Context, Result};
use hctk_docs_index::extract::{extract_crate, extract_guide, Mode};
use hctk_docs_index::{
    parse_removed, Index, Source, Symbol, DEFAULT_PATH, FORMAT, REMOVED, SMART_AGREEMENTS, UNYT_APP,
};
use hctk_profile::Profile;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Crates to index, and whether each is here only because HDK, HDI or the client
/// re-exports from it. `Action`, for example, lives in `holochain_integrity_types`.
const CRATES: [(&str, bool); 14] = [
    ("hdk", false),
    ("hdi", false),
    ("holochain_client", false),
    ("hdk_derive", true),
    ("holo_hash", true),
    ("holochain_integrity_types", true),
    ("holochain_zome_types", true),
    ("holochain_timestamp", true),
    ("holochain_serialized_bytes", true),
    ("holochain_wasmer_common", true),
    ("holochain_wasmer_guest", true),
    ("holochain_conductor_api", true),
    ("holochain_types", true),
    ("holochain_websocket", true),
];

const ZOME: &str = "dnas/alliance/zomes/coordinator/transactor";
const GUIDES: [&str; 2] = ["docs/smart_agreement_rules.md", "CONTRIBUTING.md"];

pub fn build(root: &Path, profile: &str, out: Option<PathBuf>, offline: bool) -> Result<()> {
    let path = root.join("profiles").join(format!("{profile}.toml"));
    let profile = Profile::load(&path)?;
    let work = WorkDir::new(root)?;
    let cargo_home = cargo_home()?;

    if !offline {
        // Downloads whatever Cargo.lock names, and changes nothing if it is all here.
        run(Command::new(env!("CARGO"))
            .args(["fetch", "--locked"])
            .current_dir(root))?;
    }

    let mut sources = Vec::new();
    let mut symbols: Vec<Symbol> = Vec::new();
    for (name, reexported) in CRATES {
        let locked = locked_crate(root, name)?;
        let dir = unpack_crate(&cargo_home, &work.0, name, &locked)?;
        symbols
            .extend(extract_crate(name, &dir, &dir, Mode::PublicApi).map_err(anyhow::Error::msg)?);
        sources.push(Source {
            name: name.to_owned(),
            version: locked.version,
            sha256: Some(locked.sha256),
            reexported,
        });
    }

    let unyt_commit = &profile.library.unyt_app;
    let checkout = git_checkout(&cargo_home, "unyt-app", unyt_commit)?;
    let unyt = work.0.join("unyt-app");
    export(&checkout, unyt_commit, &[ZOME], &unyt)?;
    symbols.extend(
        extract_crate(UNYT_APP, &unyt.join(ZOME), &unyt, Mode::ZomeFunctions)
            .map_err(anyhow::Error::msg)?,
    );

    // Cargo checks out submodules too, so the library sits inside the app.
    let library_commit = &profile.library.smart_agreement_library;
    let library = work.0.join("library");
    export(
        &checkout.join("smart_agreement_library"),
        library_commit,
        &GUIDES,
        &library,
    )?;
    let mut guides = Vec::new();
    for file in GUIDES {
        let text = std::fs::read_to_string(library.join(file))?;
        guides.extend(extract_guide(SMART_AGREEMENTS, file, &text));
    }
    for (name, commit) in [(UNYT_APP, unyt_commit), (SMART_AGREEMENTS, library_commit)] {
        sources.push(Source {
            name: name.to_owned(),
            version: commit.clone(),
            sha256: None,
            reexported: false,
        });
    }

    let index = Index {
        format: FORMAT,
        sources,
        symbols,
        guides,
        removed: parse_removed(REMOVED).context("removed.toml")?,
    };
    index.check_pins(&profile)?;
    let problems = index.removed_problems();
    ensure!(
        problems.is_empty(),
        "removed.toml is wrong:\n  {}",
        problems.join("\n  ")
    );

    let out = out.unwrap_or_else(|| root.join(DEFAULT_PATH));
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Written beside the target and renamed, so that a reader never sees half a file.
    let partial = out.with_extension("json.partial");
    std::fs::write(&partial, serde_json::to_vec(&index)?)?;
    std::fs::rename(&partial, &out)?;
    println!(
        "{}: {} symbols, {} guide sections, {} removed names, {} sources",
        out.display(),
        index.symbols.len(),
        index.guides.len(),
        index.removed.len(),
        index.sources.len()
    );
    Ok(())
}

/// Prints names that `old` has and the pinned crate lacks, as candidates for
/// `removed.toml`.
pub fn diff(root: &Path, source: &str, old: &Path) -> Result<()> {
    let work = WorkDir::new(root)?;
    let locked = locked_crate(root, source)?;
    let dir = unpack_crate(&cargo_home()?, &work.0, source, &locked)?;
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

/// A private directory under `.hctk`, removed when the build ends.
struct WorkDir(PathBuf);

impl WorkDir {
    fn new(root: &Path) -> Result<Self> {
        let dir = root.join(format!(".hctk/work-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Locked {
    version: String,
    sha256: String,
}

fn locked_crate(root: &Path, name: &str) -> Result<Locked> {
    let lock: toml::Table = std::fs::read_to_string(root.join("Cargo.lock"))?.parse()?;
    let packages = lock["package"].as_array().context("Cargo.lock: package")?;
    let found: Vec<_> = packages
        .iter()
        .filter(|package| package["name"].as_str() == Some(name))
        .collect();
    let [package] = found[..] else {
        bail!("Cargo.lock has {} versions of {name}, not one", found.len());
    };
    let text = |key: &str| -> Result<String> {
        let value = package.get(key).and_then(toml::Value::as_str);
        Ok(value
            .with_context(|| format!("{name}: no {key}"))?
            .to_owned())
    };
    Ok(Locked {
        version: text("version")?,
        sha256: text("checksum")?,
    })
}

pub(crate) fn cargo_home() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("CARGO_HOME") {
        return Ok(home.into());
    }
    let home = std::env::var_os("HOME").context("neither CARGO_HOME nor HOME is set")?;
    Ok(Path::new(&home).join(".cargo"))
}

/// Unpacks the published `.crate` file after checking it against `Cargo.lock`.
/// The registry's unpacked `src` copy is not used, because anyone can edit it.
fn unpack_crate(cargo_home: &Path, work: &Path, name: &str, locked: &Locked) -> Result<PathBuf> {
    let stem = format!("{name}-{}", locked.version);
    let file = std::fs::read_dir(cargo_home.join("registry/cache"))?
        .filter_map(|registry| Some(registry.ok()?.path().join(format!("{stem}.crate"))))
        .find(|path| path.is_file())
        .with_context(|| format!("{stem}.crate is not in the Cargo cache; run `cargo fetch`"))?;
    let digest = format!("{:x}", Sha256::digest(std::fs::read(&file)?));
    ensure!(
        digest == locked.sha256,
        "{} has checksum {digest}, but Cargo.lock has {}",
        file.display(),
        locked.sha256
    );
    run(Command::new("tar")
        .arg("-xzf")
        .arg(&file)
        .arg("-C")
        .arg(work))?;
    Ok(work.join(stem))
}

/// Finds Cargo's checkout of a Git dependency at `commit`.
pub(crate) fn git_checkout(cargo_home: &Path, repository: &str, commit: &str) -> Result<PathBuf> {
    for entry in std::fs::read_dir(cargo_home.join("git/checkouts"))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.rsplit_once('-').map(|(stem, _)| stem) != Some(repository) {
            continue;
        }
        let checkout = entry.path().join(&commit[..7]);
        if checkout.is_dir() {
            return Ok(checkout);
        }
    }
    bail!("{repository} at {commit} is not in the Cargo cache; run `cargo fetch`")
}

/// Copies `paths` out of `commit` itself, so local edits to the checkout and the
/// checkout's current branch have no effect.
pub(crate) fn export(repository: &Path, commit: &str, paths: &[&str], to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    let tar = to.join("export.tar");
    run(Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["archive", "--format=tar", "--output"])
        .arg(&tar)
        .arg(commit)
        .arg("--")
        .args(paths))?;
    run(Command::new("tar").arg("-xf").arg(&tar).arg("-C").arg(to))?;
    Ok(std::fs::remove_file(tar)?)
}

pub(crate) fn run(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("cannot run {:?}", command.get_program()))?;
    ensure!(status.success(), "{command:?} failed with {status}");
    Ok(())
}
