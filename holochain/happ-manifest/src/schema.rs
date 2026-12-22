//! The manifest's types: a JSON Schema subset, and `hc:` types for what JSON lacks.

use crate::wire::Wire;
use base64::prelude::{Engine, BASE64_STANDARD};
use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use holo_hash::{hash_type, HoloHash, PrimitiveHashType};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Number, Value};
use std::collections::BTreeMap;

/// The largest whole number that every JSON reader keeps exactly.
const SAFE: i128 = (1 << 53) - 1;
/// Far above any real manifest. `$ref` values are copied in where they are used, so a
/// few lines could otherwise fill the memory.
const MAX_NODES: usize = 10_000;

/// A type as the manifest writes it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
pub(crate) struct RawSchema {
    #[serde(rename = "$ref", skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<Names>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default: Option<Value>,
    #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
    choices: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    minimum: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    maximum: Option<Number>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_items: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_items: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<Box<RawSchema>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    properties: Option<BTreeMap<String, RawSchema>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    required: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    additional_properties: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "expected a type name, or a list of one name and \"null\""
)]
enum Names {
    One(String),
    Many(Vec<String>),
}

/// A type with every `$ref` resolved.
#[derive(Clone, Debug)]
pub(crate) struct Schema {
    kind: Kind,
    nullable: bool,
    description: Option<String>,
    default: Option<Value>,
}

#[derive(Clone, Debug)]
enum Kind {
    Null,
    Boolean,
    Integer(Range<i128>),
    Number(Range<f64>),
    Text {
        length: Range<usize>,
        choices: Option<Vec<String>>,
    },
    List {
        items: Box<Schema>,
        length: Range<usize>,
    },
    Object {
        properties: BTreeMap<String, Schema>,
        required: Vec<String>,
        /// Whether output may have fields that the manifest does not name.
        open: bool,
    },
    Hash {
        hash: Hash,
        /// Sent as text and not as bytes.
        text: bool,
    },
    Timestamp,
    Int64,
    Uint64,
    Bytes,
    Decimal,
}

#[derive(Clone, Copy, Debug)]
struct Range<T> {
    from: Option<T>,
    to: Option<T>,
}

impl<T: PartialOrd + Copy + std::fmt::Display> Range<T> {
    fn check(&self, value: T, at: &str, what: &str) -> Result<(), String> {
        match (self.from, self.to) {
            (Some(from), _) if value < from => Err(format!("{at}: {what} must be at least {from}")),
            (_, Some(to)) if value > to => Err(format!("{at}: {what} must be at most {to}")),
            _ => Ok(()),
        }
    }

    fn is_empty(&self) -> bool {
        matches!((self.from, self.to), (Some(from), Some(to)) if from > to)
    }
}

#[derive(Clone, Copy, Debug)]
enum Hash {
    Action,
    Entry,
    Agent,
    Dna,
}

impl Hash {
    const ALL: [(&'static str, Self); 4] = [
        ("hc:action_hash", Self::Action),
        ("hc:entry_hash", Self::Entry),
        ("hc:agent_key", Self::Agent),
        ("hc:dna_hash", Self::Dna),
    ];

    fn prefix(self) -> &'static str {
        match self {
            Self::Action => "uhCkk",
            Self::Entry => "uhCEk",
            Self::Agent => "uhCAk",
            Self::Dna => "uhC0k",
        }
    }

    /// The 39 bytes of a hash in text form, if its type and checksum are right.
    fn read(self, text: &str) -> Option<Vec<u8>> {
        fn bytes<T: PrimitiveHashType>(text: &str) -> Option<Vec<u8>> {
            let hash = HoloHash::<T>::try_from(text).ok()?;
            // One hash has one text.
            (hash.to_string() == text).then(|| hash.get_raw_39().to_vec())
        }
        match self {
            Self::Action => bytes::<hash_type::Action>(text),
            Self::Entry => bytes::<hash_type::Entry>(text),
            Self::Agent => bytes::<hash_type::Agent>(text),
            Self::Dna => bytes::<hash_type::Dna>(text),
        }
    }

