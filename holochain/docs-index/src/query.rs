//! Exact lookup and ranked search.

use crate::{Index, Removed, Symbol, SymbolKind};
use hctk_ops::{ErrorCode, ToolError};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeSet, HashMap};

/// Crates whose items `hdi::prelude` re-exports. `hdk::prelude` adds its own and
/// `holochain_zome_types`.
const HDI_PRELUDE: [&str; 8] = [
    "hdi",
    "hdk_derive",
    "holo_hash",
    "holochain_integrity_types",
    "holochain_serialized_bytes",
    "holochain_timestamp",
    "holochain_wasmer_common",
    "holochain_wasmer_guest",
];

/// Words too common to rank by.
const STOP_WORDS: [&str; 30] = [
    "a", "an", "and", "are", "can", "do", "does", "for", "from", "how", "i", "in", "is", "it",
    "my", "of", "on", "or", "should", "that", "the", "this", "to", "what", "when", "where",
    "which", "who", "with", "you",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HitKind {
    Symbol,
    Guide,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Hit {
    pub kind: HitKind,
    /// Symbol path or guide heading.
    pub title: String,
    pub source: String,
    pub version: String,
    pub file: String,
    pub line: u32,
    /// The signature, for a symbol.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// First paragraph of a symbol's documentation, or a guide section in full.
    pub text: String,
    /// Query words that this hit contains.
    pub matched: Vec<String>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct SearchOutput {
    /// Best first. These are related entries, not confirmed answers.
    pub hits: Vec<Hit>,
    /// Names in the query that the pinned sources do not have.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unknown_names: Vec<String>,
}

impl Index {
    /// Finds a symbol by its exact name. Accepts `author`, `Action::author`,
    /// `hdk::prelude::Action::author` and the full module path.
    ///
    /// A name that is not there is an error. It never returns a near match.
    pub fn lookup(&self, query: &str, source: Option<&str>) -> Result<Vec<&Symbol>, ToolError> {
        let segments = parse_path(query).ok_or_else(|| {
            ToolError::invalid_input(format!("`{query}` is not a symbol name"))
                .with_hint("Pass one name, such as `Action::author`. Use docs.search for a phrase.")
        })?;
        if let Some(source) = source {
            if self.source(source).is_none() {
                let known: Vec<&str> = self.sources.iter().map(|s| s.name.as_str()).collect();
                return Err(
                    ToolError::invalid_input(format!("no source named `{source}`"))
                        .with_hint(format!("Sources: {}.", known.join(", "))),
                );
            }
        }
        if let Some(removed) = self.find_removed(&segments) {
            return Err(self.removed_error(query, removed));
        }
        let path = segments.join("::");
        let candidates = || {
            self.symbols
                .iter()
                .filter(|symbol| source.is_none_or(|source| symbol.source == source))
        };
        // `get` should mean the function, not every `*::get` method.
        let mut found: Vec<&Symbol> = candidates().filter(|s| s.path == path).collect();
        if found.is_empty() {
            found = candidates().filter(|s| matches(s, &segments)).collect();
        }
        if found.is_empty() {
            return Err(self.missing_error(query, &segments, source));
        }
        found.sort_by_key(|symbol| self.is_reexported(symbol));
        Ok(found)
    }

    /// Ranks symbols and guide sections against a phrase.
    ///
    /// Names in the phrase are checked first, so a question about a removed name
    /// fails with its replacement and is not answered with something similar.
    pub fn search(&self, query: &str, limit: usize) -> Result<SearchOutput, ToolError> {
        let mut unknown_names = Vec::new();
        let words: Vec<&str> = query
            .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
            .map(|word| word.trim_matches(':'))
            .filter(|word| !word.is_empty())
            .collect();
        for word in &words {
            if !looks_like_code(word) {
                continue;
            }
            if let Err(error) = self.lookup(word, None) {
                if words.len() == 1 || error.context.contains_key("last_seen") {
                    return Err(error);
                }
                if error.code == ErrorCode::SymbolNotInPinnedVersion {
                    unknown_names.push((*word).to_owned());
                }
            }
        }

        let terms: BTreeSet<String> = tokens(query)
            .into_iter()
            .filter(|term| !STOP_WORDS.contains(&term.as_str()))
            .collect();
        if terms.is_empty() {
            return Err(ToolError::invalid_input(
                "the query has no searchable words",
            ));
        }
        Ok(SearchOutput {
            hits: self.rank(&terms, limit),
            unknown_names,
        })
    }

    fn rank(&self, terms: &BTreeSet<String>, limit: usize) -> Vec<Hit> {
        struct Doc<'a> {
            title: Vec<String>,
            body: Vec<String>,
            weight: f64,
            entry: Result<&'a Symbol, &'a crate::GuideSection>,
        }
        let symbols = self.symbols.iter().map(|symbol| Doc {
            title: tokens(&symbol.path),
            body: tokens(&format!("{} {}", symbol.signature, symbol.doc)),
            weight: match symbol.kind {
                SymbolKind::Field | SymbolKind::Variant => 0.7,
                _ if self.is_reexported(symbol) => 0.8,
                _ => 1.0,
            },
            entry: Ok(symbol),
        });
        let guides = self.guides.iter().map(|section| Doc {
            title: tokens(&section.heading),
            body: tokens(&section.text),
            weight: 1.0,
            entry: Err(section),
        });
        let docs: Vec<Doc<'_>> = symbols.chain(guides).collect();

        let mut frequency: HashMap<&str, usize> = HashMap::new();
        for doc in &docs {
            for term in terms {
                if doc.title.contains(term) || doc.body.contains(term) {
                    *frequency.entry(term).or_default() += 1;
                }
            }
        }
        let count = docs.len() as f64;
        let mut scored: Vec<(f64, &Doc<'_>, Vec<String>)> = docs
            .iter()
            .filter_map(|doc| {
                let mut score = 0.0;
                let mut matched = Vec::new();
                for term in terms {
                    let in_title = doc.title.contains(term);
                    let in_body = doc.body.iter().filter(|word| *word == term).count() as f64;
                    if !in_title && in_body == 0.0 {
                        continue;
                    }
                    matched.push(term.clone());
                    let rarity = (count / frequency[term.as_str()] as f64).ln_1p();
                    // A title match counts for more in a short title. Repeats in a
                    // body count for less each time, and for less in a long body.
                    let title = if in_title {
                        3.0 / (doc.title.len() as f64).sqrt()
                    } else {
                        0.0
                    };
                    let length = 1.0 + doc.body.len() as f64 / 150.0;
                    score += rarity * (title + in_body / (in_body + length));
                }
                let coverage = matched.len() as f64 / terms.len() as f64;
                (!matched.is_empty()).then_some((score * coverage * doc.weight, doc, matched))
            })
            .collect();
        // The sort is stable and the index order is fixed, so ties are repeatable.
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, doc, matched)| match doc.entry {
                Ok(symbol) => Hit {
                    kind: HitKind::Symbol,
                    title: symbol.path.clone(),
                    version: self.version_of(&symbol.source),
                    source: symbol.source.clone(),
                    file: symbol.file.clone(),
                    line: symbol.line,
                    signature: Some(symbol.signature.clone()),
                    text: symbol
                        .doc
                        .split("\n\n")
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                    matched,
                },
                Err(section) => Hit {
                    kind: HitKind::Guide,
                    title: section.heading.clone(),
                    version: self.version_of(&section.source),
                    source: section.source.clone(),
                    file: section.file.clone(),
                    line: section.line,
                    signature: None,
                    text: section.text.clone(),
                    matched,
                },
            })
            .collect()
    }

    pub(crate) fn version_of(&self, source: &str) -> String {
        self.source(source)
            .map(|source| source.version.clone())
            .unwrap_or_default()
    }

    fn is_reexported(&self, symbol: &Symbol) -> bool {
        self.source(&symbol.source)
            .is_some_and(|source| source.reexported)
    }

    /// Finds the removed name that a query refers to: the name itself, a member of
    /// a removed type, or the bare name of a removed member.
    fn find_removed(&self, query: &[&str]) -> Option<&Removed> {
        let item = query
            .iter()
            .position(|segment| segment.starts_with(|c: char| c.is_uppercase()))
            .unwrap_or(query.len() - 1);
        let exact = self.removed.iter().find(|entry| {
            let removed: Vec<&str> = entry.path.split("::").collect();
            query[item..].starts_with(&removed)
        });
        exact.or_else(|| {
            let [name] = query else { return None };
            let still_exists = self
                .symbols
                .iter()
                .any(|symbol| symbol.path.rsplit("::").next() == Some(name));
            self.removed
                .iter()
                .find(|entry| !still_exists && entry.path.rsplit("::").next() == Some(name))
        })
    }

    fn removed_error(&self, query: &str, removed: &Removed) -> ToolError {
        let version = self.version_of(&removed.source);
        let source = &removed.source;
        let (message, hint) = match &removed.replacement {
            Some(replacement) => (
                format!("`{query}` is not in {source} {version}. Use `{replacement}`."),
                format!("{} Look up `{replacement}`.", removed.note),
            ),
            None => (
                format!("`{query}` is not in {source} {version}. Nothing replaces it."),
                removed.note.clone(),
            ),
        };
        ToolError::new(ErrorCode::SymbolNotInPinnedVersion, message)
            .with_hint(hint)
            .with_context("symbol", removed.path.as_str())
            .with_context("replacement", json!(removed.replacement))
            .with_context("source", source.as_str())
            .with_context("version", version)
            .with_context("last_seen", removed.last_seen.as_str())
    }

    fn missing_error(&self, query: &str, segments: &[&str], source: Option<&str>) -> ToolError {
        let name = segments.last().copied().unwrap_or_default();
        // Exact last names only, and labelled as different symbols.
        let same_name: BTreeSet<&str> = self
            .symbols
            .iter()
            .filter(|symbol| symbol.path.rsplit("::").next() == Some(name))
            .map(|symbol| symbol.path.as_str())
            .take(10)
            .collect();
        let place = source.map_or_else(
            || "the pinned sources".to_owned(),
            |source| format!("{source} {}", self.version_of(source)),
        );
        let mut error = ToolError::new(
            ErrorCode::SymbolNotInPinnedVersion,
            format!("`{query}` is not in {place}."),
        )
        .with_context("symbol", segments.join("::"));
        if same_name.is_empty() {
            error = error
                .with_hint("Do not guess a similar name. Describe what you need with docs.search.");
        } else {
            error = error
                .with_hint(
                    "Other symbols end in the same name. They are not the one you asked for.",
                )
                .with_context("different_symbols_with_this_name", json!(same_name));
        }
        error
    }
}

/// Splits a symbol name into segments. Drops `()`, `!`, generics and backticks.
fn parse_path(query: &str) -> Option<Vec<&str>> {
    let query = query.trim().trim_matches('`');
    let query = query.strip_prefix("::").unwrap_or(query);
    let end = query.find(['(', '<', '!']).unwrap_or(query.len());
    let segments: Vec<&str> = query[..end].split("::").collect();
    let valid = segments.iter().all(|segment| {
        !segment.is_empty()
            && !segment.starts_with(|c: char| c.is_ascii_digit())
            && segment.chars().all(|c| c.is_alphanumeric() || c == '_')
    });
    valid.then_some(segments)
}

/// Whether a path of two or more segments, or a bare member name, names `symbol`.
fn matches(symbol: &Symbol, query: &[&str]) -> bool {
    let path: Vec<&str> = symbol.path.split("::").collect();
    let mut full = vec![symbol.source.as_str()];
    full.extend(symbol.module.split("::").filter(|part| !part.is_empty()));
    full.extend(&path);
    if full.ends_with(query) {
        return true;
    }
    match query {
        ["hdi", "prelude", rest @ ..] => rest == path && in_prelude(&symbol.source, false),
        ["hdk", "prelude", rest @ ..] => rest == path && in_prelude(&symbol.source, true),
        // Crates re-export at the root what their private modules define.
        [source, rest @ ..] => *source == symbol.source && rest == path,
        [] => false,
    }
}

fn in_prelude(source: &str, hdk: bool) -> bool {
    HDI_PRELUDE.contains(&source) || (hdk && matches!(source, "hdk" | "holochain_zome_types"))
}

/// True for `a::b`, `snake_case` and `CamelCase`, but not for ordinary words.
fn looks_like_code(word: &str) -> bool {
    word.contains("::")
        || word.contains('_')
        || (word.chars().skip(1).any(char::is_uppercase) && word.chars().any(char::is_lowercase))
}

/// Lower-case words, with `snake_case` and `CamelCase` split and plurals folded.
fn tokens(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut after_lower = false;
    for c in text.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && after_lower) {
            finish(&mut word, &mut words);
        }
        if c.is_alphanumeric() {
            word.extend(c.to_lowercase());
        }
        after_lower = c.is_lowercase() || c.is_numeric();
    }
    finish(&mut word, &mut words);
    words
}

