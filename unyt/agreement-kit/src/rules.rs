//! The authoring rules, as checks. Each finding names the section of
//! `smart_agreement_rules.md` that it comes from.
//!
//! These are static checks. They find what can be seen without running the code: they
//! cannot prove that a script keeps every amount exact, only that it does not reach
//! for the usual ways of losing it. `agreements.run` and Unyt's own tests are the rest.

use crate::template::Template;
use hctk_unyt_types::schema;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The network would refuse it, or an amount could be wrong.
    Error,
    /// Allowed, but probably not what was meant.
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Finding {
    pub severity: Severity,
    /// Stable, for tests and for telling checks apart
    pub rule: &'static str,
    /// The heading in `smart_agreement_rules.md`
    pub section: &'static str,
    /// The file that it concerns
    pub file: String,
    pub message: String,
}

struct Findings(Vec<Finding>);

impl Findings {
    fn add(
        &mut self,
        severity: Severity,
        rule: &'static str,
        section: &'static str,
        file: &str,
        message: impl Into<String>,
    ) {
        self.0.push(Finding {
            severity,
            rule,
            section,
            file: file.to_owned(),
            message: message.into(),
        });
    }

    fn error(
        &mut self,
        rule: &'static str,
        section: &'static str,
        file: &str,
        m: impl Into<String>,
    ) {
        self.add(Severity::Error, rule, section, file, m);
    }

    fn warn(
        &mut self,
        rule: &'static str,
        section: &'static str,
        file: &str,
        m: impl Into<String>,
    ) {
        self.add(Severity::Warning, rule, section, file, m);
    }
}

const DEFINITION: &str = "agreement_definition_input.json";
const RUNTIME: &str = "runtime_input_signature.json";
const OUTPUT: &str = "output_signature.json";
const CODE: &str = "execution_code.rhai";
const OPTIONS: &str = "other_options.json";

const SPEND_WORDS: [&str; 5] = ["sender", "spender", "sender_agent", "withdrawer", "oracle"];
const RECEIVE_WORDS: [&str; 4] = ["receiver", "payee", "depositor", "receiver_agent"];

/// Everything that the rules can say about a template and its agreements.
pub fn check(template: &Template) -> Vec<Finding> {
    let mut found = Findings(Vec::new());

    for (file, schema_value, section) in [
        (RUNTIME, &template.runtime, "Runtime Input Schema"),
        (OUTPUT, &template.output, "Output Schema"),
    ] {
        // The engine's own check of what a schema may hold. The definition input is a form
        // for the app, which the engine never checks, so only its shape is checked below.
        if let Err(problem) = schema::is_valid_schema(schema_value) {
            found.error("schema.invalid", section, file, problem);
        }
    }

    let roles = roles(template, &mut found);
    let (consumed, inputs) = input_names(template, &mut found);
    options(template, &consumed, &mut found);
    let code = Code::new(&template.code);
    code.check(&consumed, &inputs, &mut found);

    let declared: BTreeSet<&str> = roles.iter().map(String::as_str).collect();
    if template.agreements.is_empty() {
        found.warn(
            "agreement.none",
            "Smart Agreement",
            "agreements/",
            "the template has no Smart Agreement, so its roles and input rules are not checked",
        );
    }
    for (file, agreement) in &template.agreements {
        let file = format!("agreements/{file}");
        agreement_checks(
            &file,
            agreement,
            &declared,
            &consumed.iter().chain(&inputs).cloned().collect(),
            code.locks,
            &mut found,
        );
    }
    found.0
}

