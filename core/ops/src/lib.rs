//! The contract shared by every tool.
//!
//! An [`Operation`] knows nothing about MCP or the command line. The interface
//! crates turn a [`Registry`] into tools or subcommands, so neither can drift
//! from the other.

mod error;
mod registry;

pub use error::{ErrorCode, Retry, ToolError};
pub use registry::{McpRegistry, Registry};

use async_trait::async_trait;
use hctk_profile::Profile;
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

/// The most an operation can change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    ReadLocal,
    ReadNetwork,
    /// Prepares something for a person to approve. Changes nothing itself.
    Draft,
    /// Never available over MCP.
    Write,
}

#[derive(Clone, Debug)]
pub struct OpMeta {
    /// Dotted name, such as `unyt.history`. Borrowed for built-in operations and
    /// owned for those that come from a manifest.
    pub name: Cow<'static, str>,
    pub summary: Cow<'static, str>,
    pub effect: Effect,
    pub timeout: Duration,
}

impl OpMeta {
    pub const fn new(
        name: &'static str,
        summary: &'static str,
        effect: Effect,
        timeout: Duration,
    ) -> Self {
        Self {
            name: Cow::Borrowed(name),
            summary: Cow::Borrowed(summary),
            effect,
            timeout,
        }
    }
}

/// What an operation runs with. Fixed when the process starts.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Ctx {
    pub profile: Arc<Profile>,
}

impl Ctx {
    pub fn new(profile: Profile) -> Self {
        Self {
            profile: Arc::new(profile),
        }
    }
}

/// One typed capability.
#[async_trait]
pub trait Operation: Send + Sync {
    /// Use `#[serde(deny_unknown_fields)]`, so that a misspelt field is an error.
    type In: DeserializeOwned + JsonSchema + Send;
    type Out: Serialize + JsonSchema;
    fn meta(&self) -> &OpMeta;
    async fn run(&self, cx: &Ctx, input: Self::In) -> Result<Self::Out, ToolError>;
}

/// An operation over JSON. Object-safe, so typed and manifest-defined operations
/// share one registry.
#[async_trait]
pub trait DynOperation: Send + Sync {
    fn meta(&self) -> &OpMeta;
    fn input_schema(&self) -> Value;
    fn output_schema(&self) -> Value;
    /// Call through [`Registry::call`], which adds the timeout and environment.
    async fn call(&self, cx: &Ctx, input: Value) -> Result<Value, ToolError>;
}

/// Adapts a typed [`Operation`] to [`DynOperation`].
pub(crate) struct ErasedOperation<O>(O);

impl<O> ErasedOperation<O> {
    pub(crate) fn new(op: O) -> Self {
        Self(op)
    }
}

#[async_trait]
impl<O: Operation> DynOperation for ErasedOperation<O> {
    fn meta(&self) -> &OpMeta {
        self.0.meta()
    }

    fn input_schema(&self) -> Value {
        schemars::schema_for!(O::In).to_value()
    }

    fn output_schema(&self) -> Value {
        schemars::generate::SchemaSettings::default()
            .for_serialize()
            .into_generator()
            .into_root_schema_for::<O::Out>()
            .to_value()
    }

    async fn call(&self, cx: &Ctx, input: Value) -> Result<Value, ToolError> {
        let name = &self.meta().name;
        let input: O::In = serde_json::from_value(input)
            .map_err(|e| ToolError::invalid_input(format!("invalid input for {name}: {e}")))?;
        let output = self.0.run(cx, input).await?;
        serde_json::to_value(output).map_err(|e| {
            ToolError::new(
                ErrorCode::DecodeError,
                format!("{name} returned a value that is not valid JSON: {e}"),
            )
        })
    }
}

#[cfg(test)]
mod tests;
