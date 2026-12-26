//! `GET /v2/models` catalogue.

use serde::{Deserialize, Serialize};

/// Fallback when a model does not advertise `default_parameters.max_tokens`.
pub const FALLBACK_MAX_TOKENS: u32 = 4096;

/// A chat model as listed by `/v2/models` (only the fields the app needs).
/// Serialized camelCase for the UI.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    pub supports_tools: bool,
    pub context_length: Option<u64>,
    /// `type` in the API (e.g. `"chat"`).
    pub kind: Option<String>,
    pub status: Option<String>,
    pub endpoints: Vec<String>,
    pub reasoning: Option<ReasoningInfo>,
    pub default_max_tokens: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningInfo {
    #[serde(default, alias = "can_disable")]
    pub can_disable: bool,
    #[serde(default, alias = "default_on")]
    pub default_on: bool,
    /// Kept as strings so a new effort level never breaks parsing.
    #[serde(default)]
    pub efforts: Vec<String>,
    #[serde(default, alias = "default_effort")]
    pub default_effort: Option<String>,
}

impl ModelInfo {
    pub fn is_chat(&self) -> bool {
        self.kind.as_deref().is_none_or(|k| k == "chat")
    }

    /// `max_tokens` to send: the model default, or [`FALLBACK_MAX_TOKENS`].
    pub fn max_tokens_or_default(&self) -> u32 {
        self.default_max_tokens.unwrap_or(FALLBACK_MAX_TOKENS)
    }
}

// Raw wire shapes -----------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct ModelList {
    #[serde(default)]
    pub data: Vec<RawModel>,
}

#[derive(Deserialize)]
pub(crate) struct RawModel {
    id: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    supports_tools: bool,
    #[serde(default)]
    context_length: Option<u64>,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    endpoints: Vec<String>,
    #[serde(default)]
    reasoning: Option<ReasoningInfo>,
    #[serde(default)]
    default_parameters: Option<DefaultParameters>,
}

#[derive(Deserialize)]
struct DefaultParameters {
    #[serde(default)]
    max_tokens: Option<u32>,
}

impl From<RawModel> for ModelInfo {
    fn from(r: RawModel) -> Self {
        ModelInfo {
            display_name: r.display_name.unwrap_or_else(|| r.id.clone()),
            id: r.id,
            supports_tools: r.supports_tools,
            context_length: r.context_length,
            kind: r.kind,
            status: r.status,
            endpoints: r.endpoints,
            reasoning: r.reasoning,
            default_max_tokens: r.default_parameters.and_then(|d| d.max_tokens),
        }
    }
}

/// Parse a `/v2/models` response body.
pub fn parse_model_list(body: &str) -> Result<Vec<ModelInfo>, serde_json::Error> {
    let list: ModelList = serde_json::from_str(body)?;
    Ok(list.data.into_iter().map(ModelInfo::from).collect())
}
