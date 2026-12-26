//! The [`Tool`] trait the agent loop calls, and the [`ToolRegistry`].

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::models::ToolDefinition;

/// Error returned by a tool. Sent back to the model as the tool result with
/// `is_error = true`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolError {
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    #[error("{0}")]
    Execution(String),
    #[error("denied by user")]
    Denied,
    #[error("unknown tool '{0}'")]
    Unknown(String),
}

impl ToolError {
    pub fn execution(msg: impl Into<String>) -> Self {
        ToolError::Execution(msg.into())
    }
}

/// A function the model can call.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Name exposed to the model. Must match `^[a-zA-Z0-9_-]{1,64}$`.
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    /// JSON Schema object describing the arguments.
    fn parameters_schema(&self) -> Value;
    async fn execute(&self, args: Value) -> Result<String, ToolError>;

    /// Called by the agent loop with the model's tool-call id. Defaults to
    /// [`Tool::execute`]; wrappers (e.g. an approval gate) override it when
    /// they need to correlate with `StreamEvent::ToolCallStart`.
    async fn execute_call(&self, call_id: &str, args: Value) -> Result<String, ToolError> {
        let _ = call_id;
        self.execute(args).await
    }
}

/// Tools available to one agent run, keyed by exposed name.
#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.tools.keys()).finish()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool; replaces any tool with the same name.
    pub fn register(&mut self, tool: Arc<dyn Tool>) -> &mut Self {
        self.tools.insert(tool.name().to_string(), tool);
        self
    }

    pub fn with(mut self, tool: Arc<dyn Tool>) -> Self {
        self.register(tool);
        self
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.tools.keys().map(String::as_str)
    }

    /// Definitions for the request's `tools` field.
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .values()
            .map(|t| ToolDefinition::function(t.name(), t.description(), t.parameters_schema()))
            .collect()
    }
}
