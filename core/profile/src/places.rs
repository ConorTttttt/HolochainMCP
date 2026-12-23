//! Where a program finds its profiles and its other data.
//!
//! A copy in use must not take a profile from the current directory: a cloned repository
//! could then supply its own `unyt-1.0`, with another network or a wider grant. So only
//! a debug build looks around it, for the checkout that it was built in.

use crate::{invalid, ProfileError, DEFAULT_PROFILE};
use std::path::{Path, PathBuf};

/// Set by whoever administers the machine, so it comes before what a package ships.
const SYSTEM: &str = "/etc/hctk";
const SHARED: &str = "/usr/share/hctk";

/// Whether to use the rules of an installed copy. Always, in a release build. A debug
/// build does so if `HCTK_INSTALLED` is set to anything, for the tests. Nothing turns the
/// rules off.
pub fn installed() -> bool {
    !cfg!(debug_assertions) || variable("HCTK_INSTALLED").is_some()
}

fn variable(name: &str) -> Option<PathBuf> {
    let value = std::env::var_os(name).filter(|value| !value.is_empty())?;
    Some(value.into())
}

/// `HCTK_HOME`, if it is set.
pub fn home() -> Option<PathBuf> {
    variable("HCTK_HOME")
}

/// The directories that may hold `profiles/`, the first one to be used first.
///
/// Installed: `HCTK_HOME`, `/etc/hctk`, `share/hctk` beside the program's own `bin`, then
/// `/usr/share/hctk`. In a checkout: `HCTK_HOME` if it is set, otherwise the nearest
/// directory at or above the current one that has `profiles/`.
pub fn places() -> Result<Vec<PathBuf>, ProfileError> {
    let home = home();
    if installed() {
        return for_installed(home, program().as_deref());
    }
    Ok(for_checkout(home, std::env::current_dir().ok().as_deref()))
}

/// Where this program really is, with links followed.
fn program() -> Option<PathBuf> {
    std::env::current_exe().and_then(std::fs::canonicalize).ok()
}

/// `share/hctk` beside the program's own `bin`.
fn beside(program: &Path) -> Option<PathBuf> {
    Some(program.parent()?.parent()?.join("share/hctk"))
}

/// Whether an installed copy brought this file with it.
pub(crate) fn shipped(file: &Path) -> bool {
    let own = program().and_then(|program| beside(&program));
    installed() && own.is_some_and(|own| file.starts_with(own))
}

fn for_installed(
    home: Option<PathBuf>,
    program: Option<&Path>,
) -> Result<Vec<PathBuf>, ProfileError> {
    if home.as_ref().is_some_and(|home| !home.is_absolute()) {
        return Err(invalid(
            "HCTK_HOME",
            "an installed copy needs an absolute path here, because it reads nothing from \
             the current directory",
        ));
    }
    let mut places: Vec<PathBuf> = Vec::new();
    for place in home
        .into_iter()
        .chain([SYSTEM.into()])
        .chain(program.and_then(beside))
        .chain([SHARED.into()])
    {
        if !places.contains(&place) {
            places.push(place);
        }
    }
    Ok(places)
}

fn for_checkout(home: Option<PathBuf>, start: Option<&Path>) -> Vec<PathBuf> {
    let above = || {
        let mut above = start?.ancestors();
        above.find(|dir| dir.join("profiles").is_dir())
    };
    let home = home.or_else(|| above().map(Path::to_owned));
    home.into_iter().collect()
}

/// `$XDG_DATA_HOME/hctk`, for what a person builds on their own machine, such as the
/// documentation index.
pub fn user_data_dir() -> Option<PathBuf> {
    let data = variable("XDG_DATA_HOME")
        .filter(|path| path.is_absolute())
        .or_else(|| Some(variable("HOME")?.join(".local/share")))?;
    Some(data.join("hctk"))
}

