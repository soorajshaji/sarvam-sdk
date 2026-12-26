//! Wraps an MCP server tool as a `sarvam_sdk::Tool`.

use std::collections::HashSet;

use async_trait::async_trait;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ResourceContents};
use rmcp::{Peer, RoleClient};
use sarvam_sdk::{Tool, ToolError};
use serde_json::Value;

use super::manager::ConnectedTool;

const MAX_NAME: usize = 64;

fn sanitize(raw: &str) -> String {
    raw.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// FNV-1a, for short stable collision suffixes.
fn short_hash(s: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{:06x}", h & 0x00ff_ffff)
}

/// Exposed names `<server>__<tool>`, restricted to `[a-zA-Z0-9_-]` and 64
/// characters. When two pairs map to the same name, later ones get a short
/// hash suffix of the original pair.
pub fn exposed_names(pairs: &[(String, String)]) -> Vec<String> {
    let mut used = HashSet::new();
    pairs
        .iter()
        .map(|(server, tool)| {
            let base: String = sanitize(&format!("{server}__{tool}")).chars().take(MAX_NAME).collect();
            let name = if used.contains(&base) {
                let suffix = format!("_{}", short_hash(&format!("{server}/{tool}")));
                let mut candidate: String = base.chars().take(MAX_NAME - suffix.len()).collect();
                candidate.push_str(&suffix);
                let mut n = 2;
                while used.contains(&candidate) {
                    let s = format!("_{}{n}", short_hash(&format!("{server}/{tool}")));
                    candidate = base.chars().take(MAX_NAME - s.len()).collect::<String>() + &s;
                    n += 1;
                }
                candidate
            } else {
                base
            };
            used.insert(name.clone());
            name
        })
        .collect()
}

/// Flatten an MCP tool result into text for the model. Text parts are
/// joined with newlines; other content becomes a placeholder.
pub fn result_to_text(result: &CallToolResult) -> Result<String, ToolError> {
    let mut parts: Vec<String> = result
        .content
        .iter()
        .map(|c| match c {
            ContentBlock::Text(t) => t.text.clone(),
            ContentBlock::Image(i) => format!("[image omitted: {}]", i.mime_type),
            ContentBlock::Audio(a) => format!("[audio omitted: {}]", a.mime_type),
            ContentBlock::Resource(r) => match &r.resource {
                ResourceContents::TextResourceContents { text, .. } => text.clone(),
                _ => "[binary resource omitted]".to_string(),
            },
            ContentBlock::ResourceLink(l) => format!("[resource link: {}]", l.uri),
            _ => "[unsupported content omitted]".to_string(),
        })
        .collect();
    if parts.is_empty() {
        if let Some(s) = &result.structured_content {
            parts.push(s.to_string());
        }
    }
    let text = parts.join("\n");
    if result.is_error == Some(true) {
        Err(ToolError::Execution(if text.is_empty() { "tool reported an error".into() } else { text }))
    } else {
        Ok(text)
    }
}

/// One MCP tool exposed to the agent.
pub struct McpTool {
    pub exposed_name: String,
    pub server: String,
    pub tool_name: String,
    description: String,
    schema: Value,
    peer: Peer<RoleClient>,
}

impl McpTool {
    pub fn new(exposed_name: String, t: &ConnectedTool) -> Self {
        McpTool {
            exposed_name,
            server: t.server.clone(),
            tool_name: t.tool.name.clone(),
            description: if t.tool.description.is_empty() {
                format!("{} (MCP server {})", t.tool.name, t.server)
            } else {
                t.tool.description.clone()
            },
            schema: t.tool.input_schema.clone(),
            peer: t.peer.clone(),
        }
    }
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.exposed_name
    }
    fn description(&self) -> &str {
        &self.description
    }
    fn parameters_schema(&self) -> Value {
        self.schema.clone()
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let args = match args {
            Value::Object(m) => m,
            Value::Null => Default::default(),
            other => return Err(ToolError::InvalidArguments(format!("expected a JSON object, got {other}"))),
        };
        let params = CallToolRequestParams::new(self.tool_name.clone()).with_arguments(args);
        let result = self
            .peer
            .call_tool(params)
            .await
            .map_err(|e| ToolError::execution(format!("MCP server '{}' failed: {e}", self.server)))?;
        result_to_text(&result).map(|t| crate::compress::compress(&t))
    }
}

/// Build agent tools for every connected MCP tool. Returns each tool with
/// its server's auto-approve flag.
pub fn build_tools(connected: &[ConnectedTool]) -> Vec<(McpTool, bool)> {
    let pairs: Vec<(String, String)> = connected.iter().map(|t| (t.server.clone(), t.tool.name.clone())).collect();
    exposed_names(&pairs)
        .into_iter()
        .zip(connected)
        .map(|(name, t)| (McpTool::new(name, t), t.auto_approve))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    fn valid(n: &str) -> bool {
        !n.is_empty() && n.len() <= 64 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    }

    #[test]
    fn names_are_sanitized_and_truncated() {
        let names = exposed_names(&pairs(&[
            ("mcp-echo", "echo"),
            ("my server", "read.file"),
            ("सर्वर", "tool"),
            (&"s".repeat(50), &"t".repeat(50)),
        ]));
        assert_eq!(names[0], "mcp-echo__echo");
        assert_eq!(names[1], "my_server__read_file");
        // Five Devanagari code points become five underscores.
        assert_eq!(names[2], "_______tool");
        assert_eq!(names[3].len(), 64);
        assert!(names.iter().all(|n| valid(n)), "{names:?}");
    }

    #[test]
    fn collisions_get_hash_suffixes() {
        let names = exposed_names(&pairs(&[("a b", "x"), ("a.b", "x"), ("a_b", "x"), (&"q".repeat(70), "1"), (&"q".repeat(71), "2")]));
        assert_eq!(names[0], "a_b__x");
        assert_ne!(names[1], names[0]);
        assert!(names[1].starts_with("a_b__x_"));
        let unique: HashSet<_> = names.iter().collect();
        assert_eq!(unique.len(), names.len(), "{names:?}");
        assert!(names.iter().all(|n| valid(n)), "{names:?}");
        // Deterministic.
        assert_eq!(names, exposed_names(&pairs(&[("a b", "x"), ("a.b", "x"), ("a_b", "x"), (&"q".repeat(70), "1"), (&"q".repeat(71), "2")])));
    }

    fn result(v: Value) -> CallToolResult {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn converts_results() {
        let r = result(json!({"content": [
            {"type": "text", "text": "line 1"},
            {"type": "image", "data": "AAAA", "mimeType": "image/png"},
            {"type": "text", "text": "line 2"},
            {"type": "resource", "resource": {"uri": "file:///a.txt", "text": "file body"}}
        ]}));
        assert_eq!(result_to_text(&r).unwrap(), "line 1\n[image omitted: image/png]\nline 2\nfile body");

        let err = result(json!({"content": [{"type": "text", "text": "no such file"}], "isError": true}));
        assert_eq!(result_to_text(&err), Err(ToolError::Execution("no such file".into())));

        let structured = result(json!({"content": [], "structuredContent": {"sum": 5}}));
        assert_eq!(result_to_text(&structured).unwrap(), r#"{"sum":5}"#);

        let empty_err = result(json!({"content": [], "isError": true}));
        assert!(result_to_text(&empty_err).is_err());
    }
}
