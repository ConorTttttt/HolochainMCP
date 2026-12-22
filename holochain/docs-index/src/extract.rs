//! Reads public symbols, zome functions and guide sections out of source text.
//!
//! Compiled only with the `build` feature.

use crate::{GuideSection, Symbol, SymbolKind};
use proc_macro2::{LineColumn, Span};
use std::path::{Path, PathBuf};
use syn::spanned::Spanned;
use syn::{Attribute, Fields, ImplItem, Item, Meta, TraitItem, Visibility};

/// What to take from a crate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Every public item.
    PublicApi,
    /// Only functions marked `#[hdk_extern]`.
    ZomeFunctions,
}

/// Walks a crate's module tree from its library root. Reported files are relative to
/// `file_root`.
pub fn extract_crate(
    source: &str,
    crate_dir: &Path,
    file_root: &Path,
    mode: Mode,
) -> Result<Vec<Symbol>, String> {
    let mut walker = Walker {
        source,
        file_root,
        mode,
        out: Vec::new(),
    };
    let lib = crate_dir.join(lib_path(crate_dir)?);
    let src = lib.parent().unwrap_or(crate_dir).to_owned();
    walker.file(&lib, &src, &[], None)?;
    Ok(walker.out)
}

/// `[lib] path` from the manifest, or Cargo's default.
fn lib_path(crate_dir: &Path) -> Result<String, String> {
    let default = "src/lib.rs".to_owned();
    let Ok(manifest) = std::fs::read_to_string(crate_dir.join("Cargo.toml")) else {
        return Ok(default);
    };
    let manifest: toml::Table = manifest
        .parse()
        .map_err(|e| format!("{}: {e}", crate_dir.display()))?;
    let path = manifest.get("lib").and_then(|lib| lib.get("path"));
    Ok(path
        .and_then(toml::Value::as_str)
        .map_or(default, str::to_owned))
}

struct Walker<'a> {
    source: &'a str,
    file_root: &'a Path,
    mode: Mode,
    out: Vec<Symbol>,
}

/// The file being read, and where in the module tree it sits.
struct Scope<'a> {
    file: String,
    lines: Vec<Vec<char>>,
    /// Directory that holds this module's child files.
    children: PathBuf,
    module: &'a [String],
    cfg: Option<String>,
}

/// One item on its way into the index.
struct Found<'a> {
    path: String,
    kind: SymbolKind,
    attrs: &'a [Attribute],
    name: Span,
    start: LineColumn,
    end: LineColumn,
}

