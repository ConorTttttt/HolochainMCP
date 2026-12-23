use crate::bundle::Bundle;
use crate::manifest::{parse, validate, Tool};
use crate::schema::{Compiler, RawSchema, Schema};
use crate::wire::Wire;
use hctk_ops::{Ctx, ErrorCode, ToolError};
use hctk_profile::Profile;
use holo_hash::{ActionHash, AgentPubKey, DnaHash};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// The example in section 4 of the Phase 1 plan.
fn notes() -> String {
    let dna = DnaHash::from_raw_32(vec![1; 32]);
    format!(
        r#"
apiVersion: hctk/v1alpha1
kind: HappTools
app:
  name: notes
  role: notes
  holochain: "0.7"
  dna_hashes:
    - {dna}
schemas:
  Note:
    type: object
    additionalProperties: false
    required: [title, body]
    properties:
      title: {{ type: string, maxLength: 200 }}
      body:  {{ type: string, maxLength: 10000 }}
  NoteRecord:
    type: object
    properties:
      hash:       {{ type: hc:action_hash }}
      created_at: {{ type: hc:timestamp }}
      note:       {{ $ref: Note }}
tools:
  - name: list_notes
    description: List notes, newest first.
    zome: notes
    function: get_all_notes
    effect: read
    input:
      type: object
      properties:
        limit: {{ type: integer, minimum: 1, maximum: 100, default: 20 }}
    payload: whole
    output: {{ type: array, items: {{ $ref: NoteRecord }} }}
  - name: get_note
    description: Fetch one note by its action hash.
    zome: notes
    function: get_note
    effect: read
    input:
      type: object
      required: [hash]
      properties:
        hash: {{ type: hc:action_hash }}
    payload: {{ field: hash }}
    output: {{ $ref: NoteRecord }}
    timeout_ms: 10000
  - name: create_note
    description: Prepare a new note for human approval.
    zome: notes
    function: create_note
    effect: write
    approval: required
    input: {{ $ref: Note }}
    payload: whole
    output: {{ type: hc:action_hash }}
"#
    )
}

fn check(text: &str) -> Result<Vec<Tool>, ToolError> {
    validate(&parse(text)?)
}

fn schema(raw: Value) -> Result<Schema, String> {
    let schemas = BTreeMap::new();
    let mut compiler = Compiler::new(&schemas);
    let raw: RawSchema = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    let schema = compiler.compile(&raw, "x");
    schema.ok_or_else(|| compiler.problems.join("; "))
}

fn cx() -> Ctx {
    let text = include_str!("../../../profiles/unyt-1.0.toml");
    let text = text.replace("role = \"alliance\"", "role = \"notes\"");
    Ctx::new(Profile::parse(&text).unwrap())
}

#[test]
fn the_plans_example_is_valid() {
    let tools = check(&notes()).unwrap();
    let names: Vec<(&str, bool)> = tools.iter().map(|t| (t.name(), t.writes())).collect();
    assert_eq!(
        names,
        [
            ("notes.list_notes", false),
            ("notes.get_note", false),
            ("notes.create_note", true)
        ]
    );

    // Defaults are sent, and a bare field is sent bare.
    let listed = tools[0].prepare(&json!({})).unwrap();
    assert_eq!(listed.input, json!({ "limit": 20 }));
    let hash = ActionHash::from_raw_32(vec![5; 32]);
    let got = tools[1]
        .prepare(&json!({ "hash": hash.to_string() }))
        .unwrap();
    assert_eq!(
        got.encoded,
        Wire::Bytes(hash.get_raw_39().to_vec()).encode()
    );
}

