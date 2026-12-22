//! Serves a registry over MCP on stdio.
//!
//! Standard output carries protocol messages only. Send logs to standard error.

use hctk_ops::{Ctx, DynOperation, Effect, McpRegistry, Registry, ToolError};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities,
    ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::{QuitReason, RequestContext, RoleServer};
use rmcp::{ErrorData, ServerHandler, ServiceExt};
use serde_json::Value;
use std::borrow::Cow;
use std::sync::Arc;

/// The revisions that this server is tested against.
const PROTOCOL_VERSIONS: &[ProtocolVersion] =
    &[ProtocolVersion::V_2025_11_25, ProtocolVersion::V_2026_07_28];

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("cannot start the MCP session: {0}")]
    Start(String),
    #[error("the MCP session failed: {0}")]
    Session(String),
}

/// Serves on standard input and output until the client closes them.
///
/// [`McpRegistry`] cannot hold a write operation; see [`Registry::for_mcp`].
pub async fn serve_stdio(name: &str, registry: McpRegistry, cx: Ctx) -> Result<(), ServeError> {
    let session = Host::new(name, registry, cx)
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| ServeError::Start(e.to_string()))?;
    match session.waiting().await {
        Ok(QuitReason::JoinError(e)) | Err(e) => Err(ServeError::Session(e.to_string())),
        Ok(_) => Ok(()),
    }
}

struct Host {
    name: String,
    registry: McpRegistry,
    cx: Ctx,
}

impl Host {
    fn new(name: &str, registry: McpRegistry, cx: Ctx) -> Self {
        Self {
            name: name.to_owned(),
            registry,
            cx,
        }
    }

    fn find(&self, tool: &str) -> Option<&Arc<dyn DynOperation>> {
        self.registry
            .iter()
            .find(|op| tool_name(&op.meta().name) == tool)
    }
}

impl ServerHandler for Host {
    fn get_info(&self) -> ServerConfig {
        let profile = &self.cx.profile;
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
            .with_server_info(Implementation::new(
                self.name.as_str(),
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(format!(
                "Profile `{}`, {} environment. No tool here can write. On an error, follow \
                 `retry` and `hint`.",
                profile.name(),
                profile.environment()
            ))
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(PROTOCOL_VERSIONS)
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = self.registry.iter().map(|op| tool(op.as_ref())).collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.find(name).map(|op| tool(op.as_ref()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(op) = self.find(&request.name) else {
            return Err(ErrorData::invalid_params(
                format!("no tool named `{}`", request.name),
                None,
            ));
        };
        let input = Value::Object(request.arguments.unwrap_or_default());
        let name = &op.meta().name;
        let result = self.registry.call(&self.cx, name, input).await;
        match &result {
            Ok(_) => tracing::info!(operation = %name, "ok"),
            Err(error) => tracing::info!(operation = %name, code = %error.code, "error"),
        }
        Ok(tool_result(result).into())
    }
}

/// The MCP name of an operation. Some clients allow only letters, digits, `_` and
/// `-`, so `docs.lookup` becomes `docs_lookup`. The registry refuses names that
/// would clash.
fn tool_name(operation: &str) -> String {
    operation.replace('.', "_")
}

fn tool(op: &dyn DynOperation) -> Tool {
    let meta = op.meta();
    let read_only = matches!(meta.effect, Effect::ReadLocal | Effect::ReadNetwork);
    // Hints for the client. Nothing here relies on them.
    let annotations = ToolAnnotations::default()
        .read_only(read_only)
        .destructive(false)
        .open_world(meta.effect == Effect::ReadNetwork);
    Tool::new(
        tool_name(&meta.name),
        meta.summary.to_string(),
        object(op.input_schema()),
    )
    .with_title(meta.name.to_string())
    .with_raw_output_schema(Arc::new(object(Registry::output_schema(op))))
    .with_annotations(annotations)
}

fn object(schema: Value) -> JsonObject {
    match schema {
        Value::Object(object) => object,
        _ => JsonObject::new(),
    }
}

/// An operation error is a tool result, not a protocol error, so that the model
/// can read it.
fn tool_result(result: Result<Value, ToolError>) -> CallToolResult {
    match result {
        Ok(value) => CallToolResult::structured(value),
        // Text only. Some clients check structured content against the output
        // schema even when `isError` is set, and would hide this error.
        Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_json().to_string())]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hctk_ops::ErrorCode;

    #[test]
    fn a_tool_error_is_a_readable_result() {
        let error = ToolError::new(ErrorCode::VersionMismatch, "wrong").with_hint("fix it");
        let result = serde_json::to_value(tool_result(Err(error.clone()))).unwrap();
        assert_eq!(result["isError"], true);
        assert!(result.get("structuredContent").is_none());
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(text).unwrap(),
            error.to_json()
        );
    }

    #[test]
    fn names_suit_strict_clients() {
        assert_eq!(tool_name("unyt.payment.draft"), "unyt_payment_draft");
    }
}