impl Walker<'_> {
    fn file(
        &mut self,
        path: &Path,
        children: &Path,
        module: &[String],
        cfg: Option<String>,
    ) -> Result<(), String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let ast = syn::parse_file(&text).map_err(|e| {
            let at = e.span().start();
            format!("{}:{}: {e}", path.display(), at.line)
        })?;
        let file = path.strip_prefix(self.file_root).unwrap_or(path);
        let scope = Scope {
            file: file.to_string_lossy().into_owned(),
            lines: text.lines().map(|line| line.chars().collect()).collect(),
            children: children.to_owned(),
            module,
            cfg,
        };
        self.items(&ast.items, &scope)
    }

    fn items(&mut self, items: &[Item], scope: &Scope<'_>) -> Result<(), String> {
        for item in items {
            match item {
                Item::Mod(module) => self.module(module, scope)?,
                Item::Fn(item) if self.mode == Mode::ZomeFunctions => {
                    if has_attr(&item.attrs, "hdk_extern") {
                        self.push(
                            scope,
                            Found {
                                path: item.sig.ident.to_string(),
                                kind: SymbolKind::ZomeFunction,
                                attrs: &item.attrs,
                                name: item.sig.ident.span(),
                                start: start(&item.vis, item.sig.span()),
                                end: item.sig.span().end(),
                            },
                        );
                    }
                }
                _ if self.mode == Mode::ZomeFunctions => {}
                item => self.public_item(item, scope),
            }
        }
        Ok(())
    }

    fn module(&mut self, item: &syn::ItemMod, scope: &Scope<'_>) -> Result<(), String> {
        if cfg_of(&item.attrs).is_some_and(|cfg| is_test_only(&cfg)) {
            return Ok(());
        }
        let name = item.ident.to_string();
        let mut module = scope.module.to_vec();
        module.push(name.clone());
        let cfg = join_cfg(&scope.cfg, &item.attrs);
        let children = scope.children.join(&name);
        if let Some((_, items)) = &item.content {
            let inner = Scope {
                file: scope.file.clone(),
                lines: scope.lines.clone(),
                children,
                module: &module,
                cfg,
            };
            return self.items(items, &inner);
        }
        let candidates = [
            scope.children.join(format!("{name}.rs")),
            children.join("mod.rs"),
        ];
        match candidates.iter().find(|path| path.is_file()) {
            Some(path) => self.file(path, &children, &module, cfg),
            None => Err(format!("{}: no file for `mod {name}`", scope.file)),
        }
    }

    fn public_item(&mut self, item: &Item, scope: &Scope<'_>) {
        match item {
            Item::Fn(item) if is_pub(&item.vis) => {
                let (path, kind) = match proc_macro_name(&item.attrs) {
                    Some(name) => (
                        name.unwrap_or_else(|| item.sig.ident.to_string()),
                        SymbolKind::Macro,
                    ),
                    None => (item.sig.ident.to_string(), SymbolKind::Function),
                };
                self.push(
                    scope,
                    Found {
                        path,
                        kind,
                        attrs: &item.attrs,
                        name: item.sig.ident.span(),
                        start: start(&item.vis, item.sig.span()),
                        end: item.sig.span().end(),
                    },
                );
            }
            Item::Struct(item) if is_pub(&item.vis) => {
                let parent = item.ident.to_string();
                self.push(
                    scope,
                    Found {
                        path: parent.clone(),
                        kind: SymbolKind::Struct,
                        attrs: &item.attrs,
                        name: item.ident.span(),
                        start: item.vis.span().start(),
                        end: match &item.fields {
                            Fields::Unnamed(fields) => fields.span().end(),
                            _ => generics_end(&item.ident, &item.generics),
                        },
                    },
                );
                for field in item.fields.iter().filter(|field| is_pub(&field.vis)) {
                    if let Some(ident) = &field.ident {
                        self.push(
                            scope,
                            Found {
                                path: format!("{parent}::{ident}"),
                                kind: SymbolKind::Field,
                                attrs: &field.attrs,
                                name: ident.span(),
                                start: field.vis.span().start(),
                                end: field.ty.span().end(),
                            },
                        );
                    }
                }
            }
            Item::Enum(item) if is_pub(&item.vis) => {
                let parent = item.ident.to_string();
                self.push(
                    scope,
                    Found {
                        path: parent.clone(),
                        kind: SymbolKind::Enum,
                        attrs: &item.attrs,
                        name: item.ident.span(),
                        start: item.vis.span().start(),
                        end: generics_end(&item.ident, &item.generics),
                    },
                );
                for variant in &item.variants {
                    self.push(
                        scope,
                        Found {
                            path: format!("{parent}::{}", variant.ident),
                            kind: SymbolKind::Variant,
                            attrs: &variant.attrs,
                            name: variant.ident.span(),
                            start: variant.ident.span().start(),
                            end: variant.span().end(),
                        },
                    );
                }
            }
            Item::Trait(item) if is_pub(&item.vis) => {
                let parent = item.ident.to_string();
                self.push(
                    scope,
                    Found {
                        path: parent.clone(),
                        kind: SymbolKind::Trait,
                        attrs: &item.attrs,
                        name: item.ident.span(),
                        start: item.vis.span().start(),
                        end: item
                            .supertraits
                            .last()
                            .map(|bound| bound.span().end())
                            .unwrap_or_else(|| generics_end(&item.ident, &item.generics)),
                    },
                );
                for member in &item.items {
                    if let TraitItem::Fn(method) = member {
                        self.push(
                            scope,
                            Found {
                                path: format!("{parent}::{}", method.sig.ident),
                                kind: SymbolKind::Method,
                                attrs: &method.attrs,
                                name: method.sig.ident.span(),
                                start: method.sig.span().start(),
                                end: method.sig.span().end(),
                            },
                        );
                    }
                }
            }
            Item::Impl(item) if item.trait_.is_none() => {
                let syn::Type::Path(ty) = item.self_ty.as_ref() else {
                    return;
                };
                let Some(parent) = ty.path.segments.last().map(|s| s.ident.to_string()) else {
                    return;
                };
                for member in &item.items {
                    match member {
                        ImplItem::Fn(method) if is_pub(&method.vis) => self.push(
                            scope,
                            Found {
                                path: format!("{parent}::{}", method.sig.ident),
                                kind: SymbolKind::Method,
                                attrs: &method.attrs,
                                name: method.sig.ident.span(),
                                start: start(&method.vis, method.sig.span()),
                                end: method.sig.span().end(),
                            },
                        ),
                        ImplItem::Const(constant) if is_pub(&constant.vis) => self.push(
                            scope,
                            Found {
                                path: format!("{parent}::{}", constant.ident),
                                kind: SymbolKind::Constant,
                                attrs: &constant.attrs,
                                name: constant.ident.span(),
                                start: constant.vis.span().start(),
                                end: constant.ty.span().end(),
                            },
                        ),
                        _ => {}
                    }
                }
            }
            Item::Const(item) if is_pub(&item.vis) => self.push(
                scope,
                Found {
                    path: item.ident.to_string(),
                    kind: SymbolKind::Constant,
                    attrs: &item.attrs,
                    name: item.ident.span(),
                    start: item.vis.span().start(),
                    end: item.ty.span().end(),
                },
            ),
            Item::Static(item) if is_pub(&item.vis) => self.push(
                scope,
                Found {
                    path: item.ident.to_string(),
                    kind: SymbolKind::Constant,
                    attrs: &item.attrs,
                    name: item.ident.span(),
                    start: item.vis.span().start(),
                    end: item.ty.span().end(),
                },
            ),
            Item::Type(item) if is_pub(&item.vis) => self.push(
                scope,
                Found {
                    path: item.ident.to_string(),
                    kind: SymbolKind::TypeAlias,
                    attrs: &item.attrs,
                    name: item.ident.span(),
                    start: item.vis.span().start(),
                    end: item.ty.span().end(),
                },
            ),
            Item::Macro(item) if has_attr(&item.attrs, "macro_export") => {
                if let Some(ident) = &item.ident {
                    self.push(
                        scope,
                        Found {
                            path: ident.to_string(),
                            kind: SymbolKind::Macro,
                            attrs: &item.attrs,
                            name: ident.span(),
                            start: item.mac.path.span().start(),
                            end: ident.span().end(),
                        },
                    );
                }
            }
            _ => {}
        }
    }

    fn push(&mut self, scope: &Scope<'_>, found: Found<'_>) {
        let cfg = join_cfg(&scope.cfg, found.attrs);
        if cfg.as_deref().is_some_and(is_test_only) {
            return;
        }
        self.out.push(Symbol {
            path: found.path,
            kind: found.kind,
            source: self.source.to_owned(),
            module: scope.module.join("::"),
            file: scope.file.clone(),
            line: found.name.start().line as u32,
            signature: slice(&scope.lines, found.start, found.end),
            doc: doc_of(found.attrs),
            cfg,
        });
    }
}

