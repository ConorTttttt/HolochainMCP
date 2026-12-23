//! Rules about names that a source file may use, and about Unyt's functions.
//!
//! The first two rules read tokens, so a comment or a string may still explain a name.
//! They catch mistakes, and not a determined author: the tests in which a conductor
//! refuses a write remain the proof.

use anyhow::{ensure, Context, Result};
use hctk_docs_index::{Index, SymbolKind, DEFAULT_PATH, UNYT_APP};
use hctk_profile::{Profile, DEFAULT_PROFILE, UNYT_READS, UNYT_REFUSED};
use proc_macro2::{TokenStream, TokenTree};
use std::path::{Path, PathBuf};

/// Names that only some folders may use.
struct Rule {
    names: &'static [&'static str],
    /// Folders relative to the workspace root.
    allowed: &'static [&'static str],
    reason: &'static str,
}

const RULES: [Rule; 2] = [
    Rule {
        // The app token alone permits each of these, with no scoped key. Some write to
        // the source chain.
        names: &[
            "grant_direct_signal_capability",
            "send_direct_signal",
            "create_clone_cell",
            "disable_clone_cell",
            "enable_clone_cell",
            "provide_memproofs",
            "enable_app",
        ],
        allowed: &["core/conductor-client/src/admin", "tests"],
        reason: "is an app request that no grant limits",
    },
    Rule {
        names: &["AppWebsocket", "AdminWebsocket"],
        allowed: &["core/conductor-client", "tests"],
        reason: "belongs to hctk-conductor-client, which owns the connection",
    },
];

/// Unyt's coordinator zome, as a path in its source.
const TRANSACTOR: &str = "/coordinator/transactor/";

pub fn check(root: &Path) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    for rule in RULES {
        for folder in rule.allowed {
            // After a rename the rule must fail, and not guard a folder that is gone.
            ensure!(root.join(folder).is_dir(), "{folder}/ is missing");
        }
    }
    let mut files = Vec::new();
    rust_files(root, &mut files)?;
    for file in &files {
        let relative = file.strip_prefix(root)?;
        let text = std::fs::read_to_string(file).with_context(|| file.display().to_string())?;
        problems.extend(source_problems(relative, &text)?);
    }
    // Without this file, the walk went wrong.
    let known = root.join("core/conductor-client/src/lib.rs");
    ensure!(files.contains(&known), "the source rules found no sources");

    let profile = Profile::load(&root.join(format!("profiles/{DEFAULT_PROFILE}.toml")))?;
    // Loading it checks that it was built from the commit that the profile pins.
    let index = Index::load(&root.join(DEFAULT_PATH), &profile)
        .map_err(|e| anyhow::anyhow!("{} {}", e.message, e.hint.as_deref().unwrap_or_default()))?;
    problems.extend(unyt_problems(&transactor(&index)));
    Ok(problems)
}

/// Every Rust file, whether or not Git knows it yet.
fn rust_files(directory: &Path, found: &mut Vec<PathBuf>) -> Result<()> {
    let entries = std::fs::read_dir(directory);
    for entry in entries.with_context(|| directory.display().to_string())? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type()?.is_dir() {
            if name != "target" && !name.starts_with('.') {
                rust_files(&path, found)?;
            }
        } else if name.ends_with(".rs") {
            found.push(path);
        }
    }
    Ok(())
}

fn source_problems(file: &Path, text: &str) -> Result<Vec<String>> {
    let rules: Vec<&Rule> = RULES
        .iter()
        .filter(|rule| !rule.allowed.iter().any(|folder| file.starts_with(folder)))
        .collect();
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let tokens: TokenStream = text
        .parse()
        .map_err(|e| anyhow::anyhow!("{} is not Rust: {e}", file.display()))?;
    let mut problems = Vec::new();
    visit(tokens, &mut |name, line| {
        for rule in &rules {
            if rule.names.contains(&name) {
                let (file, reason) = (file.display(), rule.reason);
                problems.push(format!("{file}:{line}: `{name}` {reason}"));
            }
        }
    });
    Ok(problems)
}

