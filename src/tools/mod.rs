//! Tool system: a small registry of validated, permission-gated tools.

pub mod filesystem;
pub mod registry;
pub mod search;
pub mod shell;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;

use crate::agent::state::Cancellation;
use crate::permissions::{Permissions, Workspace};
use crate::providers::ToolSpec;

pub use registry::ToolRegistry;

/// Boxed future produced by [`Tool::run`] so the trait stays object safe.
pub type ToolFuture<'a> = Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>;

/// A tool the agent can call.
pub trait Tool: Send + Sync {
    /// Description and JSON Schema advertised to the model.
    fn spec(&self) -> ToolSpec;

    /// Execute the tool. Argument validation and permission checks have
    /// already happened when this is called.
    fn run<'a>(&'a self, args: &'a Value, ctx: &'a ToolContext) -> ToolFuture<'a>;
}

/// Result of a tool call, as returned to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    /// Text fed back to the model.
    pub content: String,
    /// Whether the call failed. Failures are normal results, never panics.
    pub is_error: bool,
}

impl ToolOutput {
    /// A successful result.
    pub fn success(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
        }
    }

    /// A failed result.
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
        }
    }
}

/// A tool failure that is reported to the model as a normal error result.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ToolError {
    /// Human-readable explanation.
    pub message: String,
}

impl ToolError {
    /// Build an error from any displayable value.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl From<String> for ToolError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

/// Everything a tool needs: workspace boundary, permission gate, cancellation.
pub struct ToolContext {
    /// Directory the agent may touch.
    pub workspace: Workspace,
    /// Permission gate for tool execution.
    pub permissions: Arc<Permissions>,
    /// Cancellation shared with the agent runtime.
    pub cancellation: Cancellation,
}

impl ToolContext {
    /// Build a context for `workspace`.
    pub fn new(
        workspace: Workspace,
        permissions: Arc<Permissions>,
        cancellation: Cancellation,
    ) -> Self {
        Self {
            workspace,
            permissions,
            cancellation,
        }
    }

    /// Resolve a model-supplied path inside the workspace.
    pub fn resolve(&self, requested: &str) -> Result<PathBuf, ToolError> {
        self.workspace
            .resolve(requested)
            .map_err(|error| ToolError::new(error.to_string()))
    }
}

/// Convert a tool body's `Result` into a model-facing [`ToolOutput`].
pub(crate) fn finish(result: Result<ToolOutput, ToolError>) -> ToolOutput {
    match result {
        Ok(output) => output,
        Err(error) => ToolOutput::error(error.message),
    }
}

/// Read a required string argument.
pub(crate) fn required_str<'a>(args: &'a Value, name: &str) -> Result<&'a str, ToolError> {
    match args.get(name) {
        Some(Value::String(value)) => Ok(value),
        Some(_) => Err(ToolError::new(format!(
            "argument `{name}` must be a string"
        ))),
        None => Err(ToolError::new(format!(
            "missing required argument `{name}`"
        ))),
    }
}

/// Read an optional string argument.
pub(crate) fn optional_str<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

/// Read an optional non-negative integer argument.
pub(crate) fn optional_usize(args: &Value, name: &str) -> Option<usize> {
    args.get(name)
        .and_then(Value::as_u64)
        .map(|value| value as usize)
}

/// Read an optional boolean argument.
pub(crate) fn optional_bool(args: &Value, name: &str) -> Option<bool> {
    args.get(name).and_then(Value::as_bool)
}

/// Clip `text` to at most `limit` bytes on a character boundary.
pub(crate) fn clip(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n... [truncated {} bytes]",
        &text[..end],
        text.len() - end
    )
}