    fn write(self, raw: &[u8]) -> Option<String> {
        fn text<T: PrimitiveHashType>(raw: &[u8]) -> Option<String> {
            let hash = HoloHash::<T>::try_from_raw_39(raw.to_vec()).ok()?;
            Some(hash.to_string())
        }
        let text = match self {
            Self::Action => text::<hash_type::Action>(raw),
            Self::Entry => text::<hash_type::Entry>(raw),
            Self::Agent => text::<hash_type::Agent>(raw),
            Self::Dna => text::<hash_type::Dna>(raw),
        }?;
        // The constructor does not verify the checksum, and reading the text does.
        self.read(&text).map(|_| text)
    }
}

/// Whether a text is a DNA hash with a valid checksum.
pub(crate) fn is_dna_hash(text: &str) -> bool {
    Hash::Dna.read(text).is_some()
}

/// Resolves types, and gathers every problem instead of stopping at the first.
pub(crate) struct Compiler<'a> {
    schemas: &'a BTreeMap<String, RawSchema>,
    pub(crate) problems: Vec<String>,
    open: Vec<String>,
    nodes: usize,
}

impl<'a> Compiler<'a> {
    pub(crate) fn new(schemas: &'a BTreeMap<String, RawSchema>) -> Self {
        Self {
            schemas,
            problems: Vec::new(),
            open: Vec::new(),
            nodes: 0,
        }
    }

    fn problem(&mut self, at: &str, text: impl std::fmt::Display) -> Option<Schema> {
        self.problems.push(format!("{at}: {text}"));
        None
    }

    pub(crate) fn compile(&mut self, raw: &RawSchema, at: &str) -> Option<Schema> {
        self.nodes += 1;
        if self.nodes > MAX_NODES {
            // Once is enough.
            if self.nodes == MAX_NODES + 1 {
                self.problem(at, "the types are too large with every $ref filled in");
            }
            return None;
        }
        if let Some(name) = &raw.reference {
            return self.follow(raw, name, at);
        }
        let (name, nullable) = match &raw.kind {
            Some(Names::One(name)) => (name.as_str(), false),
            Some(Names::Many(names)) => match names.as_slice() {
                [name, null] | [null, name] if null == "null" && name != "null" => {
                    (name.as_str(), true)
                }
                _ => return self.problem(at, "a list of types must be one type and \"null\""),
            },
            None => {
                return self.problem(at, "needs a `type` or a `$ref` (write \"null\" in quotes)")
            }
        };
        let kind = self.kind(raw, name, at)?;
        let mut schema = Schema {
            kind,
            nullable,
            description: raw.description.clone(),
            default: None,
        };
        if let Some(default) = &raw.default {
            match schema.encode(default, at) {
                Ok((value, _)) => schema.default = Some(value),
                Err(error) => return self.problem(at, format!("bad default: {error}")),
            }
        }
        Some(schema)
    }

    fn follow(&mut self, raw: &RawSchema, name: &str, at: &str) -> Option<Schema> {
        let alone = RawSchema {
            reference: raw.reference.clone(),
            description: raw.description.clone(),
            ..RawSchema::default()
        };
        if json!(alone) != json!(raw) {
            return self.problem(at, "only `description` may stand beside a `$ref`");
        }
        let schemas = self.schemas;
        let Some(target) = schemas.get(name) else {
            return self.problem(at, format!("there is no schema named `{name}`"));
        };
        if self.open.iter().any(|open| open == name) {
            return self.problem(at, format!("schema `{name}` contains itself"));
        }
        self.open.push(name.to_owned());
        let found = self.compile(target, at);
        self.open.pop();
        let mut schema = found?;
        if raw.description.is_some() {
            schema.description.clone_from(&raw.description);
        }
        Some(schema)
    }