fn finish(word: &mut String, words: &mut Vec<String>) {
    if word.len() > 3 && word.ends_with('s') && !word.ends_with("ss") {
        word.pop();
    }
    if !word.is_empty() {
        words.push(std::mem::take(word));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GuideSection, Source, FORMAT};
    use hctk_ops::Retry;

    fn symbol(source: &str, module: &str, path: &str, doc: &str) -> Symbol {
        Symbol {
            path: path.into(),
            kind: SymbolKind::Method,
            source: source.into(),
            module: module.into(),
            file: "src/x.rs".into(),
            line: 1,
            signature: format!("pub fn {path}()"),
            doc: doc.into(),
            cfg: None,
        }
    }

    fn removed(path: &str, replacement: Option<&str>) -> Removed {
        Removed {
            path: path.into(),
            source: "holochain_integrity_types".into(),
            last_seen: "0.7.0".into(),
            replacement: replacement.map(Into::into),
            note: "Gone.".into(),
        }
    }

    fn index() -> Index {
        let types = "holochain_integrity_types";
        let source = |name: &str, reexported| Source {
            name: name.into(),
            version: "0.7.1".into(),
            sha256: None,
            reexported,
        };
        Index {
            format: FORMAT,
            sources: vec![source("hdk", false), source(types, true)],
            symbols: vec![
                symbol(types, "action", "Action", "A chain action."),
                symbol(types, "action", "Action::author", "Who authored it."),
                symbol(types, "action", "ActionData::Create", ""),
                symbol(types, "op", "Op::author", "Who authored the op."),
                symbol("hdk", "entry", "get", "Gets a record by hash."),
                symbol("hdk", "path", "Path::get", ""),
            ],
            guides: vec![GuideSection {
                heading: "Rules > Locking funds".into(),
                source: "hdk".into(),
                file: "rules.md".into(),
                line: 9,
                text: "Funds can be locked.".into(),
            }],
            removed: vec![
                removed("Action::signer", Some("Action::author")),
                removed("Create", Some("ActionData::Create")),
                removed("block_agent", None),
            ],
        }
    }

    fn paths(query: &str) -> Vec<String> {
        let index = index();
        let found = index.lookup(query, None);
        found
            .unwrap_or_else(|e| panic!("{query}: {e}"))
            .iter()
            .map(|s| s.path.clone())
            .collect()
    }

    #[test]
    fn every_spelling_of_a_path_finds_it() {
        for query in [
            "Action::author",
            "`Action::author()`",
            "action::Action::author",
            "hdi::prelude::Action::author",
            "hdk::prelude::Action::author",
            "holochain_integrity_types::Action::author",
            "holochain_integrity_types::action::Action::author",
        ] {
            assert_eq!(paths(query), ["Action::author"], "{query}");
        }
        assert_eq!(paths("author"), ["Action::author", "Op::author"]);
        assert_eq!(paths("get"), ["get"]);
        assert_eq!(paths("hdk::prelude::get"), ["get"]);
        assert_eq!(paths("ActionData::Create"), ["ActionData::Create"]);
    }

    #[test]
    fn removed_names_give_the_replacement() {
        for (query, replacement) in [
            ("Action::signer", json!("Action::author")),
            ("signer", json!("Action::author")),
            ("hdk::prelude::Action::signer()", json!("Action::author")),
            ("Create", json!("ActionData::Create")),
            ("Create::author", json!("ActionData::Create")),
            ("hdi::prelude::Create", json!("ActionData::Create")),
            ("hdk::prelude::block_agent", json!(null)),
        ] {
            let error = index().lookup(query, None).unwrap_err();
            assert_eq!(error.code, ErrorCode::SymbolNotInPinnedVersion, "{query}");
            assert_eq!(error.retry, Retry::AfterChange);
            assert_eq!(error.context["replacement"], replacement, "{query}");
        }
    }

    #[test]
    fn unknown_names_are_never_answered_with_a_neighbour() {
        for query in [
            "Action::authr",
            "Actions",
            "action",
            "get_",
            "hdi::prelude::get",
            "hdk::Action",
            "Foo::author",
        ] {
            let error = index().lookup(query, None).unwrap_err();
            assert_eq!(error.code, ErrorCode::SymbolNotInPinnedVersion, "{query}");
            assert!(!error.context.contains_key("replacement"), "{query}");
        }
        let error = index().lookup("Foo::author", None).unwrap_err();
        assert_eq!(
            error.context["different_symbols_with_this_name"],
            json!(["Action::author", "Op::author"])
        );
    }

    #[test]
    fn malformed_queries_are_invalid_input() {
        for query in ["", "a b", "::", "a::", "9x"] {
            let error = index().lookup(query, None).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidInput, "{query:?}");
        }
        assert_eq!(
            index().lookup("get", Some("nope")).unwrap_err().code,
            ErrorCode::InvalidInput
        );
    }

    #[test]
    fn search_ranks_and_refuses_removed_names() {
        let index = index();
        let found = index.search("who authored the action", 3).unwrap();
        assert_eq!(found.hits[0].title, "Action::author");
        let found = index.search("lock funds", 3).unwrap();
        assert_eq!(found.hits[0].kind, HitKind::Guide);

        let error = index.search("how do I use Action::signer?", 3).unwrap_err();
        assert_eq!(error.context["replacement"], "Action::author");
        let error = index.search("get_nothing", 3).unwrap_err();
        assert_eq!(error.code, ErrorCode::SymbolNotInPinnedVersion);
        let found = index.search("record from get_nothing", 3).unwrap();
        assert_eq!(found.unknown_names, ["get_nothing"]);
        assert!(index.search("the of", 3).is_err());
    }

    #[test]
    fn a_wrong_removed_table_is_reported() {
        let mut index = index();
        assert!(index.removed_problems().is_empty());
        index.removed.push(removed("Action::author", Some("Nope")));
        assert_eq!(index.removed_problems().len(), 2);
    }

    #[test]
    fn the_shipped_removed_table_parses() {
        crate::parse_removed(crate::REMOVED).unwrap();
    }
}