/// The role ids, from `expected_roles`.
fn roles(template: &Template, found: &mut Findings) -> Vec<String> {
    const SECTION: &str = "expected_roles";
    let Some(items) = template
        .definition
        .pointer("/properties/expected_roles/items")
        .and_then(Value::as_array)
    else {
        found.error(
            "roles.missing",
            SECTION,
            DEFINITION,
            "`properties.expected_roles.items` must list each role, as an array",
        );
        return Vec::new();
    };
    let mut ids: Vec<String> = Vec::new();
    for item in items {
        let role = item.get("const");
        let id = role.and_then(|r| r.get("id")).and_then(Value::as_str);
        let kind = role.and_then(|r| r.get("parked_link_type"));
        let (Some(id), Some(kind)) = (id.filter(|id| !id.is_empty()), kind) else {
            found.error(
                "roles.shape",
                SECTION,
                DEFINITION,
                "each role is `{ \"const\": { \"id\": ..., \"parked_link_type\": ... } }`",
            );
            continue;
        };
        let spends = matches!(
            kind.as_str(),
            Some("ParkedSpendBalance" | "ParkedSpendCredit")
        );
        let data = kind.get("ParkedData").is_some_and(Value::is_boolean)
            && kind.as_object().is_some_and(|o| o.len() == 1);
        if !spends && !data {
            found.error(
                "roles.parked_link_type",
                SECTION,
                DEFINITION,
                format!("role `{id}`: `parked_link_type` is `ParkedSpendBalance`, `ParkedSpendCredit` or `{{ \"ParkedData\": <bool> }}`"),
            );
        }
        if ids.iter().any(|seen| seen == id) {
            found.error(
                "roles.duplicate",
                SECTION,
                DEFINITION,
                format!("role `{id}` is listed twice"),
            );
        }
        let words: &[&str] = if spends { &SPEND_WORDS } else { &[] };
        let listed = words
            .iter()
            .chain(&RECEIVE_WORDS)
            .any(|word| id.contains(word));
        if spends && !listed {
            found.warn(
                "roles.ui_list",
                "Role ids in the UI",
                DEFINITION,
                format!("role `{id}` holds none of the words that the app's lists look for, so it would not be offered"),
            );
        }
        ids.push(id.to_owned());
    }
    ids
}

/// The input names under `consumed_inputs` and under `inputs`.
fn input_names(template: &Template, found: &mut Findings) -> (Vec<String>, Vec<String>) {
    let names = |read: fn(&Value) -> Result<Vec<String>, String>| {
        read(&template.runtime).unwrap_or_default()
    };
    let (consumed, inputs) = (
        names(schema::get_keys_for_consumed_inputs),
        names(schema::get_keys_for_inputs),
    );
    let both = |name: &String| consumed.contains(name) && inputs.contains(name);
    for name in consumed.iter().filter(|name| both(name)) {
        found.error(
            "inputs.both",
            "Runtime Input Schema",
            RUNTIME,
            format!("`{name}` is under both `consumed_inputs` and `inputs`"),
        );
    }
    (consumed, inputs)
}

fn options(template: &Template, consumed: &[String], found: &mut Findings) {
    const SECTION: &str = "Other Options";
    let Some(options) = &template.options else {
        found.error("options.missing", SECTION, OPTIONS, "the file is missing");
        return;
    };
    let flag = |name: &str| options.get(name).and_then(Value::as_bool);
    for name in ["one_time_run", "aggregate_execution"] {
        if flag(name).is_none() {
            found.error(
                "options.flag",
                SECTION,
                OPTIONS,
                format!("`{name}` must be true or false"),
            );
        }
    }
    // In an aggregate template, every input a role provides is a list.
    if flag("aggregate_execution") == Some(true) {
        for name in consumed {
            let path = vec!["consumed_inputs", name.as_str()];
            if let Err(problem) = schema::check_if_type_array_for_sub_key(&template.runtime, path) {
                found.error(
                    "inputs.aggregate_array",
                    "Runtime Input Schema",
                    RUNTIME,
                    format!("`{name}`: {problem}"),
                );
            }
        }
    }
}