    fn kind(&mut self, raw: &RawSchema, name: &str, at: &str) -> Option<Kind> {
        let kind = match name {
            "null" => Kind::Null,
            "boolean" => Kind::Boolean,
            "integer" => Kind::Integer(self.bounds(raw, at, whole)?),
            "number" => Kind::Number(self.bounds(raw, at, |n| n.as_f64())?),
            "string" => Kind::Text {
                length: Range {
                    from: raw.min_length,
                    to: raw.max_length,
                },
                choices: raw.choices.clone(),
            },
            "array" => {
                let Some(items) = &raw.items else {
                    self.problem(at, "an array needs `items`");
                    return None;
                };
                Kind::List {
                    items: Box::new(self.compile(items, &format!("{at}[]"))?),
                    length: Range {
                        from: raw.min_items,
                        to: raw.max_items,
                    },
                }
            }
            "object" => self.object(raw, at)?,
            "hc:timestamp" => Kind::Timestamp,
            "hc:int64" => Kind::Int64,
            "hc:uint64" => Kind::Uint64,
            "hc:bytes" => Kind::Bytes,
            "hc:decimal" => Kind::Decimal,
            _ => {
                let binary = name.strip_suffix("_b64").unwrap_or(name);
                let found = Hash::ALL.into_iter().find(|(known, _)| *known == binary);
                let Some((_, hash)) = found else {
                    self.problem(at, format!("unknown type `{name}`"));
                    return None;
                };
                Kind::Hash {
                    hash,
                    text: binary != name,
                }
            }
        };
        self.check_keywords(raw, name, at);
        let empty = match &kind {
            Kind::Integer(range) => range.is_empty(),
            Kind::Number(range) => range.is_empty(),
            Kind::Text { length, choices } => {
                length.is_empty() || choices.as_ref().is_some_and(Vec::is_empty)
            }
            Kind::List { length, .. } => length.is_empty(),
            _ => false,
        };
        if empty {
            self.problem(at, "no value can satisfy these limits");
            return None;
        }
        Some(kind)
    }

    /// A limit that would be ignored is a mistake that nobody would notice.
    fn check_keywords(&mut self, raw: &RawSchema, name: &str, at: &str) {
        let used = [
            ("enum", raw.choices.is_some(), "string"),
            ("minimum", raw.minimum.is_some(), "integer number"),
            ("maximum", raw.maximum.is_some(), "integer number"),
            ("minLength", raw.min_length.is_some(), "string"),
            ("maxLength", raw.max_length.is_some(), "string"),
            ("minItems", raw.min_items.is_some(), "array"),
            ("maxItems", raw.max_items.is_some(), "array"),
            ("items", raw.items.is_some(), "array"),
            ("properties", raw.properties.is_some(), "object"),
            ("required", raw.required.is_some(), "object"),
            (
                "additionalProperties",
                raw.additional_properties.is_some(),
                "object",
            ),
        ];
        for (keyword, present, types) in used {
            if present && !types.split(' ').any(|t| t == name) {
                self.problem(at, format!("`{keyword}` does not apply to `{name}`"));
            }
        }
    }

    fn bounds<T>(
        &mut self,
        raw: &RawSchema,
        at: &str,
        read: impl Fn(&Number) -> Option<T>,
    ) -> Option<Range<T>> {
        let mut limit = |number: &Option<Number>| match number {
            None => Some(None),
            Some(number) => {
                let value = read(number);
                if value.is_none() {
                    self.problem(at, format!("{number} is not a usable limit"));
                }
                value.map(Some)
            }
        };
        let (from, to) = (limit(&raw.minimum), limit(&raw.maximum));
        Some(Range {
            from: from?,
            to: to?,
        })
    }

