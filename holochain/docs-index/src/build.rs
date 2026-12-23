//! Builds the documentation index on the machine that will use it.
//!
//! The index quotes CAL-1.0 crates and Unyt's FSL-1.1 source, so hctk does not ship one.
//! This needs `git`, `tar` and `curl`, and no Rust. It takes each crate and repository
//! from Cargo's cache if it is there, and downloads it if not. A crate must have the
//! SHA-256 in the `Cargo.lock` that this program was built with, and a repository is read
//! at the commit that the profile names.

use crate::extract::{extract_crate, extract_guide, Mode};
use crate::{
    default_paths, parse_removed, Index, Source, Symbol, FORMAT, REMOVED, SMART_AGREEMENTS,
    UNYT_APP,
};
use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use hctk_ops::{Ctx, Effect, OpMeta, Operation, Registry, ToolError};
use hctk_profile::Profile;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const LOCK: &str = include_str!("../../../Cargo.lock");
const CRATES_IO: &str = "https://static.crates.io/crates";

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

/// Adds `index.build`, for the command line. It writes to `out`, or to the first of
/// [`default_paths`].
pub fn register_build(registry: &mut Registry, out: Option<PathBuf>) -> Result<(), ToolError> {
    registry.register(Build(out))
}

struct Build(Option<PathBuf>);

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BuildIn {
    /// Fail if a source is not in Cargo's cache, and never use the network
    #[serde(default)]
    offline: bool,
}

/// What [`build`] wrote.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Built {
    pub index: PathBuf,
    pub symbols: usize,
    pub guide_sections: usize,
    pub removed_names: usize,
    pub sources: usize,
}

/// It has [`Effect::Write`] because it writes a file and runs other programs.
#[async_trait]
impl Operation for Build {
    type In = BuildIn;
    type Out = Built;

    fn meta(&self) -> &OpMeta {
        const META: &OpMeta = &OpMeta::new(
            "index.build",
            "Build the documentation index from the exact sources that the profile pins. \
             Downloads what Cargo's cache does not have. Needs git, tar and curl. --index \
             chooses the file.",
            Effect::Write,
            Duration::from_secs(20 * 60),
        );
        META
    }

    async fn run(&self, cx: &Ctx, input: BuildIn) -> Result<Built, ToolError> {
        let out = match &self.0 {
            Some(path) => path.clone(),
            None => default_paths()?.into_iter().next().ok_or_else(|| {
                ToolError::invalid_input("there is no place for the index")
                    .with_hint("Pass --index.")
            })?,
        };
        build(&cx.profile, &out, input.offline).map_err(|error| {
            error
                .downcast::<ToolError>()
                .unwrap_or_else(|error| ToolError::invalid_input(format!("{error:#}")))
        })
    }
}