fn agreement_checks(
    file: &str,
    agreement: &Value,
    declared: &BTreeSet<&str>,
    inputs: &BTreeSet<String>,
    locks: bool,
    found: &mut Findings,
) {
    // Roles.
    let mut used = BTreeSet::new();
    for role in agreement
        .get("roles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = role.get("ct_role_id").and_then(Value::as_str).unwrap_or("");
        if !declared.contains(id) {
            found.error(
                "roles.undeclared",
                "Roles",
                file,
                format!("role `{id}` is not in the template's `expected_roles`"),
            );
        }
        used.insert(id.to_owned());
        let qualification = role.get("qualification");
        let valid = match qualification {
            Some(Value::Object(map)) if map.len() == 1 => match map.iter().next() {
                Some((key, Value::Null)) => key == "Any",
                Some((key, Value::Array(agents))) => {
                    key == "Authorized" && agents.iter().all(Value::is_string)
                }
                _ => false,
            },
            _ => false,
        };
        if !valid {
            found.error(
                "roles.qualification",
                "Roles",
                file,
                format!("role `{id}`: `qualification` is `{{ \"Any\": null }}` or `{{ \"Authorized\": [<agent>, ...] }}`, always an array"),
            );
        }
    }
    for id in declared.iter().filter(|id| !used.contains(**id)) {
        found.warn(
            "roles.unfilled",
            "Roles",
            file,
            format!("`expected_roles` lists `{id}`, and this agreement gives it no qualification"),
        );
    }

    // Input rules.
    let rules: Vec<&Value> = agreement
        .get("input_rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .collect();
    let named: BTreeSet<&str> = rules
        .iter()
        .filter_map(|rule| rule.get("name").and_then(Value::as_str))
        .collect();
    for input in inputs
        .iter()
        .filter(|input| !named.contains(input.as_str()))
    {
        found.error(
            "rules.missing",
            "Input Rules",
            file,
            format!("Input rule not found in rules for {input}"),
        );
    }
    for name in named.iter().filter(|name| !inputs.contains(**name)) {
        found.warn(
            "rules.unknown_input",
            "Input Rules",
            file,
            format!("a rule names `{name}`, which the runtime input schema does not list"),
        );
    }
    for rule in rules {
        if let Some(role) = rule
            .pointer("/instruction/ProvidedBy")
            .and_then(Value::as_str)
        {
            if !declared.contains(role) {
                found.error(
                    "roles.undeclared",
                    "Input Rules",
                    file,
                    format!(
                        "an input rule is provided by `{role}`, which is not in `expected_roles`"
                    ),
                );
            }
        }
    }

    // Executor.
    let executor = agreement.get("executor_rules").and_then(Value::as_object);
    let any = executor.is_some_and(|e| e.len() == 1 && e.get("Any") == Some(&Value::Null));
    let authorised = executor
        .is_some_and(|e| e.len() == 1 && e.get("AuthorizedExecutor").is_some_and(Value::is_string));
    if !any && !authorised {
        found.error(
            "executor.shape",
            "Execution Rules",
            file,
            "`executor_rules` is `{ \"Any\": null }` or `{ \"AuthorizedExecutor\": <agent> }`",
        );
    }
    if locks && any {
        found.error(
            "executor.lock_needs_authorised",
            "Locking funds",
            file,
            "the code returns `locked`, so the agreement must use `AuthorizedExecutor`",
        );
    }
}

/// The execution code, read without running it.
struct Code {
    /// Comments blanked, strings kept.
    with_strings: String,
    /// Comments and strings blanked.
    bare: String,
    /// Whether it returns `locked`.
    locks: bool,
}

impl Code {
    fn new(source: &str) -> Self {
        let with_strings = blank(source, false);
        let bare = blank(source, true);
        Self {
            locks: with_strings.contains("\"locked\"") || sets_locked(&bare),
            bare,
            with_strings,
        }
    }

    fn check(&self, consumed: &[String], inputs: &[String], found: &mut Findings) {
        const SECTION: &str = "Rules for the Output";
        let bare = without_sign_tests(&self.bare);
        for word in ["to_num", "parse_float", "to_float", "to_decimal"] {
            if words(&bare).any(|(w, _)| w == word) {
                found.error(
                    "amounts.float",
                    SECTION,
                    CODE,
                    format!("`{word}` turns an amount into a float, which loses precision and fails peer validation; use `add_fuel`, `sub_fuel` and `is_greater_than_eq`. Only a comparison with zero is safe"),
                );
            }
        }
        if has_float_literal(&bare) {
            found.error(
                "amounts.float",
                SECTION,
                CODE,
                "the code holds a float literal; write an amount as a string, such as \"0.5\"",
            );
        }
        if !self.with_strings.contains("output") {
            found.warn(
                "output.missing",
                SECTION,
                CODE,
                "the code never mentions `output`, which the result is returned under",
            );
        }
        // Inputs that the code reads and the schema does not list.
        for (map, name) in reads(&self.bare) {
            let known = if map == "consumed_inputs" {
                consumed
            } else {
                inputs
            };
            if !known.contains(&name) {
                found.error(
                    "inputs.undeclared",
                    "Runtime Input Schema",
                    CODE,
                    format!("the code reads `{map}.{name}`, which the runtime input schema does not list"),
                );
            }
        }
    }
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Each identifier and where it starts.
fn words(text: &str) -> impl Iterator<Item = (&str, usize)> {
    let bytes = text.as_bytes();
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < bytes.len() && !is_word(bytes[at]) {
            at += 1;
        }
        if at >= bytes.len() {
            return None;
        }
        let start = at;
        while at < bytes.len() && is_word(bytes[at]) {
            at += 1;
        }
        Some((&text[start..at], start))
    })
}

