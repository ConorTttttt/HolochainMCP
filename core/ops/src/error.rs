//! The one error type that every operation returns.

use crate::Effect;
use hctk_profile::ProfileError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// Stable error codes. Clients match on these, so never rename one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidInput,
    SymbolNotInPinnedVersion,
    VersionMismatch,
    DnaHashMismatch,
    ConductorUnavailable,
    RequestTimeout,
    ZomeCallUnauthorised,
    PolicyDenied,
    EnvironmentMismatch,
    ApprovalRequired,
    ApprovalExpired,
    ApprovalDigestMismatch,
    OutcomeUnknown,
    ZomeError,
    DecodeError,
}

impl ErrorCode {
    pub const ALL: [Self; 15] = [
        Self::InvalidInput,
        Self::SymbolNotInPinnedVersion,
        Self::VersionMismatch,
        Self::DnaHashMismatch,
        Self::ConductorUnavailable,
        Self::RequestTimeout,
        Self::ZomeCallUnauthorised,
        Self::PolicyDenied,
        Self::EnvironmentMismatch,
        Self::ApprovalRequired,
        Self::ApprovalExpired,
        Self::ApprovalDigestMismatch,
        Self::OutcomeUnknown,
        Self::ZomeError,
        Self::DecodeError,
    ];

    /// The process exit code that `hctk` sets for this error.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::InvalidInput | Self::SymbolNotInPinnedVersion => 2,
            Self::VersionMismatch | Self::DnaHashMismatch => 3,
            Self::ConductorUnavailable => 4,
            Self::RequestTimeout => 5,
            Self::ZomeCallUnauthorised | Self::PolicyDenied | Self::EnvironmentMismatch => 6,
            Self::ApprovalRequired | Self::ApprovalExpired | Self::ApprovalDigestMismatch => 7,
            Self::OutcomeUnknown => 8,
            Self::ZomeError | Self::DecodeError => 9,
        }
    }

    /// The retry policy for reads and drafts. Only a timed-out write differs;
    /// see [`ToolError::request_timeout`].
    fn retry(self) -> Retry {
        match self {
            Self::InvalidInput
            | Self::SymbolNotInPinnedVersion
            | Self::ApprovalRequired
            | Self::ApprovalExpired
            | Self::ApprovalDigestMismatch
            | Self::ZomeError
            | Self::DecodeError => Retry::AfterChange,
            Self::ConductorUnavailable | Self::RequestTimeout => Retry::AfterBackoff,
            Self::VersionMismatch
            | Self::DnaHashMismatch
            | Self::ZomeCallUnauthorised
            | Self::PolicyDenied
            | Self::EnvironmentMismatch
            | Self::OutcomeUnknown => Retry::Never,
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.serialize(f)
    }
}

/// Whether the same call can be made again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Retry {
    Never,
    AfterChange,
    AfterBackoff,
}

/// An error that a person or a model can act on.
///
/// MCP returns it as a tool result with `isError: true`. The CLI prints the same
/// object under `--json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct ToolError {
    pub code: ErrorCode,
    pub message: String,
    pub retry: Retry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context: BTreeMap<String, Value>,
}

impl ToolError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retry: code.retry(),
            hint: None,
            context: BTreeMap::new(),
        }
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidInput, message)
    }

    /// A request that got no answer in time. A write is never safe to repeat.
    pub fn request_timeout(effect: Effect, message: impl Into<String>) -> Self {
        let mut error = Self::new(ErrorCode::RequestTimeout, message);
        if effect == Effect::Write {
            error.retry = Retry::Never;
        }
        error
    }

    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    #[must_use]
    pub fn with_context(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.context.insert(key.to_owned(), value.into());
        self
    }

    pub fn exit_code(&self) -> u8 {
        self.code.exit_code()
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("ToolError holds only JSON values")
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ToolError {}

impl From<ProfileError> for ToolError {
    fn from(error: ProfileError) -> Self {
        let code = match &error {
            ProfileError::EnvironmentMismatch { .. } => ErrorCode::EnvironmentMismatch,
            _ => ErrorCode::InvalidInput,
        };
        Self::new(code, error.to_string())
    }
}