/// Builds the index for `profile` and writes it to `out`.
pub fn build(profile: &Profile, out: &Path, offline: bool) -> Result<Built> {
    let work = WorkDir::beside(out)?;
    let mut sources = Vec::new();
    let mut symbols: Vec<Symbol> = Vec::new();
    for (name, reexported) in CRATES {
        let locked = Locked::find(name)?;
        let dir = locked.unpack(work.path(), offline)?;
        let found = extract_crate(name, &dir, &dir, Mode::PublicApi).map_err(anyhow::Error::msg)?;
        symbols.extend(found);
        sources.push(Source {
            name: name.to_owned(),
            version: locked.version,
            sha256: Some(locked.sha256),
            reexported,
        });
    }

    let library = &profile.library;
    let unyt = work.path().join("unyt-app");
    let repository = repository(UNYT_APP, &library.unyt_app, work.path(), offline)?;
    export(&repository, &library.unyt_app, &[ZOME], &unyt)?;
    let zome = extract_crate(UNYT_APP, &unyt.join(ZOME), &unyt, Mode::ZomeFunctions);
    symbols.extend(zome.map_err(anyhow::Error::msg)?);

    let commit = &library.smart_agreement_library;
    // Cargo checks out submodules too, so the library sits inside the app.
    let inside = repository.join(SMART_AGREEMENTS);
    let repository = match inside.is_dir() {
        true => inside,
        false => self::repository(SMART_AGREEMENTS, commit, work.path(), offline)?,
    };
    let rules = work.path().join("library");
    export(&repository, commit, &GUIDES, &rules)?;
    let mut guides = Vec::new();
    for file in GUIDES {
        let text = std::fs::read_to_string(rules.join(file))?;
        guides.extend(extract_guide(SMART_AGREEMENTS, file, &text));
    }
    for (name, commit) in [(UNYT_APP, &library.unyt_app), (SMART_AGREEMENTS, commit)] {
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
    index.check_pins(profile)?;
    let problems = index.removed_problems();
    ensure!(
        problems.is_empty(),
        "removed.toml is wrong:\n  {}",
        problems.join("\n  ")
    );
    // Written beside the target and renamed, so that a reader never sees half a file.
    let partial = work.path().join("index.json");
    std::fs::write(&partial, serde_json::to_vec(&index)?)?;
    std::fs::rename(&partial, out).with_context(|| out.display().to_string())?;
    Ok(Built {
        index: std::path::absolute(out)?,
        symbols: index.symbols.len(),
        guide_sections: index.guides.len(),
        removed_names: index.removed.len(),
        sources: index.sources.len(),
    })
}

/// A private directory beside a file, removed when the work ends.
pub struct WorkDir(PathBuf);

impl WorkDir {
    pub fn beside(file: &Path) -> Result<Self> {
        let parent = match file.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let dir = parent.join(format!(".hctk-index-{}", std::process::id()));
        std::fs::create_dir_all(parent)
            .and_then(|()| std::fs::create_dir(&dir))
            .with_context(|| format!("cannot write in {}", parent.display()))?;
        Ok(Self(std::path::absolute(dir)?))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A published crate, as `Cargo.lock` pins it.
pub struct Locked {
    name: String,
    version: String,
    sha256: String,
}

impl Locked {
    pub fn find(name: &str) -> Result<Self> {
        let lock: toml::Table = LOCK.parse()?;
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
            let value = value.with_context(|| format!("{name}: no {key}"))?;
            Ok(value.to_owned())
        };
        Ok(Self {
            name: name.to_owned(),
            version: text("version")?,
            sha256: text("checksum")?,
        })
    }

    /// Unpacks the published file into `work`, after checking it. The registry's unpacked
    /// `src` copy is not used, because anyone can edit it.
    pub fn unpack(&self, work: &Path, offline: bool) -> Result<PathBuf> {
        let stem = format!("{}-{}", self.name, self.version);
        let file = match self.cached(&stem) {
            Some(file) => file,
            None => {
                ensure!(
                    !offline,
                    "{stem}.crate is not in Cargo's cache, and downloads are off"
                );
                let file = work.join(format!("{stem}.crate"));
                download(&format!("{CRATES_IO}/{}/{stem}.crate", self.name), &file)?;
                file
            }
        };
        let digest = format!("{:x}", Sha256::digest(std::fs::read(&file)?));
        ensure!(
            digest == self.sha256,
            "{} has checksum {digest}, but Cargo.lock has {}",
            file.display(),
            self.sha256
        );
        let mut tar = Command::new("tar");
        run(tar.arg("-xzf").arg(&file).arg("-C").arg(work))?;
        Ok(work.join(stem))
    }

    fn cached(&self, stem: &str) -> Option<PathBuf> {
        let registries = std::fs::read_dir(cargo_home().ok()?.join("registry/cache")).ok()?;
        registries
            .filter_map(|registry| Some(registry.ok()?.path().join(format!("{stem}.crate"))))
            .find(|path| path.is_file())
    }
}

fn download(url: &str, to: &Path) -> Result<()> {
    run(Command::new("curl")
        .args(["--fail", "--location", "--silent", "--show-error"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args(["--retry", "3", "--max-time", "300", "--output"])
        .arg(to)
        .arg(url))
    .with_context(|| format!("cannot download {url}"))
}

/// A copy of one of Unyt's repositories that has `commit`: Cargo's, or else a new one
/// with that commit alone.
fn repository(name: &str, commit: &str, work: &Path, offline: bool) -> Result<PathBuf> {
    if let Ok(checkout) = cargo_home().and_then(|home| git_checkout(&home, name, commit)) {
        return Ok(checkout);
    }
    ensure!(
        !offline,
        "{name} at {commit} is not in Cargo's cache, and downloads are off"
    );
    let to = work.join(format!("{name}.git"));
    run(Command::new("git")
        .args(["init", "--quiet", "--bare"])
        .arg(&to))?;
    let url = format!("https://github.com/unytco/{name}");
    run(git(&to)
        .args(["fetch", "--quiet", "--depth", "1", &url])
        .arg(commit))
    .with_context(|| format!("cannot download {name} at {commit}"))?;
    Ok(to)
}

/// `git` for one repository, whatever a calling hook has in its environment.
fn git(repository: &Path) -> Command {
    let mut git = Command::new("git");
    git.env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-C")
        .arg(repository);
    git
}

pub fn cargo_home() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("CARGO_HOME") {
        return Ok(home.into());
    }
    let home = std::env::var_os("HOME").context("neither CARGO_HOME nor HOME is set")?;
    Ok(Path::new(&home).join(".cargo"))
}

/// Finds Cargo's checkout of a Git dependency at `commit`.
pub fn git_checkout(cargo_home: &Path, repository: &str, commit: &str) -> Result<PathBuf> {
    let checkouts = std::fs::read_dir(cargo_home.join("git/checkouts"));
    for entry in checkouts.into_iter().flatten() {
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
pub fn export(repository: &Path, commit: &str, paths: &[&str], to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    let tar = to.join("export.tar");
    run(git(repository)
        .args(["archive", "--format=tar", "--output"])
        .arg(&tar)
        .arg(commit)
        .arg("--")
        .args(paths))?;
    run(Command::new("tar").arg("-xf").arg(&tar).arg("-C").arg(to))?;
    Ok(std::fs::remove_file(tar)?)
}

/// Runs a program to its end. Its standard output is dropped, because ours may be JSON.
pub fn run(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .with_context(|| format!("cannot run {program}, which must be installed"))?;
    ensure!(status.success(), "{program} failed with {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_crate_is_pinned_once_with_a_checksum() {
        for (name, _) in CRATES {
            let locked = Locked::find(name).unwrap();
            assert_eq!(locked.sha256.len(), 64, "{name}");
        }
        assert!(Locked::find("no-such-crate").is_err());
    }

    #[test]
    fn a_changed_crate_is_refused_before_it_is_unpacked() {
        let work = std::env::temp_dir().join(format!("hctk-build-{}", std::process::id()));
        std::fs::create_dir_all(&work).unwrap();
        let mut locked = Locked::find("hdi").unwrap();
        locked.sha256 = "0".repeat(64);
        // From the cache, because the tests may not use the network.
        let error = locked.unpack(&work, true).unwrap_err().to_string();
        assert!(error.contains("checksum"), "{error}");
        locked.version = "99.0.0".into();
        let error = locked.unpack(&work, true).unwrap_err().to_string();
        assert!(error.contains("downloads are off"), "{error}");
        assert_eq!(std::fs::read_dir(&work).unwrap().count(), 0);
        std::fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn a_server_cannot_have_it() {
        let mut registry = Registry::new();
        register_build(&mut registry, None).unwrap();
        assert!(registry.for_mcp().is_err());
    }
}