/// `consumed_inputs.name` and `inputs.name`.
fn reads(bare: &str) -> Vec<(&'static str, String)> {
    let bytes = bare.as_bytes();
    let mut found = Vec::new();
    for (word, start) in words(bare) {
        let map = match word {
            "consumed_inputs" => "consumed_inputs",
            "inputs" => "inputs",
            _ => continue,
        };
        // Not `x.inputs`, which is some other value's field.
        if bare[..start].trim_end().ends_with('.') {
            continue;
        }
        let mut at = start + word.len();
        let skip = |at: &mut usize| {
            while *at < bytes.len() && bytes[*at].is_ascii_whitespace() {
                *at += 1;
            }
        };
        skip(&mut at);
        if bytes.get(at) != Some(&b'.') {
            continue;
        }
        at += 1;
        skip(&mut at);
        let name_start = at;
        while at < bytes.len() && is_word(bytes[at]) {
            at += 1;
        }
        if at > name_start {
            found.push((map, bare[name_start..at].to_owned()));
        }
    }
    found
}

/// Whether the code sets `locked` without quoting it: `output.locked = x`, or
/// `#{ locked: x }`.
fn sets_locked(bare: &str) -> bool {
    words(bare).any(|(word, start)| {
        let after = bare[start + word.len()..].trim_start();
        let field = bare[..start].trim_end().ends_with('.');
        let assigned = after.starts_with('=') && !after.starts_with("==");
        word == "locked" && ((field && assigned) || (!field && after.starts_with(':')))
    })
}

/// Blanks each `to_num(x)` that is only compared with zero, and that zero. The sign of an
/// amount survives the change to a float, and Unyt's own templates branch on it. What is
/// inside the brackets stays, so a float in there is still found.
fn without_sign_tests(bare: &str) -> String {
    let mut out = bare.to_owned();
    for (word, start) in words(bare) {
        if word != "to_num" {
            continue;
        }
        let before = bare[..start].trim_end();
        let alone = ["if", "while", "return", "&&", "||", "(", "!", "{", ";", ","]
            .iter()
            .any(|token| before.ends_with(token));
        let Some(zero) = compared_zero(bare, start + word.len()).filter(|_| alone) else {
            continue;
        };
        for range in [start..start + word.len(), zero] {
            let blanks = " ".repeat(range.len());
            out.replace_range(range, &blanks);
        }
    }
    out
}

