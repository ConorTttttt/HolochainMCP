//! Lists the licence that each crate in the shipped programs declares, as Markdown.
//!
//! It reports and does not judge. It fails only if a crate from elsewhere declares none.

use crate::pins::{tree, SHIPPED};
use anyhow::{ensure, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Terms that reach further than keeping a notice, so a person should read them before a
/// release. FSL-1.1 is here so that the report says when there is none.
const NOTABLE: [(&str, &str); 6] = [
    ("CAL-1.0", "source and user data obligations"),
    (
        "FSL-1.1",
        "no competing use, until it becomes another licence",
    ),
    (
        "GPL",
        "copyleft, unless the crate also offers another licence",
    ),
    ("MPL-2.0", "changes to its own files stay under it"),
    ("CDDL-1.0", "changes to its own files stay under it"),
    ("CDLA-Permissive-2.0", "for data: pass on the agreement"),
];

/// Not crates, so Cargo knows nothing of them.
const BESIDE: &str = "\
Not in either program, and not in the release archive:

- The documentation index quotes the source of hdk and hdi (CAL-1.0) and of Unyt's zome
  (FSL-1.1). Each person builds it on their own machine with `hctk index build`.
- `cargo xtask unyt fetch` downloads Unyt's hApp and `unyt_cli` (FSL-1.1), for the tests only.
";

/// Crates by the licence that they declare.
type Licences = BTreeMap<String, BTreeSet<String>>;

pub fn report(root: &Path) -> Result<()> {
    let mut crates = Licences::new();
    let mut own = BTreeSet::new();
    for program in SHIPPED {
        // The release is built for musl. Build dependencies count, because some of them
        // bring C code that is linked in.
        let tree = tree(root, program, "{p}|{l}", &["--target", TARGET])?;
        ensure!(
            tree.starts_with(&format!("{program} ")),
            "no tree for {program}"
        );
        collect(&tree, &mut crates, &mut own);
    }
    let undeclared = crates.remove("");
    print!("{}", markdown(&crates, &own));
    ensure!(
        undeclared.is_none(),
        "no licence declared by {}",
        list(&undeclared.unwrap_or_default())
    );
    Ok(())
}

const TARGET: &str = "x86_64-unknown-linux-musl";

fn collect(tree: &str, crates: &mut Licences, own: &mut BTreeSet<String>) {
    for line in tree.lines() {
        // The second time that a crate appears, ` (*)` follows.
        let line = line.trim_end_matches(" (*)");
        let (package, licence) = line.rsplit_once('|').unwrap_or((line, ""));
        let mut words = package.split(' ');
        let name = words.next().unwrap_or_default();
        let version = words.next().unwrap_or_default().trim_start_matches('v');
        // Crates of this workspace have a path. Their licence is not chosen yet.
        if words.any(|word| word.starts_with("(/")) && licence.is_empty() {
            own.insert(name.to_owned());
        } else if !name.is_empty() {
            // The old way to write OR.
            let licence = licence.replace(" / ", "/").replace('/', " OR ");
            let crates = crates.entry(licence).or_default();
            crates.insert(format!("{name} {version}"));
        }
    }
}

fn list(names: &BTreeSet<String>) -> String {
    names.iter().cloned().collect::<Vec<_>>().join(", ")
}

fn markdown(crates: &Licences, own: &BTreeSet<String>) -> String {
    let programs = SHIPPED.join("` and `");
    let mut text = format!(
        "# Licences in `{programs}`\n\n## To read before a release\n\n\
         | Licence | Crates | Why |\n| --- | --- | --- |\n"
    );
    for (licence, why) in NOTABLE {
        let found = crates
            .iter()
            .filter(|(declared, _)| declared.contains(licence));
        let found: BTreeSet<String> = found.flat_map(|(_, names)| names.clone()).collect();
        let found = match found.is_empty() {
            true => "none".to_owned(),
            false => format!("**{}**", list(&found)),
        };
        text.push_str(&format!("| {licence} | {found} | {why} |\n"));
    }
    text.push_str(&format!(
        "\n{BESIDE}\n## All\n\n| Licence | Number | Crates |\n| --- | --- | --- |\n"
    ));
    let mut all: Vec<_> = crates.iter().collect();
    all.sort_by_key(|(_, names)| std::cmp::Reverse(names.len()));
    for (licence, names) in all {
        text.push_str(&format!(
            "| {licence} | {} | {} |\n",
            names.len(),
            list(names)
        ));
    }
    text.push_str(&format!(
        "\nThis workspace's own crates have no licence yet: {}.\n",
        list(own)
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crate_is_listed_once_and_a_notable_one_is_marked() {
        let tree = "hctk v0.1.0 (/src/hctk)|\n\
                    hdk v0.7.1|CAL-1.0\n\
                    old v1.0.0|MIT/Apache-2.0\n\
                    serde v1.0.0 (proc-macro)|MIT OR Apache-2.0\n\
                    hdk v0.7.1|CAL-1.0 (*)\n\
                    bare v2.0.0|\n";
        let (mut crates, mut own) = (Licences::new(), BTreeSet::new());
        collect(tree, &mut crates, &mut own);
        assert_eq!(list(&crates[""]), "bare 2.0.0");
        assert_eq!(list(&crates["MIT OR Apache-2.0"]), "old 1.0.0, serde 1.0.0");
        assert_eq!(list(&own), "hctk");
        let text = markdown(&crates, &own);
        assert!(text.contains("| CAL-1.0 | **hdk 0.7.1** |"), "{text}");
        assert!(text.contains("| FSL-1.1 | none |"), "{text}");
    }
}