    fn object(&mut self, raw: &RawSchema, at: &str) -> Option<Kind> {
        let mut properties = BTreeMap::new();
        let mut complete = true;
        for (name, raw) in raw.properties.iter().flatten() {
            let at = format!("{at}.{name}");
            // The command line makes a flag of each name.
            let plain = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !plain {
                self.problem(&at, "a property name is letters, digits and `_`");
                complete = false;
                continue;
            }
            match self.compile(raw, &at) {
                Some(schema) => drop(properties.insert(name.clone(), schema)),
                None => complete = false,
            }
        }
        let required = raw.required.clone().unwrap_or_default();
        for (place, name) in required.iter().enumerate() {
            if !raw.properties.iter().any(|known| known.contains_key(name)) {
                self.problem(at, format!("`{name}` is required, but is not a property"));
                complete = false;
            }
            if required[..place].contains(name) {
                self.problem(at, format!("`{name}` is required twice"));
                complete = false;
            }
        }
        complete.then_some(Kind::Object {
            properties,
            required,
            open: raw.additional_properties != Some(false),
        })
    }
}

fn whole(number: &Number) -> Option<i128> {
    let value = number.as_i64().map(i128::from);
    let value = value.or_else(|| number.as_u64().map(i128::from))?;
    (-SAFE..=SAFE).contains(&value).then_some(value)
}

impl Schema {
    /// An input with no fields.
    pub(crate) fn empty() -> Self {
        Self {
            kind: Kind::Object {
                properties: BTreeMap::new(),
                required: Vec::new(),
                open: false,
            },
            nullable: false,
            description: None,
            default: None,
        }
    }

    /// The names of an object's properties, and whether each always has a value.
    /// `None` for any other type.
    pub(crate) fn fields(&self) -> Option<Vec<(&str, bool)>> {
        let Kind::Object {
            properties,
            required,
            ..
        } = &self.kind
        else {
            return None;
        };
        if self.nullable {
            return None;
        }
        let fields = properties.iter().map(|(name, schema)| {
            let always = required.contains(name) || schema.default.is_some();
            (name.as_str(), always)
        });
        Some(fields.collect())
    }

    /// Checks an input, fills in its defaults, and gives its MessagePack form.
    pub(crate) fn encode(&self, value: &Value, at: &str) -> Result<(Value, Wire), String> {
        if value.is_null() && (self.nullable || matches!(self.kind, Kind::Null)) {
            return Ok((Value::Null, Wire::Nil));
        }
        let wrong = || format!("{at}: expected {}", self.expected());
        let text = || value.as_str().ok_or_else(wrong);
        let same = |wire| Ok((value.clone(), wire));
        match &self.kind {
            Kind::Null => Err(wrong()),
            Kind::Boolean => same(Wire::Bool(value.as_bool().ok_or_else(wrong)?)),
            Kind::Integer(range) => {
                let number = value.as_number().filter(|n| !n.is_f64());
                let number = whole(number.ok_or_else(wrong)?).ok_or_else(|| {
                    format!("{at}: too large for a JSON number. The manifest needs hc:int64")
                })?;
                range.check(number, at, "the value")?;
                same(Wire::int(number as i64))
            }
            Kind::Number(range) => {
                let number = value.as_f64().ok_or_else(wrong)?;
                range.check(number, at, "the value")?;
                same(Wire::Float(number))
            }
            Kind::Text { length, choices } => {
                let text = text()?;
                check_text(text, length, choices.as_deref(), at)?;
                same(Wire::Text(text.to_owned()))
            }
            Kind::List { items, length } => {
                let values = value.as_array().ok_or_else(wrong)?;
                length.check(values.len(), at, "the number of items")?;
                let encoded = values
                    .iter()
                    .enumerate()
                    .map(|(i, value)| items.encode(value, &format!("{at}[{i}]")));
                let (values, wires) = encoded.collect::<Result<(Vec<_>, Vec<_>), _>>()?;
                Ok((Value::Array(values), Wire::List(wires)))
            }
            Kind::Object {
                properties,
                required,
                ..
            } => {
                let given = value.as_object().ok_or_else(wrong)?;
                if let Some(name) = given.keys().find(|name| !properties.contains_key(*name)) {
                    return Err(format!("{at}: there is no field `{name}`"));
                }
                let (mut values, mut wires) = (Map::new(), BTreeMap::new());
                for (name, schema) in properties {
                    let Some(value) = given.get(name).or(schema.default.as_ref()) else {
                        if required.contains(name) {
                            return Err(format!("{at}: `{name}` is missing"));
                        }
                        continue;
                    };
                    let (value, wire) = schema.encode(value, &format!("{at}.{name}"))?;
                    values.insert(name.clone(), value);
                    wires.insert(name.clone(), wire);
                }
                Ok((Value::Object(values), Wire::object(wires)))
            }
            Kind::Hash {
                hash,
                text: as_text,
            } => {
                let text = text()?;
                let bytes = hash.read(text).ok_or_else(wrong)?;
                same(match as_text {
                    true => Wire::Text(text.to_owned()),
                    false => Wire::Bytes(bytes),
                })
            }
            Kind::Timestamp => {
                let time = DateTime::parse_from_rfc3339(text()?).map_err(|_| wrong())?;
                let nanos = time.timestamp_subsec_nanos();
                if nanos % 1000 != 0 || nanos >= 1_000_000_000 {
                    return Err(format!("{at}: a time has whole microseconds at most"));
                }
                let micros = time.timestamp_micros();
                let shown = time_text(micros).ok_or_else(wrong)?;
                Ok((shown.into(), Wire::int(micros)))
            }
            Kind::Int64 => same(Wire::int(exact(text()?).ok_or_else(wrong)?)),
            Kind::Uint64 => same(Wire::Unsigned(exact(text()?).ok_or_else(wrong)?)),
            Kind::Bytes => {
                let bytes = BASE64_STANDARD.decode(text()?).map_err(|_| wrong())?;
                same(Wire::Bytes(bytes))
            }
            Kind::Decimal => {
                let text = text()?;
                if !is_decimal(text) {
                    return Err(wrong());
                }
                same(Wire::Text(text.to_owned()))
            }
        }
    }