/// Where the zero is in `(x) > 0.0`, if that is all that the number is used for.
fn compared_zero(bare: &str, open: usize) -> Option<std::ops::Range<usize>> {
    let mut depth = 0_i32;
    let close = bare[open..].char_indices().find_map(|(at, c)| {
        depth += i32::from(c == '(') - i32::from(c == ')');
        (depth == 0).then_some((open + at, c))
    });
    let (close, ')') = close? else {
        return None;
    };
    let rest = bare[close + 1..].trim_start();
    let operators = [">=", "<=", "==", "!=", ">", "<"];
    let number = operators.iter().find_map(|o| rest.strip_prefix(o))?;
    let number = number.trim_start();
    let start = bare.len() - number.len();
    let end = number
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
        .unwrap_or(number.len());
    let zero = number[..end].chars().all(|c| c == '0' || c == '.') && number.starts_with('0');
    let after = number[end..].trim_start();
    let used = after.starts_with(['+', '-', '*', '/', '%']);
    (zero && !used).then_some(start..start + end)
}

fn has_float_literal(bare: &str) -> bool {
    let bytes = bare.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let starts = bytes[at].is_ascii_digit()
            && (at == 0 || !(is_word(bytes[at - 1]) || bytes[at - 1] == b'.'));
        if !starts {
            at += 1;
            continue;
        }
        while at < bytes.len() && (bytes[at].is_ascii_digit() || bytes[at] == b'_') {
            at += 1;
        }
        let next = bytes.get(at).copied();
        let after = bytes.get(at + 1).copied();
        match (next, after) {
            (Some(b'.'), Some(d)) if d.is_ascii_digit() => return true,
            (Some(b'e' | b'E'), Some(d)) if d.is_ascii_digit() || d == b'-' || d == b'+' => {
                return true
            }
            _ => {}
        }
    }
    false
}

/// Replaces comments with spaces, and strings too if `strings`. Keeps the length, so
/// that positions still line up.
fn blank(source: &str, strings: bool) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut at = 0;
    let space = |c: char| if c == '\n' { '\n' } else { ' ' };
    while at < chars.len() {
        let c = chars[at];
        let next = chars.get(at + 1).copied();
        match (c, next) {
            ('/', Some('/')) => {
                while at < chars.len() && chars[at] != '\n' {
                    out.push(' ');
                    at += 1;
                }
            }
            ('/', Some('*')) => {
                // Block comments nest in Rhai.
                let mut depth = 0;
                while at < chars.len() {
                    match (chars[at], chars.get(at + 1)) {
                        ('/', Some('*')) => {
                            depth += 1;
                            out.push_str("  ");
                            at += 2;
                        }
                        ('*', Some('/')) => {
                            depth -= 1;
                            out.push_str("  ");
                            at += 2;
                            if depth == 0 {
                                break;
                            }
                        }
                        (c, _) => {
                            out.push(space(c));
                            at += 1;
                        }
                    }
                }
            }
            ('"' | '`' | '\'', _) => {
                let quote = c;
                out.push(if strings { ' ' } else { c });
                at += 1;
                while at < chars.len() && chars[at] != quote {
                    // A backslash in a string, but not in a raw one.
                    if chars[at] == '\\' && quote != '`' && at + 1 < chars.len() {
                        out.push(if strings { ' ' } else { '\\' });
                        at += 1;
                    }
                    out.push(if strings { space(chars[at]) } else { chars[at] });
                    at += 1;
                }
                if at < chars.len() {
                    out.push(if strings { ' ' } else { quote });
                    at += 1;
                }
            }
            _ => {
                out.push(c);
                at += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