/// Splits Markdown into one section per heading.
pub fn extract_guide(source: &str, file: &str, text: &str) -> Vec<GuideSection> {
    let mut sections: Vec<GuideSection> = Vec::new();
    let mut trail: Vec<(usize, String)> = Vec::new();
    let mut in_fence = false;
    for (index, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        let level = line.bytes().take_while(|b| *b == b'#').count();
        let is_heading = !in_fence && (1..=6).contains(&level) && line[level..].starts_with(' ');
        if is_heading {
            trail.retain(|(above, _)| *above < level);
            trail.push((level, line[level..].trim().replace('`', "")));
            let titles: Vec<&str> = trail.iter().map(|(_, title)| title.as_str()).collect();
            sections.push(GuideSection {
                heading: titles.join(" > "),
                source: source.to_owned(),
                file: file.to_owned(),
                line: index as u32 + 1,
                text: String::new(),
            });
        } else if let Some(section) = sections.last_mut() {
            section.text.push_str(line);
            section.text.push('\n');
        }
    }
    for section in &mut sections {
        section.text = section.text.trim().to_owned();
    }
    sections.retain(|section| !section.text.is_empty());
    sections
}

fn is_pub(vis: &Visibility) -> bool {
    matches!(vis, Visibility::Public(_))
}

