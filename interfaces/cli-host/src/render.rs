//! Plain text for people. Scripts should use `--json`.

use serde_json::Value;

/// Writes an outcome as indented `name: value` lines, with the environment first.
pub fn human(envelope: &Value) -> String {
    let text = |key: &str| envelope[key].as_str().unwrap_or_default().to_owned();
    let mut out = format!("[{} · {}]\n", text("environment"), text("profile"));
    write(&mut out, &envelope["result"], 0);
    out
}

fn write(out: &mut String, value: &Value, depth: usize) {
    let indent = "  ".repeat(depth);
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if is_blank(value) {
                    continue;
                }
                out.push_str(&format!("{indent}{key}:"));
                nested(out, value, depth);
            }
        }
        Value::Array(items) => {
            for item in items {
                out.push_str(&format!("{indent}-"));
                nested(out, item, depth);
            }
        }
        scalar => out.push_str(&format!("{indent}{}\n", inline(scalar))),
    }
}

/// Writes a value after its label: on the same line if it is short.
fn nested(out: &mut String, value: &Value, depth: usize) {
    match value {
        Value::Object(_) | Value::Array(_) => {
            out.push('\n');
            write(out, value, depth + 1);
        }
        Value::String(text) if text.contains('\n') => {
            out.push('\n');
            let indent = "  ".repeat(depth + 1);
            for line in text.lines() {
                out.push_str(format!("{indent}{line}").trim_end());
                out.push('\n');
            }
        }
        scalar => out.push_str(&format!(" {}\n", inline(scalar))),
    }
}

fn inline(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn is_blank(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}
