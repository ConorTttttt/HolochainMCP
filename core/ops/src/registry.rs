//! The registry that both interfaces are built from.

use crate::{Ctx, DynOperation, Effect, ErasedOperation, ErrorCode, OpMeta, Operation, ToolError};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Operations by name.
#[derive(Clone, Default)]
pub struct Registry {
    ops: BTreeMap<String, Arc<dyn DynOperation>>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<O: Operation + 'static>(&mut self, op: O) -> Result<(), ToolError> {
        self.register_dyn(Arc::new(ErasedOperation::new(op)))
    }

    /// Adds an operation that is already in JSON form, such as one from a manifest.
    pub fn register_dyn(&mut self, op: Arc<dyn DynOperation>) -> Result<(), ToolError> {
        let name = op.meta().name.to_string();
        if !valid_name(&name) {
            return Err(ToolError::invalid_input(format!(
                "`{name}` is not a valid operation name"
            ))
            .with_hint("Use lower-case words joined by dots, such as `docs.lookup`."));
        }
        // Interfaces write the dot as `_` or a space, so `a.b` and `a_b` would clash.
        let flat = name.replace('.', "_");
        if let Some(existing) = self.ops.keys().find(|key| key.replace('.', "_") == flat) {
            return Err(ToolError::invalid_input(format!(
                "operation `{name}` clashes with `{existing}`"
            )));
        }
        self.ops.insert(name, op);
        Ok(())
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn DynOperation>> {
        self.ops.values()
    }

    pub fn get(&self, name: &str) -> Option<&Arc<dyn DynOperation>> {
        self.ops.get(name)
    }

    /// Runs an operation. This is the only call path, so both interfaces return
    /// the same JSON, apply the same timeout and name the same environment.
    pub async fn call(&self, cx: &Ctx, name: &str, input: Value) -> Result<Value, ToolError> {
        let op = self
            .get(name)
            .ok_or_else(|| ToolError::invalid_input(format!("no operation named `{name}`")))?;
        let OpMeta {
            effect, timeout, ..
        } = *op.meta();
        let refused = refusal(cx, name, effect);
        let run = async {
            match refused {
                Some(error) => Err(error),
                None => op.call(cx, input).await,
            }
        };
        let result = match tokio::time::timeout(timeout, run).await {
            Ok(result) => result,
            // A write may have landed. Only reading the chain can tell.
            Err(_) if effect == Effect::Write => Err(ToolError::new(
                ErrorCode::OutcomeUnknown,
                format!("{name} gave no answer within {timeout:?} and may have taken effect"),
            )
            .with_hint("Read the chain to find the outcome. Do not send it again.")),
            Err(_) => Err(ToolError::request_timeout(
                effect,
                format!("{name} gave no answer within {timeout:?}"),
            )),
        };
        let profile = &cx.profile;
        match result {
            Ok(result) => Ok(json!({
                "environment": profile.environment().as_str(),
                "profile": profile.name(),
                "result": result,
            })),
            Err(error) => Err(error
                .with_context("environment", profile.environment().as_str())
                .with_context("profile", profile.name())),
        }
    }

    /// The JSON Schema of what [`Registry::call`] returns for `op`.
    pub fn output_schema(op: &dyn DynOperation) -> Value {
        let mut result = op.output_schema();
        // `$ref` values are absolute within a document, so `$defs` moves to the root.
        let defs = result.as_object_mut().and_then(|object| {
            object.remove("$schema");
            object.remove("$defs")
        });
        let mut schema = json!({
            "type": "object",
            "properties": {
                "environment": { "type": "string", "enum": ["sandbox", "rehearsal", "live"] },
                "profile": { "type": "string" },
                "result": result,
            },
            "required": ["environment", "profile", "result"],
        });
        if let Some(defs) = defs {
            schema["$defs"] = defs;
        }
        schema
    }

    /// Checks the registry for use over MCP. Refuses to start if any registered
    /// operation can write.
    pub fn for_mcp(self) -> Result<McpRegistry, ToolError> {
        let writes: Vec<&str> = self
            .ops
            .iter()
            .filter(|(_, op)| op.meta().effect == Effect::Write)
            .map(|(name, _)| name.as_str())
            .collect();
        if writes.is_empty() {
            return Ok(McpRegistry(self));
        }
        Err(ToolError::new(
            ErrorCode::PolicyDenied,
            format!(
                "refusing to start: write operations cannot be served over MCP ({})",
                writes.join(", ")
            ),
        )
        .with_hint("Register an operation that prepares an approval instead."))
    }
}

/// A registry with no write operations. Only [`Registry::for_mcp`] makes one, so
/// an MCP host that asks for this type cannot be given an unchecked registry.
#[derive(Clone)]
pub struct McpRegistry(Registry);

impl std::ops::Deref for McpRegistry {
    type Target = Registry;
    fn deref(&self) -> &Registry {
        &self.0
    }
}

/// Why the profile does not let an operation run. An interface cannot get past this,
/// because [`Registry::call`] is the only call path.
fn refusal(cx: &Ctx, name: &str, effect: Effect) -> Option<ToolError> {
    if effect != Effect::Draft || cx.profile.drafts_allowed() {
        return None;
    }
    let error = ToolError::new(
        ErrorCode::PolicyDenied,
        format!("{name} prepares a draft, which this profile does not allow"),
    );
    Some(error.with_hint("A live profile allows drafts only with `allow_drafts = true`."))
}

fn valid_name(name: &str) -> bool {
    name.len() <= 64
        && name.split('.').all(|part| {
            part.starts_with(|c: char| c.is_ascii_lowercase())
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
}
