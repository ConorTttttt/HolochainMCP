//! A manifest that passed every check, locked with a digest.

use crate::manifest::{parse, validate, Manifest, Tool};
use crate::wire::json_digest;
use hctk_conductor_client::Credentials;
use hctk_ops::{Ctx, ErrorCode, ToolError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const BUNDLE: &str = "bundle.json";
const CLIENT: &str = "mcp.json";
const FORMAT: u32 = 1;
const MAX_FILE: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    hctk_bundle: u32,
    sha256: String,
    /// As written, so that loading it runs every check again.
    manifest: Value,
}

/// The tools of one hApp, ready to serve.
#[derive(Clone, Debug)]
pub struct Bundle {
    directory: PathBuf,
    sha256: String,
    manifest: Manifest,
    tools: Vec<Tool>,
}

impl Bundle {
    /// Reads and checks a YAML manifest.
    pub fn from_manifest(path: &Path) -> Result<Self, ToolError> {
        let manifest = parse(&read(path)?)?;
        Self::new(manifest, PathBuf::new())
    }

    /// Reads a bundle that [`Bundle::save`] wrote.
    pub fn load(directory: &Path) -> Result<Self, ToolError> {
        let path = directory.join(BUNDLE);
        let shown = path.display();
        let text = read(&path).map_err(|e| e.with_hint("Run `hctk happ build` first."))?;
        let damaged = |reason: String| {
            ToolError::invalid_input(format!("{shown} {reason}"))
                .with_hint("Change the manifest, and run `hctk happ build` again.")
        };
        let stored: Stored =
            serde_json::from_str(&text).map_err(|e| damaged(format!("is not a bundle: {e}")))?;
        if stored.hctk_bundle != FORMAT {
            let format = stored.hctk_bundle;
            return Err(damaged(format!("has format {format}, not {FORMAT}")));
        }
        if json_digest(&stored.manifest) != stored.sha256 {
            return Err(damaged("was changed after it was built".to_owned()));
        }
        let manifest = serde_json::from_value(stored.manifest)
            .map_err(|e| damaged(format!("is not a bundle: {e}")))?;
        let directory = std::fs::canonicalize(directory)
            .map_err(|e| damaged(format!("cannot be found: {e}")))?;
        Self::new(manifest, directory)
    }

    fn new(manifest: Manifest, directory: PathBuf) -> Result<Self, ToolError> {
        let tools = validate(&manifest)?;
        Ok(Self {
            directory,
            sha256: json_digest(&json!(manifest)),
            manifest,
            tools,
        })
    }

    /// Writes the bundle, and a configuration for an MCP client that starts `server` with
    /// `profile`.
    pub(crate) fn save(
        &self,
        cx: &Ctx,
        directory: &Path,
        profile: &str,
        server: &Path,
    ) -> Result<[PathBuf; 2], ToolError> {
        let cannot = |path: &Path, e: std::io::Error| {
            ToolError::invalid_input(format!("cannot write {}: {e}", path.display()))
        };
        let paths = [directory.join(BUNDLE), directory.join(CLIENT)];
        // `mcp.json` is a name that other programs use too.
        let ours = read(&paths[0]).is_ok_and(|text| serde_json::from_str::<Stored>(&text).is_ok());
        if let Some(path) = paths.iter().find(|path| !ours && path.exists()) {
            return Err(ToolError::invalid_input(format!(
                "{} exists and is not from an hctk bundle",
                path.display()
            ))
            .with_hint("Choose another directory for --out."));
        }
        std::fs::create_dir_all(directory).map_err(|e| cannot(directory, e))?;
        let absolute = |path: &Path| std::fs::canonicalize(path).map_err(|e| cannot(path, e));
        let stored = json!(Stored {
            hctk_bundle: FORMAT,
            sha256: self.sha256.clone(),
            manifest: json!(self.manifest),
        });
        // A client starts the server from any directory, so every path is absolute.
        let client = json!({ "mcpServers": { self.server_name(cx): {
            "command": server,
            "args": [
                "serve", "happ",
                "--bundle", absolute(directory)?,
                "--profile", profile,
            ],
        }}});
        for (path, content) in paths.iter().zip([stored, client]) {
            std::fs::write(path, format!("{content:#}\n")).map_err(|e| cannot(path, e))?;
        }
        Ok(paths)
    }

    /// Names the hApp and the environment, so that two servers cannot be confused.
    pub fn server_name(&self, cx: &Ctx) -> String {
        format!("hctk-{}-{}", self.name(), cx.profile.environment())
    }

    /// The app's name, which each tool's name starts with.
    pub fn name(&self) -> &str {
        &self.manifest.app.name
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn tools(&self) -> &[Tool] {
        &self.tools
    }

    pub fn role(&self) -> &str {
        &self.manifest.app.role
    }

    pub fn dna_hashes(&self) -> &[String] {
        &self.manifest.app.dna_hashes
    }

    /// Finds a tool by its whole name, or without the app's.
    pub fn tool(&self, name: &str) -> Option<&Tool> {
        let short = |tool: &&Tool| tool.name.split_once('.').is_some_and(|(_, s)| s == name);
        self.tools
            .iter()
            .find(|tool| tool.name == name)
            .or_else(|| self.tools.iter().find(short))
    }

    /// Refuses a profile for another release line or another role.
    pub fn check_profile(&self, cx: &Ctx) -> Result<(), ToolError> {
        let app = &self.manifest.app;
        let version = &cx.profile.profile.holochain;
        if !version.starts_with(&format!("{}.", app.holochain)) {
            return Err(ToolError::new(
                ErrorCode::VersionMismatch,
                format!(
                    "`{}` is for Holochain {}, but the profile has {version}",
                    app.name, app.holochain
                ),
            ));
        }
        match &cx.profile.grant {
            Some(grant) if grant.role != app.role => Err(ToolError::invalid_input(format!(
                "`{}` is for role `{}`, but the profile grants `{}`",
                app.name, app.role, grant.role
            ))),
            _ => Ok(()),
        }
    }

    /// Refuses credentials for a DNA that the manifest does not list. A connection made
    /// with them proves that the app still runs that same cell.
    pub fn check_cell(&self, credentials: &Credentials) -> Result<(), ToolError> {
        let found = credentials.cell_id().dna_hash().to_string();
        if self.dna_hashes().contains(&found) {
            return Ok(());
        }
        Err(ToolError::new(
            ErrorCode::DnaHashMismatch,
            format!(
                "the cell runs DNA {found}, which the manifest of `{}` does not list",
                self.name()
            ),
        )
        .with_hint(
            "Check that the profile is for the right app. If the DNA did change, review the \
             manifest against it before adding the hash.",
        ))
    }
}

fn read(path: &Path) -> Result<String, ToolError> {
    let cannot = |reason: String| {
        ToolError::invalid_input(format!("cannot read {}: {reason}", path.display()))
    };
    let length = path.metadata().map_err(|e| cannot(e.to_string()))?.len();
    if length > MAX_FILE {
        return Err(cannot(format!("larger than {MAX_FILE} bytes")));
    }
    std::fs::read_to_string(path).map_err(|e| cannot(e.to_string()))
}
