//! An offline documentation index, pinned to exact source versions.
//!
//! `hctk index build` writes the index. Queries read that one file and
//! never use the network. A name that the pinned sources do not have is an error,
//! never a near match.

#[cfg(feature = "build")]
pub mod build;
#[cfg(feature = "build")]
pub mod extract;
mod ops;
mod query;

pub use ops::register;
pub use query::{Hit, HitKind, SearchOutput};

use hctk_ops::{ErrorCode, ToolError};
use hctk_profile::Profile;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Bump when the file layout changes, so that an old index is rebuilt.
pub const FORMAT: u32 = 1;

/// Where the index lives in a checkout, and under `HCTK_HOME`.
pub const DEFAULT_PATH: &str = ".hctk/docs-index.json";
/// Where it lives in any other place.
const FILE: &str = "docs-index.json";

/// Names that existed in an earlier release and are gone from the pinned one.
/// The index build proves both halves of every entry.
pub const REMOVED: &str = include_str!("../removed.toml");

pub const UNYT_APP: &str = "unyt-app";
pub const SMART_AGREEMENTS: &str = "smart_agreement_library";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub format: u32,
    pub sources: Vec<Source>,
    pub symbols: Vec<Symbol>,
    pub guides: Vec<GuideSection>,
    pub removed: Vec<Removed>,
}

/// One pinned input.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub name: String,
    /// Crate version, or full commit hash.
    pub version: String,
    /// SHA-256 of the published crate. Absent for a Git source, whose commit hash
    /// already identifies its content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// True if it is indexed only because a main source re-exports from it.
    pub reexported: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Field,
    Enum,
    Variant,
    Trait,
    TypeAlias,
    Constant,
    Macro,
    ZomeFunction,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Symbol {
    /// Name within its module, such as `Action::author`.
    pub path: String,
    pub kind: SymbolKind,
    pub source: String,
    pub module: String,
    pub file: String,
    pub line: u32,
    pub signature: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub doc: String,
    /// The `cfg` condition on the item, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cfg: Option<String>,
}

/// One section of a Markdown guide.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuideSection {
    /// Headings from the top, joined by ` > `.
    pub heading: String,
    pub source: String,
    pub file: String,
    pub line: u32,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Removed {
    pub path: String,
    /// The crate that had it.
    pub source: String,
    /// The latest release checked that still had it.
    pub last_seen: String,
    /// Absent if nothing replaces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<String>,
    pub note: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemovedFile {
    removed: Vec<Removed>,
}

/// Parses a table of removed names.
pub fn parse_removed(text: &str) -> Result<Vec<Removed>, toml::de::Error> {
    Ok(toml::from_str::<RemovedFile>(text)?.removed)
}

impl Index {
    /// Loads an index and checks that it was built from the profile's pins.
    pub fn load(path: &Path, profile: &Profile) -> Result<Self, ToolError> {
        let rebuild = "Run `hctk index build`.";
        let bytes = std::fs::read(path).map_err(|e| {
            ToolError::invalid_input(format!(
                "cannot read the documentation index at {}: {e}",
                path.display()
            ))
            .with_hint(rebuild)
        })?;
        let index: Self = serde_json::from_slice(&bytes).map_err(|e| {
            ToolError::new(
                ErrorCode::DecodeError,
                format!(
                    "the documentation index at {} is not valid: {e}",
                    path.display()
                ),
            )
            .with_hint(rebuild)
        })?;
        if index.format != FORMAT {
            return Err(ToolError::new(
                ErrorCode::VersionMismatch,
                format!(
                    "the documentation index has format {}, but this build reads format {FORMAT}",
                    index.format
                ),
            )
            .with_hint(rebuild));
        }
        index.check_pins(profile)?;
        Ok(index)
    }

    /// Fails unless every main source has the version that the profile pins.
    pub fn check_pins(&self, profile: &Profile) -> Result<(), ToolError> {
        for (name, expected) in pins(profile) {
            let found = self.source(name).map(|source| source.version.as_str());
            if found != Some(expected) {
                return Err(ToolError::new(
                    ErrorCode::VersionMismatch,
                    format!(
                        "the documentation index has {name} {}, but profile `{}` pins {expected}",
                        found.unwrap_or("(missing)"),
                        profile.name()
                    ),
                )
                .with_hint("Rebuild the index from the profile's pins."));
            }
        }
        Ok(())
    }

    pub fn source(&self, name: &str) -> Option<&Source> {
        self.sources.iter().find(|source| source.name == name)
    }

    /// Problems in the table of removed names: a "removed" name that still exists,
    /// or a replacement that does not.
    pub fn removed_problems(&self) -> Vec<String> {
        let exists = |path: &str| self.symbols.iter().any(|symbol| symbol.path == path);
        let mut problems = Vec::new();
        for entry in &self.removed {
            if exists(&entry.path) {
                problems.push(format!("`{}` still exists", entry.path));
            }
            if let Some(replacement) = &entry.replacement {
                if !exists(replacement) {
                    problems.push(format!(
                        "`{replacement}`, given as the replacement for `{}`, does not exist",
                        entry.path
                    ));
                }
            }
        }
        problems
    }
}

/// Where to look for an index if no path is given. `hctk index build` writes the first.
///
/// An installed copy looks under `HCTK_HOME`, then in the person's own data directory,
/// where they can build one, then in the places that an administrator can write to.
pub fn default_paths() -> Result<Vec<PathBuf>, ToolError> {
    let home = hctk_profile::home().map(|home| home.join(DEFAULT_PATH));
    let places = hctk_profile::places()?;
    if !hctk_profile::installed() {
        return Ok(places
            .iter()
            .map(|place| place.join(DEFAULT_PATH))
            .collect());
    }
    let user = hctk_profile::user_data_dir().map(|data| data.join(FILE));
    let shared = places.iter().map(|place| place.join(FILE));
    Ok(home.into_iter().chain(user).chain(shared).collect())
}

/// An index that loads on first use, so that commands which do not need it work
/// without one.
pub struct IndexHandle {
    path: Option<PathBuf>,
    index: OnceLock<Arc<Index>>,
}

impl IndexHandle {
    /// Uses [`DEFAULT_PATH`] if `path` is `None`.
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            index: OnceLock::new(),
        }
    }

    /// Returns the index, loading it if needed. A server calls this once at launch
    /// so that a bad index stops it from starting.
    pub fn get(&self, profile: &Profile) -> Result<Arc<Index>, ToolError> {
        if let Some(index) = self.index.get() {
            return Ok(index.clone());
        }
        let path = match &self.path {
            Some(path) => path.clone(),
            None => {
                let paths = default_paths()?;
                let there = paths.iter().find(|path| path.is_file());
                // If there is none, the error names the one that would be built.
                let path = there.or(paths.first()).ok_or_else(|| {
                    ToolError::invalid_input("cannot find the documentation index")
                        .with_hint("Set HCTK_HOME to the hctk checkout, or pass `--index`.")
                })?;
                path.clone()
            }
        };
        let index = Arc::new(Index::load(&path, profile)?);
        Ok(self.index.get_or_init(|| index).clone())
    }
}

/// The main sources and the versions that a profile pins them to.
pub fn pins(profile: &Profile) -> [(&'static str, &str); 5] {
    [
        ("hdk", &profile.library.hdk),
        ("hdi", &profile.library.hdi),
        ("holochain_client", &profile.profile.holochain_client),
        (UNYT_APP, &profile.library.unyt_app),
        (SMART_AGREEMENTS, &profile.library.smart_agreement_library),
    ]
}