/// Where an item starts, after its attributes.
fn start(vis: &Visibility, fallback: Span) -> LineColumn {
    match vis {
        Visibility::Inherited => fallback.start(),
        vis => vis.span().start(),
    }
}

fn generics_end(ident: &syn::Ident, generics: &syn::Generics) -> LineColumn {
    match &generics.gt_token {
        Some(gt) => gt.span().end(),
        None => ident.span().end(),
    }
}

/// The source between two positions, on one line.
fn slice(lines: &[Vec<char>], start: LineColumn, end: LineColumn) -> String {
    let mut text = String::new();
    for number in start.line..=end.line {
        let Some(line) = number.checked_sub(1).and_then(|i| lines.get(i)) else {
            break;
        };
        let from = if number == start.line {
            start.column
        } else {
            0
        };
        let to = if number == end.line {
            end.column
        } else {
            line.len()
        };
        let part: String = line[from.min(line.len())..to.min(line.len())]
            .iter()
            .collect();
        // A comment inside an item would swallow the lines joined after it.
        let part = part.split("//").next().unwrap_or_default().trim();
        if !part.is_empty() {
            text.push_str(part);
            text.push(' ');
        }
    }
    text.trim_end()
        .replace("( ", "(")
        .replace(", )", ")")
        .replace(",)", ")")
}

fn has_attr(attrs: &[Attribute], name: &str) -> bool {
    attrs
        .iter()
        .any(|a| a.path().segments.last().is_some_and(|s| s.ident == name))
}

/// `Some(None)` for a macro named after its function, `Some(Some(name))` for a
/// derive macro.
fn proc_macro_name(attrs: &[Attribute]) -> Option<Option<String>> {
    for attr in attrs {
        if attr.path().is_ident("proc_macro") || attr.path().is_ident("proc_macro_attribute") {
            return Some(None);
        }
        if attr.path().is_ident("proc_macro_derive") {
            if let Meta::List(list) = &attr.meta {
                let name = list.tokens.clone().into_iter().next()?;
                return Some(Some(name.to_string()));
            }
        }
    }
    None
}

fn doc_of(attrs: &[Attribute]) -> String {
    let mut doc = String::new();
    for attr in attrs.iter().filter(|a| a.path().is_ident("doc")) {
        if let Meta::NameValue(pair) = &attr.meta {
            if let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(text),
                ..
            }) = &pair.value
            {
                let text = text.value();
                doc.push_str(text.strip_prefix(' ').unwrap_or(&text));
                doc.push('\n');
            }
        }
    }
    doc.trim().to_owned()
}

