//! Finds `hctk-mcp`, for the client configurations. A client starts it from any
//! directory and with its own path, so only an absolute path will do.

use hctk_ops::ToolError;
use std::path::{Path, PathBuf};

const SERVER: &str = "hctk-mcp";

/// The server beside this program, or else the first one on the path.
pub fn find() -> Result<PathBuf, ToolError> {
    let started_as = std::env::args_os().next().map(PathBuf::from);
    let program = std::env::current_exe().ok();
    // Nix gives each program a directory of its own, and one with links to both. The name
    // that this was started with can be in the second.
    let beside = [started_as, program];
    let beside = beside.iter().flatten().filter_map(|path| path.parent());
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path: Vec<PathBuf> = std::env::split_paths(&path).collect();
    first(beside.chain(path.iter().map(PathBuf::as_path))).ok_or_else(|| {
        ToolError::invalid_input(format!(
            "{SERVER} is neither beside this program nor on the path"
        ))
        .with_hint(format!(
            "Install it, or pass --command with its path to `{MCP_CONFIG}`."
        ))
    })
}

const MCP_CONFIG: &str = "hctk mcp-config";

fn first<'a>(directories: impl Iterator<Item = &'a Path>) -> Option<PathBuf> {
    directories
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(SERVER))
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_directory_is_never_used() {
        let dir = std::env::temp_dir().join(format!("hctk-server-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SERVER), "").unwrap();
        let find = |dirs: &[&Path]| first(dirs.iter().copied());
        assert_eq!(find(&[Path::new("."), Path::new("")]), None);
        assert_eq!(
            find(&[Path::new("/nonexistent"), &dir]),
            Some(dir.join(SERVER))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
