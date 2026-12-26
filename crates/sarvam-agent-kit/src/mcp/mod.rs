//! Local MCP client: stdio servers adapted into agent tools.

pub mod adapter;
pub mod config;
pub mod manager;

pub use manager::{ConnectedTool, McpManager, McpStatus, ServerStatus};