fn cfg_of(attrs: &[Attribute]) -> Option<String> {
    let parts: Vec<String> = attrs
        .iter()
        .filter(|a| a.path().is_ident("cfg"))
        .filter_map(|a| match &a.meta {
            Meta::List(list) => Some(list.tokens.to_string().replace(" = ", "=")),
            _ => None,
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn join_cfg(outer: &Option<String>, attrs: &[Attribute]) -> Option<String> {
    match (outer, cfg_of(attrs)) {
        (Some(outer), Some(inner)) => Some(format!("{outer}, {inner}")),
        (outer, inner) => outer.clone().or(inner),
    }
}

fn is_test_only(cfg: &str) -> bool {
    cfg.split(", ").any(|part| part.trim() == "test")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract(files: &[(&str, &str)], mode: Mode) -> Vec<Symbol> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("hctk-extract-{}-{id}", std::process::id()));
        for (name, text) in files {
            let path = dir.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let symbols = extract_crate("demo", &dir, &dir, mode);
        std::fs::remove_dir_all(&dir).unwrap();
        symbols.unwrap()
    }

    #[test]
    fn reads_public_items_with_their_lines() {
        let lib =
            "pub mod a;\n#[cfg(test)]\nmod tests;\nfn private() {}\npub(crate) fn inner() {}\n";
        let a = r#"
/// A thing.
///
/// More.
#[derive(Clone)]
pub struct Thing<T> {
    /// The size.
    pub size: T,
    secret: u8,
}

impl<T> Thing<T> {
    /// Makes one.
    pub fn make(
        size: T, // why
        other: u8,
    ) -> Self { todo!() }
    fn hidden(&self) {}
}

#[cfg(feature = "extra")]
pub enum Choice { One(u8), Two }
"#;
        let symbols = extract(&[("src/lib.rs", lib), ("src/a.rs", a)], Mode::PublicApi);
        let paths: Vec<&str> = symbols.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "Thing",
                "Thing::size",
                "Thing::make",
                "Choice",
                "Choice::One",
                "Choice::Two"
            ]
        );
        assert_eq!(symbols[0].signature, "pub struct Thing<T>");
        assert_eq!(symbols[0].doc, "A thing.\n\nMore.");
        assert_eq!((symbols[0].file.as_str(), symbols[0].line), ("src/a.rs", 6));
        assert_eq!(symbols[0].module, "a");
        assert_eq!(symbols[1].signature, "pub size: T");
        assert_eq!(
            symbols[2].signature,
            "pub fn make(size: T, other: u8) -> Self"
        );
        assert_eq!(symbols[4].signature, "One(u8)");
        assert_eq!(symbols[4].cfg.as_deref(), None);
        assert_eq!(symbols[3].cfg.as_deref(), Some("feature=\"extra\""));
    }

    #[test]
    fn zome_mode_takes_only_externs() {
        let lib = "#[hdk_extern]\npub fn get_ledger(_: ()) -> ExternResult<Ledger> { x() }\npub fn helper() {}\n";
        let symbols = extract(&[("src/lib.rs", lib)], Mode::ZomeFunctions);
        assert_eq!(symbols.len(), 1);
        assert_eq!(symbols[0].path, "get_ledger");
        assert_eq!(symbols[0].kind, SymbolKind::ZomeFunction);
        assert_eq!(symbols[0].line, 2);
    }

    #[test]
    fn guide_headings_ignore_code_fences() {
        let text = "# Top\nintro\n## A `b`\n```sh\n# not a heading\n```\n## Empty\n### Deep\nx\n";
        let sections = extract_guide("s", "f.md", text);
        let headings: Vec<(&str, u32)> = sections
            .iter()
            .map(|s| (s.heading.as_str(), s.line))
            .collect();
        assert_eq!(
            headings,
            [("Top", 1), ("Top > A b", 3), ("Top > Empty > Deep", 8)]
        );
        assert!(sections[1].text.contains("# not a heading"));
    }
}
