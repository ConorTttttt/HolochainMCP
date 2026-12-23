//! Loading a template directory.

use hctk_ops::ToolError;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// More than any shipped file. A cap, so that nothing huge is read into memory.
const FILE_LIMIT: u64 = 1024 * 1024;

pub struct Template {
    pub name: String,
    pub definition: Value,
    pub runtime: Value,
    pub output: Value,
    pub code: String,
    /// `None` if the file is absent, which is itself a finding.
    pub options: Option<Value>,
    /// File name and contents of each Smart Agreement.
    pub agreements: Vec<(String, Value)>,
}

impl Template {
    /// Loads `name` from `root`. The name is one directory, never a path, and the
    /// directory must be inside `root` once links are followed.
    pub fn load(root: &Path, name: &str) -> Result<Self, ToolError> {
        let plain = !name.is_empty()
            && name.len() <= 100
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !plain {
            return Err(ToolError::invalid_input(format!(
                "`{name}` is not a template name: use one directory name from `agreements.list`"
            )));
        }
        let root = root.canonicalize().map_err(|e| unreadable(root, &e))?;
        let dir = root.join(name);
        let dir = dir.canonicalize().map_err(|_| {
            ToolError::invalid_input(format!("no template named `{name}`"))
                .with_hint("`agreements.list` names them.")
        })?;
        if dir.parent() != Some(root.as_path()) {
            return Err(ToolError::invalid_input(format!(
                "`{name}` is outside the template directory"
            )));
        }
        let json = |file: &str| -> Result<Value, ToolError> {
            serde_json::from_str(&read(&dir, &dir.join(file))?).map_err(|e| {
                ToolError::invalid_input(format!("{name}/{file} is not valid JSON: {e}"))
            })
        };
        let options = dir
            .join("other_options.json")
            .exists()
            .then(|| json("other_options.json"))
            .transpose()?;
        let mut agreements = Vec::new();
        let folder = dir.join("agreements");
        if folder.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(&folder)
                .map_err(|e| unreadable(&folder, &e))?
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
                .collect();
            files.sort();
            for path in files {
                let file = path.file_name().unwrap_or_default().to_string_lossy();
                let text = read(&dir, &path)?;
                let value = serde_json::from_str(&text).map_err(|e| {
                    ToolError::invalid_input(format!("{name}/agreements/{file} is not JSON: {e}"))
                })?;
                agreements.push((file.into_owned(), value));
            }
        }
        Ok(Self {
            name: name.to_owned(),
            definition: json("agreement_definition_input.json")?,
            runtime: json("runtime_input_signature.json")?,
            output: json("output_signature.json")?,
            code: read(&dir, &dir.join("execution_code.rhai"))?,
            options,
            agreements,
        })
    }

    /// The names of the directories in `root` that hold a template.
    pub fn list(root: &Path) -> Result<Vec<String>, ToolError> {
        let mut names: Vec<String> = std::fs::read_dir(root)
            .map_err(|e| unreadable(root, &e))?
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().join("execution_code.rhai").is_file())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        Ok(names)
    }
}

fn unreadable(path: &Path, error: &std::io::Error) -> ToolError {
    ToolError::invalid_input(format!("cannot read {}: {error}", path.display()))
}

/// Reads a file that is inside `dir` once links are followed.
fn read(dir: &Path, path: &Path) -> Result<String, ToolError> {
    let real = path.canonicalize().map_err(|e| unreadable(path, &e))?;
    if !real.starts_with(dir) {
        return Err(ToolError::invalid_input(format!(
            "{} is a link to somewhere outside the template",
            path.display()
        )));
    }
    let size = std::fs::metadata(&real)
        .map_err(|e| unreadable(path, &e))?
        .len();
    if size > FILE_LIMIT {
        return Err(ToolError::invalid_input(format!(
            "{} is larger than {FILE_LIMIT} bytes",
            path.display()
        )));
    }
    std::fs::read_to_string(&real).map_err(|e| unreadable(path, &e))
}