    /// Reads what a zome function returned. Anything but the declared type is an error,
    /// and a field that the manifest does not name is left out.
    pub(crate) fn decode(&self, wire: &Wire, at: &str) -> Result<Value, String> {
        if self.nullable && *wire == Wire::Nil {
            return Ok(Value::Null);
        }
        let wrong = || format!("{at}: expected {}, found {}", self.expected(), wire.kind());
        Ok(match (&self.kind, wire) {
            (Kind::Null, Wire::Nil) => Value::Null,
            (Kind::Boolean, Wire::Bool(value)) => (*value).into(),
            (Kind::Integer(range), Wire::Unsigned(_) | Wire::Negative(_)) => {
                let value = match wire {
                    Wire::Unsigned(value) => i128::from(*value),
                    Wire::Negative(value) => i128::from(*value),
                    _ => return Err(wrong()),
                };
                if !(-SAFE..=SAFE).contains(&value) {
                    return Err(format!(
                        "{at}: too large for a JSON number. The manifest needs hc:int64 or hc:uint64"
                    ));
                }
                range.check(value, at, "the value")?;
                (value as i64).into()
            }
            (Kind::Number(range), Wire::Float(value)) => {
                range.check(*value, at, "the value")?;
                Number::from_f64(*value)
                    .map(Value::Number)
                    .ok_or_else(|| format!("{at}: JSON has no form for {value}"))?
            }
            (Kind::Text { length, choices }, Wire::Text(text)) => {
                check_text(text, length, choices.as_deref(), at)?;
                text.as_str().into()
            }
            (Kind::List { items, length }, Wire::List(found)) => {
                length.check(found.len(), at, "the number of items")?;
                let found = found.iter().enumerate();
                found
                    .map(|(i, wire)| items.decode(wire, &format!("{at}[{i}]")))
                    .collect::<Result<_, _>>()?
            }
            (
                Kind::Object {
                    properties,
                    required,
                    open,
                },
                Wire::Map(entries),
            ) => {
                let mut fields = Map::new();
                for (key, wire) in entries {
                    let known = match key {
                        Wire::Text(name) => properties.get_key_value(name),
                        _ => None,
                    };
                    let Some((name, schema)) = known else {
                        if *open {
                            continue;
                        }
                        return Err(format!("{at}: has a field that the manifest does not name"));
                    };
                    // Rust writes an absent `Option` as nil.
                    if *wire == Wire::Nil && !schema.accepts_nil() && !required.contains(name) {
                        continue;
                    }
                    let value = schema.decode(wire, &format!("{at}.{name}"))?;
                    if fields.insert(name.clone(), value).is_some() {
                        return Err(format!("{at}: has `{name}` twice"));
                    }
                }
                if let Some(name) = required.iter().find(|name| !fields.contains_key(*name)) {
                    return Err(format!("{at}: `{name}` is missing"));
                }
                Value::Object(fields)
            }
            (Kind::Hash { hash, text: false }, Wire::Bytes(raw)) => {
                hash.write(raw).ok_or_else(wrong)?.into()
            }
            (Kind::Hash { hash, text: true }, Wire::Text(text)) => {
                hash.read(text).ok_or_else(wrong)?;
                text.as_str().into()
            }
            (Kind::Timestamp, Wire::Unsigned(_) | Wire::Negative(_)) => {
                let micros = match wire {
                    Wire::Unsigned(value) => i64::try_from(*value).ok(),
                    Wire::Negative(value) => Some(*value),
                    _ => None,
                };
                let shown = micros.and_then(time_text);
                shown
                    .ok_or_else(|| format!("{at}: RFC 3339 has no form for this time"))?
                    .into()
            }
            (Kind::Int64, Wire::Negative(value)) => value.to_string().into(),
            (Kind::Int64, Wire::Unsigned(value)) if i64::try_from(*value).is_ok() => {
                value.to_string().into()
            }
            (Kind::Uint64, Wire::Unsigned(value)) => value.to_string().into(),
            (Kind::Bytes, Wire::Bytes(value)) => BASE64_STANDARD.encode(value).into(),
            (Kind::Decimal, Wire::Text(text)) if is_decimal(text) => text.as_str().into(),
            _ => return Err(wrong()),
        })
    }