/// The file of the profile with this name.
pub(crate) fn find(places: &[PathBuf], name: &str) -> Result<PathBuf, ProfileError> {
    let paths = places
        .iter()
        .map(|place| place.join("profiles").join(format!("{name}.toml")));
    let paths: Vec<PathBuf> = paths.collect();
    if let Some(path) = paths.iter().find(|path| path.is_file()) {
        return Ok(path.clone());
    }
    let searched = if paths.is_empty() {
        "no `profiles` directory here or above; set HCTK_HOME or pass a path".to_owned()
    } else {
        let paths: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        format!("looked for {}", paths.join(", "))
    };
    Err(ProfileError::NotFound {
        name: name.to_owned(),
        searched,
    })
}

/// The name and file of every profile that can be chosen by name. The default one is
/// first.
pub fn configured() -> Result<Vec<(String, PathBuf)>, ProfileError> {
    Ok(names(&places()?))
}

fn names(places: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = Vec::new();
    for place in places {
        let entries = std::fs::read_dir(place.join("profiles"));
        for path in entries.into_iter().flatten().flatten().map(|e| e.path()) {
            let toml = path
                .extension()
                .is_some_and(|extension| extension == "toml");
            let name = path.file_stem().and_then(|name| name.to_str());
            let Some(name) = name.filter(|_| toml && path.is_file()) else {
                continue;
            };
            // The one in an earlier place hides it, as in `find`.
            if !found.iter().any(|(known, _)| known == name) {
                found.push((name.to_owned(), path.clone()));
            }
        }
    }
    found.sort_by_key(|(name, _)| (name != DEFAULT_PROFILE, name.clone()));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new directory with these profiles in it. Each says where it is.
    fn place(name: &str, profiles: &[&str]) -> PathBuf {
        let id = std::process::id();
        let dir = std::env::temp_dir().join(format!("hctk-places-{id}-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("profiles")).unwrap();
        for profile in profiles {
            let path = dir.join("profiles").join(format!("{profile}.toml"));
            std::fs::write(path, name).unwrap();
        }
        dir
    }

    #[test]
    fn an_installed_copy_never_looks_in_the_current_directory() {
        let program = Path::new("/opt/hctk/bin/hctk");
        let places = for_installed(Some("/srv/hctk".into()), Some(program)).unwrap();
        let expected = [
            "/srv/hctk",
            "/etc/hctk",
            "/opt/hctk/share/hctk",
            "/usr/share/hctk",
        ];
        assert_eq!(places, expected.map(PathBuf::from));
        // From `/usr/bin`, two of them are the same.
        let places = for_installed(None, Some(Path::new("/usr/bin/hctk"))).unwrap();
        assert_eq!(places, ["/etc/hctk", "/usr/share/hctk"].map(PathBuf::from));
        for relative in [".", "hctk", "../hctk"] {
            let error = for_installed(Some(relative.into()), None).unwrap_err();
            assert!(error.to_string().contains("HCTK_HOME"), "{error}");
        }
    }

    #[test]
    fn a_checkout_is_found_from_a_directory_inside_it() {
        let checkout = place("checkout", &["p"]);
        let inside = checkout.join("core/profile");
        assert_eq!(
            for_checkout(None, Some(&inside)),
            std::slice::from_ref(&checkout)
        );
        let home = PathBuf::from("/srv/hctk");
        assert_eq!(for_checkout(Some(home.clone()), Some(&inside)), [home]);
        assert!(for_checkout(None, None).is_empty());
        std::fs::remove_dir_all(checkout).unwrap();
    }

    #[test]
    fn an_earlier_place_hides_a_later_one() {
        let first = place("first", &["b", "a"]);
        let second = place("second", &["a", "c", DEFAULT_PROFILE]);
        let places = [first.clone(), PathBuf::from("/nonexistent"), second.clone()];
        let read = |name| std::fs::read_to_string(find(&places, name).unwrap()).unwrap();
        assert_eq!(read("a"), "first");
        assert_eq!(read("c"), "second");
        let error = find(&places, "d").unwrap_err().to_string();
        assert!(error.contains("/nonexistent/profiles/d.toml"), "{error}");
        let listed = names(&places);
        let listed: Vec<&str> = listed.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(listed, [DEFAULT_PROFILE, "a", "b", "c"]);
        for dir in [first, second] {
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