#[test]
fn each_broken_rule_is_reported() {
    let agent = AgentPubKey::from_raw_32(vec![1; 32]).to_string();
    let dna = DnaHash::from_raw_32(vec![1; 32]).to_string();
    for (from, to, reason) in [
        ("    effect: write\n", "", "missing field `effect`"),
        ("    approval: required\n", "", "needs `approval: required`"),
        ("approval: required", "approval: optional", "optional"),
        (
            "    effect: read\n    input:\n      type: object\n      req",
            "    effect: read\n    approval: required\n    input:\n      type: object\n      req",
            "a read cannot",
        ),
        ("name: get_note", "name: list_notes", "two tools"),
        ("name: get_note", "name: GetNote", "lower-case"),
        (
            "$ref: NoteRecord }\n    timeout",
            "$ref: Missing }\n    timeout",
            "no schema named `Missing`",
        ),
        (
            "note:       { $ref: Note }",
            "note:       { $ref: NoteRecord }",
            "contains itself",
        ),
        (
            "payload: { field: hash }",
            "payload: { field: other }",
            "must be the only input",
        ),
        (
            "payload: { field: hash }",
            "payload: none",
            "would drop the input",
        ),
        (
            "payload: { field: hash }",
            "payload: half",
            "`payload` must be",
        ),
        ("      required: [hash]\n", "", "must be required"),
        ("timeout_ms: 10000", "timeout_ms: 0", "timeout_ms"),
        (
            "timeout_ms: 10000",
            "timeout: 10000",
            "unknown field `timeout`",
        ),
        (
            "  role: notes\n",
            "  role: notes\n  role: other\n",
            "duplicate",
        ),
        (
            "      title: {",
            "      title: { type: string }\n      title: {",
            "duplicate",
        ),
        ("name: notes\n", "name: runtime\n", "hctk's own names"),
        ("\"0.7\"", "\"0.7.2\"", "release line"),
        (dna.as_str(), agent.as_str(), "not a DNA hash"),
        ("hctk/v1alpha1", "hctk/v2", "apiVersion"),
        ("default: 20", "default: 200", "bad default"),
        ("minimum: 1,", "minimum: 101,", "no value can satisfy"),
        (
            "type: string, maxLength: 200",
            "type: hc:decimal, maxLength: 200",
            "does not apply",
        ),
        ("type: hc:timestamp", "type: hc:time", "unknown type"),
        (
            "    zome: notes\n    function: create_note",
            "    zome: transactor\n    function: create_accept",
            "Unyt app",
        ),
        (
            "    zome: notes\n    function: get_note",
            "    zome: transactor\n    function: execute_rave",
            "spend or sign",
        ),
        // Declared as a read, but it changes the chain: only reviewed reads pass.
        (
            "    zome: notes\n    function: get_note",
            "    zome: transactor\n    function: create_parked_link",
            "reviewed reads",
        ),
    ] {
        let text = notes();
        assert!(text.contains(from), "the test is stale: {from}");
        let error = check(&text.replacen(from, to, 1)).expect_err(reason);
        assert_eq!(error.code, ErrorCode::InvalidInput);
        assert!(
            error.message.contains(reason),
            "{reason}: {}",
            error.message
        );
    }
}

#[test]
fn nested_references_cannot_fill_the_memory() {
    let mut text = notes();
    let mut levels = String::new();
    for level in 0..30 {
        let next = match level {
            0 => "type: string".to_owned(),
            _ => format!("$ref: L{}", level - 1),
        };
        levels.push_str(&format!(
            "  L{level}: {{ type: object, properties: {{ a: {{ {next} }}, b: {{ {next} }} }} }}\n"
        ));
    }
    text = text.replace("schemas:\n", &format!("schemas:\n{levels}"));
    let error = check(&text).unwrap_err();
    assert!(error.message.contains("too large"), "{}", error.message);
}

/// From the input's JSON to MessagePack and back again.
#[test]
fn every_wire_type_round_trips() {
    let hash = ActionHash::from_raw_32(vec![7; 32]);
    let (raw, text) = (hash.get_raw_39().to_vec(), hash.to_string());
    for (kind, value, wire) in [
        ("hc:action_hash", json!(text), Wire::Bytes(raw)),
        ("hc:action_hash_b64", json!(text), Wire::Text(text.clone())),
        (
            "hc:timestamp",
            json!("2026-12-22T10:00:00.000001Z"),
            Wire::Unsigned(1_797_933_600_000_001),
        ),
        (
            "hc:timestamp",
            json!("1969-12-31T23:59:59.999999Z"),
            Wire::Negative(-1),
        ),
        (
            "hc:int64",
            json!("-9223372036854775808"),
            Wire::Negative(i64::MIN),
        ),
        (
            "hc:int64",
            json!("9223372036854775807"),
            Wire::Unsigned(i64::MAX as u64),
        ),
        (
            "hc:uint64",
            json!("18446744073709551615"),
            Wire::Unsigned(u64::MAX),
        ),
        ("hc:bytes", json!("AP8="), Wire::Bytes(vec![0, 255])),
        ("hc:decimal", json!("-10.50"), Wire::Text("-10.50".into())),
        ("null", Value::Null, Wire::Nil),
        ("number", json!(1.5), Wire::Float(1.5)),
        ("boolean", json!(true), Wire::Bool(true)),
    ] {
        let schema = schema(json!({ "type": kind })).unwrap();
        let (shown, encoded) = schema.encode(&value, "x").unwrap();
        assert_eq!((&shown, &encoded), (&value, &wire), "{kind}");
        let bytes = holochain_client::ExternIO::from(encoded.encode());
        let back: Wire = bytes.decode().unwrap();
        assert_eq!(schema.decode(&back, "x").unwrap(), value, "{kind}");
    }
    let (shown, _) = schema(json!({ "type": "hc:timestamp" }))
        .unwrap()
        .encode(&json!("2026-12-22T12:00:00+02:00"), "x")
        .unwrap();
    assert_eq!(shown, "2026-12-22T10:00:00Z");
}