    fn accepts_nil(&self) -> bool {
        self.nullable || matches!(self.kind, Kind::Null)
    }

    fn expected(&self) -> String {
        let kind = match &self.kind {
            Kind::Null => "null",
            Kind::Boolean => "a boolean",
            Kind::Integer(_) => "a whole number",
            Kind::Number(_) => "a number",
            Kind::Text { .. } => "text",
            Kind::List { .. } => "an array",
            Kind::Object { .. } => "an object",
            Kind::Hash { hash, text } => {
                let (name, _) = Hash::ALL[*hash as usize];
                let suffix = if *text { "_b64" } else { "" };
                let prefix = hash.prefix();
                return format!("{name}{suffix} (`{prefix}...` with a valid checksum)");
            }
            Kind::Timestamp => "hc:timestamp (an RFC 3339 time)",
            Kind::Int64 => "hc:int64 (a decimal string)",
            Kind::Uint64 => "hc:uint64 (a decimal string)",
            Kind::Bytes => "hc:bytes (base64)",
            Kind::Decimal => "hc:decimal (a decimal string)",
        };
        kind.to_owned()
    }

    /// The type as a client sees it, in plain JSON Schema.
    pub(crate) fn to_json_schema(&self) -> Value {
        let pattern = |pattern: &str, note: &str| json!({ "type": "string", "pattern": pattern, "description": note });
        let mut schema = match &self.kind {
            Kind::Null => json!({ "type": "null" }),
            Kind::Boolean => json!({ "type": "boolean" }),
            Kind::Integer(range) => {
                let mut schema = json!({ "type": "integer" });
                let limit = |value: i128| Value::from(value as i64);
                limits(&mut schema, ["minimum", "maximum"], range, limit);
                schema
            }
            Kind::Number(range) => {
                let mut schema = json!({ "type": "number" });
                limits(&mut schema, ["minimum", "maximum"], range, Value::from);
                schema
            }
            Kind::Text { length, choices } => {
                let mut schema = json!({ "type": "string" });
                limits(&mut schema, ["minLength", "maxLength"], length, Value::from);
                if let Some(choices) = choices {
                    schema["enum"] = json!(choices);
                }
                schema
            }
            Kind::List { items, length } => {
                let mut schema = json!({ "type": "array", "items": items.to_json_schema() });
                limits(&mut schema, ["minItems", "maxItems"], length, Value::from);
                schema
            }
            Kind::Object {
                properties,
                required,
                ..
            } => {
                let properties: Map<String, Value> = properties
                    .iter()
                    .map(|(name, schema)| (name.clone(), schema.to_json_schema()))
                    .collect();
                // Input refuses unknown fields, and output leaves them out.
                json!({
                    "type": "object",
                    "properties": properties,
                    "required": required,
                    "additionalProperties": false,
                })
            }
            Kind::Hash { hash, .. } => pattern(
                &format!("^{}[A-Za-z0-9_-]{{48}}$", hash.prefix()),
                "Holochain hash",
            ),
            Kind::Timestamp => json!({
                "type": "string",
                "format": "date-time",
                "description": "RFC 3339 time, to the microsecond",
            }),
            Kind::Int64 => pattern("^(0|-?[1-9][0-9]*)$", "64-bit integer, as text"),
            Kind::Uint64 => pattern("^(0|[1-9][0-9]*)$", "Unsigned 64-bit integer, as text"),
            Kind::Bytes => json!({
                "type": "string",
                "contentEncoding": "base64",
                "description": "Bytes in base64",
            }),
            Kind::Decimal => pattern("^-?[0-9]+(\\.[0-9]+)?$", "Exact decimal, as text"),
        };
        if let Some(description) = &self.description {
            schema["description"] = description.as_str().into();
        }
        if let Some(default) = &self.default {
            schema["default"] = default.clone();
        }
        if self.nullable {
            schema["type"] = json!([schema["type"], "null"]);
            if let Some(choices) = schema.get_mut("enum").and_then(Value::as_array_mut) {
                choices.push(Value::Null);
            }
        }
        schema
    }
}