/// Calls `see` with each identifier and its line, inside macros too.
fn visit(tokens: TokenStream, see: &mut impl FnMut(&str, usize)) {
    for token in tokens {
        match token {
            TokenTree::Group(group) => visit(group.stream(), see),
            TokenTree::Ident(name) => {
                let line = name.span().start().line;
                see(name.to_string().trim_start_matches("r#"), line);
            }
            TokenTree::Punct(_) | TokenTree::Literal(_) => {}
        }
    }
}

fn transactor(index: &Index) -> Vec<&str> {
    let functions = index.symbols.iter().filter(|symbol| {
        symbol.kind == SymbolKind::ZomeFunction
            && symbol.source == UNYT_APP
            && symbol.file.contains(TRANSACTOR)
    });
    functions.map(|symbol| symbol.path.as_str()).collect()
}

/// Every function of the pinned zome is in exactly one list, and the lists name no other.
fn unyt_problems(pinned: &[&str]) -> Vec<String> {
    let mut problems = Vec::new();
    for function in pinned {
        match (
            UNYT_READS.contains(function),
            UNYT_REFUSED.contains(function),
        ) {
            (false, false) => problems.push(format!(
                "Unyt's `{function}` is not classified: review it, and add it to UNYT_REFUSED \
                 or UNYT_READS in core/profile"
            )),
            (true, true) => problems.push(format!(
                "Unyt's `{function}` is in both UNYT_READS and UNYT_REFUSED"
            )),
            _ => {}
        }
    }
    for listed in UNYT_READS.iter().chain(&UNYT_REFUSED) {
        if !pinned.contains(listed) {
            problems.push(format!(
                "UNYT_READS or UNYT_REFUSED has `{listed}`, which the pinned Unyt source lacks"
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(file: &str, text: &str) -> Vec<String> {
        source_problems(Path::new(file), text).unwrap()
    }

    #[test]
    fn an_app_request_that_writes_is_reported_outside_its_folders() {
        for name in RULES[0].names {
            let call = format!("async fn f(ws: W) {{\n    ws.{name}(1).await;\n}}");
            let problems = found("holochain/runtime/src/call.rs", &call);
            assert_eq!(problems.len(), 1, "{name}");
            let start = format!("holochain/runtime/src/call.rs:2: `{name}`");
            assert!(problems[0].starts_with(&start), "{problems:?}");
            for other in [
                "core/conductor-client/src/app.rs",
                "core/conductor-client/src/admin.rs",
                "core/test-harness/tests/sandbox.rs",
                "interfaces/bin/hctk/src/main.rs",
            ] {
                assert_eq!(found(other, &call).len(), 1, "{other}");
            }
            for allowed in [
                "core/conductor-client/src/admin/client.rs",
                "tests/e2e/src/unyt.rs",
            ] {
                assert!(found(allowed, &call).is_empty(), "{allowed}");
            }
        }
    }

    #[test]
    fn only_the_client_crate_names_a_websocket() {
        let text = "use holochain_client::{AppWebsocket as Quiet, AdminWebsocket};";
        assert_eq!(found("unyt/ledger/src/reader.rs", text).len(), 2);
        assert!(found("core/conductor-client/src/app.rs", text).is_empty());
        assert!(found("tests/e2e/src/unyt.rs", text).is_empty());
    }

    #[test]
    fn macros_and_raw_names_are_seen_but_words_are_not() {
        let file = "holochain/runtime/src/lib.rs";
        assert_eq!(found(file, "m! { x.send_direct_signal() }").len(), 1);
        assert_eq!(found(file, "fn f() { r#enable_app() }").len(), 1);
        let words = "//! enable_app\n/// `AppWebsocket`\nconst A: &str = \"enable_app\";";
        assert!(found(file, words).is_empty());
        assert!(found(file, "fn enable_apps() {}").is_empty());
    }

    #[test]
    fn a_new_or_missing_unyt_function_is_reported() {
        let mut pinned: Vec<&str> = UNYT_READS.iter().chain(&UNYT_REFUSED).copied().collect();
        assert!(unyt_problems(&pinned).is_empty());
        pinned.push("spend_everything");
        let problems = unyt_problems(&pinned);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("`spend_everything` is not classified"));
        pinned.pop();
        pinned.retain(|function| *function != "get_ledger");
        let problems = unyt_problems(&pinned);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("`get_ledger`, which the pinned Unyt source lacks"));
    }
}