#[test]
fn a_value_that_would_change_on_the_way_is_refused() {
    let agent = AgentPubKey::from_raw_32(vec![7; 32]).to_string();
    let mut damaged = ActionHash::from_raw_32(vec![7; 32]).to_string();
    let last = if damaged.ends_with('A') { "B" } else { "A" };
    damaged.replace_range(52.., last);
    for (kind, value) in [
        ("hc:action_hash", json!(agent)),
        ("hc:action_hash", json!(damaged)),
        ("hc:action_hash", json!([1, 2])),
        ("hc:timestamp", json!("2026-12-22T10:00:00.0000001Z")),
        ("hc:timestamp", json!("2026-12-22")),
        ("hc:timestamp", json!(5)),
        ("hc:int64", json!(5)),
        ("hc:int64", json!("9223372036854775808")),
        ("hc:int64", json!("+5")),
        ("hc:int64", json!("05")),
        ("hc:uint64", json!("-1")),
        ("hc:bytes", json!("not base64!")),
        ("hc:decimal", json!(1.5)),
        ("hc:decimal", json!("1e3")),
        ("hc:decimal", json!(".5")),
        ("integer", json!(9_007_199_254_740_992_u64)),
        ("integer", json!(1.5)),
        ("string", Value::Null),
    ] {
        let schema = schema(json!({ "type": kind })).unwrap();
        assert!(schema.encode(&value, "x").is_err(), "{kind} took {value}");
    }
}

#[test]
fn output_must_be_what_the_manifest_says() {
    let open = json!({
        "type": "object",
        "required": ["count"],
        "properties": {
            "count": { "type": "integer" },
            "note": { "type": "string" },
            "gone": { "type": ["string", "null"] },
        },
    });
    let wire = |fields: Vec<(&str, Wire)>| {
        let fields = fields.into_iter();
        Wire::Map(fields.map(|(k, v)| (Wire::Text(k.into()), v)).collect())
    };
    let given = wire(vec![
        ("count", Wire::Unsigned(1)),
        ("note", Wire::Nil),
        ("gone", Wire::Nil),
        ("network_seed", Wire::Text("secret".into())),
    ]);
    let read = schema(open.clone())
        .unwrap()
        .decode(&given, "output")
        .unwrap();
    assert_eq!(read, json!({ "count": 1, "gone": null }));

    let mut closed = open.clone();
    closed["additionalProperties"] = false.into();
    let error = schema(closed)
        .unwrap()
        .decode(&given, "output")
        .unwrap_err();
    assert!(!error.contains("secret"), "{error}");
    for bad in [
        wire(vec![]),
        wire(vec![("count", Wire::Text("1".into()))]),
        wire(vec![("count", Wire::Unsigned(u64::MAX))]),
        Wire::Nil,
    ] {
        assert!(schema(open.clone())
            .unwrap()
            .decode(&bad, "output")
            .is_err());
    }
}

#[test]
fn a_bundle_is_locked_and_keeps_other_files() {
    let root = tempfile::tempdir().unwrap();
    let manifest = root.path().join("hctk.yaml");
    std::fs::write(&manifest, notes()).unwrap();
    let built = Bundle::from_manifest(&manifest).unwrap();
    let out = root.path().join("dist/notes");
    let save = |out: &Path| built.save(&cx(), out, "/p.toml", Path::new("/bin/hctk-mcp"));
    let [path, client] = save(&out).unwrap();
    let loaded = Bundle::load(&out).unwrap();
    assert_eq!(loaded.sha256(), built.sha256());
    assert_eq!(loaded.tools().len(), 3);
    assert!(loaded.tool("list_notes").is_some() && loaded.tool("notes.list_notes").is_some());
    let client: Value = serde_json::from_slice(&std::fs::read(client).unwrap()).unwrap();
    let server = &client["mcpServers"]["hctk-notes-sandbox"];
    assert_eq!(server["command"], "/bin/hctk-mcp");
    assert!(Path::new(server["args"][3].as_str().unwrap()).is_absolute());
    assert_eq!(server["args"][5], "/p.toml");
    // Building again is fine.
    save(&out).unwrap();

    let text = std::fs::read_to_string(&path).unwrap();
    let changed = text.replace("\"effect\": \"write\"", "\"effect\": \"read\"");
    assert_ne!(text, changed);
    std::fs::write(&path, changed).unwrap();
    let error = Bundle::load(&out).unwrap_err();
    assert!(error.message.contains("changed after"), "{error}");

    let other = root.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("mcp.json"), "{}").unwrap();
    assert!(save(&other).is_err());
    assert_eq!(
        std::fs::read_to_string(other.join("mcp.json")).unwrap(),
        "{}"
    );
}

#[test]
fn a_profile_for_another_app_or_line_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let manifest = root.path().join("hctk.yaml");
    let check = |text: String| {
        std::fs::write(&manifest, text).unwrap();
        let error = Bundle::from_manifest(&manifest)
            .unwrap()
            .check_profile(&cx());
        error.err().map(|e| e.code)
    };
    assert_eq!(check(notes()), None);
    let line = notes().replace("\"0.7\"", "\"0.8\"");
    assert_eq!(check(line), Some(ErrorCode::VersionMismatch));
    let role = notes().replace("role: notes", "role: other");
    assert_eq!(check(role), Some(ErrorCode::InvalidInput));
}
