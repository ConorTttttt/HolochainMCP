//! Writes the credentials file.

use crate::Credentials;
use hctk_ops::ToolError;
use std::fs::DirBuilder;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

/// A private file beside the final one, opened before a grant is committed. A bad
/// path then fails while there is still nothing to undo.
pub(super) struct Pending {
    path: PathBuf,
    file: NamedTempFile,
}

impl Pending {
    pub(super) fn open(path: &Path) -> Result<Self, ToolError> {
        let directory = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        let open = || {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(directory)?;
            // `tempfile` creates the file with mode 0600, whatever the umask.
            NamedTempFile::new_in(directory)
        };
        let file = open().map_err(|e| {
            ToolError::invalid_input(format!(
                "cannot write credentials in {}: {e}",
                directory.display()
            ))
        })?;
        Ok(Self {
            path: path.to_owned(),
            file,
        })
    }

    /// Moves the finished file into place, so that a reader never sees part of one.
    pub(super) fn save(mut self, credentials: &Credentials, replace: bool) -> std::io::Result<()> {
        self.file.write_all(credentials.to_json().as_bytes())?;
        self.file.as_file().sync_all()?;
        if replace {
            self.file.persist(&self.path)?;
        } else {
            self.file.persist_noclobber(&self.path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::tests::{cx, sample};
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_file_and_its_directory_are_private() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("sandbox/fixture.json");
        let pending = Pending::open(&path).unwrap();
        pending.save(&sample(), false).unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        Credentials::load(&path, &cx()).unwrap();

        // A loose file does not pass its mode on.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        Pending::open(&path).unwrap().save(&sample(), true).unwrap();
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn an_existing_file_is_kept_and_nothing_is_left_behind() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("fixture.json");
        std::fs::write(&path, "kept").unwrap();
        assert!(Pending::open(&path)
            .unwrap()
            .save(&sample(), false)
            .is_err());
        drop(Pending::open(&path).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "kept");
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }
}
