//! Raw SSE chunk payloads (`chat.completion.chunk`) and the typed
//! [`StreamEvent`] the SDK yields to callers.

use serde::{Deserialize, Serialize};

use super::chat::Usage;
use crate::error::ErrorKind;

// ---------------------------------------------------------------------------
// Raw wire chunks
// ---------------------------------------------------------------------------

/// One `data:` payload of a streaming response.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ChatChunk {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub choices: Vec<ChunkChoice>,
    #[serde(default)]
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ChunkChoice {
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub delta: Delta,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Delta {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<ToolCallDelta>>,
}

/// A fragment of a tool call. The first fragment for an `index` carries `id`
/// and `function.name`; later ones append to `function.arguments`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ToolCallDelta {
    #[serde(default)]
    pub index: u32,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub function: Option<FunctionDelta>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct FunctionDelta {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
}

// ---------------------------------------------------------------------------
// Typed events
// ---------------------------------------------------------------------------

/// Events yielded while a chat turn (or a whole agent run) streams.
///
/// Serialized as `{"type": "<camelCaseVariant>", "payload": ...}`; struct
/// variant fields are camelCase. The desktop UI mirrors this in `ipc.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum StreamEvent {
    ThinkingDelta(String),
    TextDelta(String),
    ToolCallStart {
        id: String,
        name: String,
        args: serde_json::Value,
    },
    ToolCallResult {
        id: String,
        output: String,
        is_error: bool,
    },
    Done {
        usage: Option<Usage>,
        finish_reason: Option<String>,
    },
    Error {
        kind: ErrorKind,
        message: String,
    },
}

impl StreamEvent {
    pub fn error(err: &crate::SarvamError) -> Self {
        StreamEvent::Error { kind: err.kind(), message: err.to_string() }
    }
}