fn limits<T: Copy>(
    schema: &mut Value,
    names: [&str; 2],
    range: &Range<T>,
    json: impl Fn(T) -> Value,
) {
    for (name, limit) in names.into_iter().zip([range.from, range.to]) {
        if let Some(limit) = limit {
            schema[name] = json(limit);
        }
    }
}

fn check_text(
    text: &str,
    length: &Range<usize>,
    choices: Option<&[String]>,
    at: &str,
) -> Result<(), String> {
    length.check(text.chars().count(), at, "the length")?;
    match choices {
        Some(choices) if !choices.iter().any(|choice| choice == text) => {
            Err(format!("{at}: expected one of {}", choices.join(", ")))
        }
        _ => Ok(()),
    }
}

/// Reads a whole number that is written in its one usual way: no `+`, no spare zeros.
fn exact<T: std::str::FromStr + ToString>(text: &str) -> Option<T> {
    let value: T = text.parse().ok()?;
    (value.to_string() == text).then_some(value)
}

fn is_decimal(text: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let text = text.strip_prefix('-').unwrap_or(text);
    match text.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(text),
    }
}

/// RFC 3339 has four digits for the year.
fn time_text(micros: i64) -> Option<String> {
    let time = DateTime::<Utc>::from_timestamp_micros(micros)?;
    (0..=9999)
        .contains(&time.year())
        .then(|| time.to_rfc3339_opts(SecondsFormat::AutoSi, true))
}
