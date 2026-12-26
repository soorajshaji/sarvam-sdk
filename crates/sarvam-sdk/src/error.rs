//! Library-wide error type.

use serde::{Deserialize, Serialize};

/// Details returned by the Sarvam API in its error body:
/// `{"error": {"message", "code", "request_id"}}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorInfo {
    pub message: String,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    /// The field at fault, such as `questions.urgent.noul.instruction` (decisions).
    #[serde(default)]
    pub param: Option<String>,
}

impl std::fmt::Display for ApiErrorInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)?;
        if let Some(code) = &self.code {
            write!(f, " ({code})")?;
        }
        if let Some(p) = self.param.as_deref().filter(|p| !p.is_empty()) {
            write!(f, " at {p}")?;
        }
        if let Some(id) = &self.request_id {
            if !id.is_empty() {
                write!(f, " [request_id: {id}]")?;
            }
        }
        Ok(())
    }
}

/// Every error the SDK can return.
#[derive(Debug, thiserror::Error)]
pub enum SarvamError {
    /// 403: missing or invalid API key.
    #[error("authentication failed: {0}")]
    Auth(ApiErrorInfo),
    /// 402: credit balance is empty. Retrying will not help.
    #[error("quota exceeded: {0}")]
    Quota(ApiErrorInfo),
    /// 429: rate limited.
    #[error("rate limited: {0}")]
    RateLimited(ApiErrorInfo),
    /// 503: model overloaded.
    #[error("model overloaded: {0}")]
    Overloaded(ApiErrorInfo),
    /// 404: unknown model or endpoint.
    #[error("not found: {0}")]
    NotFound(ApiErrorInfo),
    /// Any other non-success status.
    #[error("API error {status}: {info}")]
    Api { status: u16, info: ApiErrorInfo },
    /// Transport-level failure.
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    /// The response could not be decoded (bad JSON, truncated stream, ...).
    #[error("decode error: {0}")]
    Decode(String),
    /// The operation was cancelled by the caller.
    #[error("cancelled")]
    Cancelled,
    /// Invalid client configuration (missing key, bad URL, ...).
    #[error("configuration error: {0}")]
    Config(String),
}

/// Stable, serializable classification of a [`SarvamError`], used in
/// [`crate::StreamEvent::Error`] so UIs can pick a message per kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorKind {
    Auth,
    Quota,
    RateLimited,
    Overloaded,
    NotFound,
    Api,
    Http,
    Decode,
    Cancelled,
    Config,
}

impl SarvamError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            SarvamError::Auth(_) => ErrorKind::Auth,
            SarvamError::Quota(_) => ErrorKind::Quota,
            SarvamError::RateLimited(_) => ErrorKind::RateLimited,
            SarvamError::Overloaded(_) => ErrorKind::Overloaded,
            SarvamError::NotFound(_) => ErrorKind::NotFound,
            SarvamError::Api { .. } => ErrorKind::Api,
            SarvamError::Http(_) => ErrorKind::Http,
            SarvamError::Decode(_) => ErrorKind::Decode,
            SarvamError::Cancelled => ErrorKind::Cancelled,
            SarvamError::Config(_) => ErrorKind::Config,
        }
    }

    /// Whether a retry with backoff may succeed (429 / 503).
    pub fn is_retryable(&self) -> bool {
        matches!(self, SarvamError::RateLimited(_) | SarvamError::Overloaded(_))
    }

    /// Map an HTTP status and raw body to an error. Status is checked before
    /// the body is parsed, so a non-JSON body still yields the right variant.
    pub fn from_status(status: u16, body: &str) -> Self {
        let info = parse_error_body(body);
        match status {
            402 => SarvamError::Quota(info),
            401 | 403 => SarvamError::Auth(info),
            404 => SarvamError::NotFound(info),
            429 => SarvamError::RateLimited(info),
            503 => SarvamError::Overloaded(info),
            _ => SarvamError::Api { status, info },
        }
    }
}

fn parse_error_body(body: &str) -> ApiErrorInfo {
    #[derive(Deserialize)]
    struct Envelope {
        error: ApiErrorInfo,
    }
    match serde_json::from_str::<Envelope>(body) {
        Ok(env) => env.error,
        Err(_) => ApiErrorInfo {
            message: if body.trim().is_empty() {
                "empty error body".to_string()
            } else {
                body.chars().take(500).collect()
            },
            code: None,
            request_id: None,
            param: None,
        },
    }
}

pub type Result<T, E = SarvamError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_mapping() {
        let body = r#"{"error":{"message":"bad key","code":"invalid_api_key_error","request_id":"r1"}}"#;
        match SarvamError::from_status(403, body) {
            SarvamError::Auth(info) => {
                assert_eq!(info.message, "bad key");
                assert_eq!(info.code.as_deref(), Some("invalid_api_key_error"));
                assert_eq!(info.request_id.as_deref(), Some("r1"));
            }
            e => panic!("unexpected {e:?}"),
        }
        assert_eq!(SarvamError::from_status(402, "").kind(), ErrorKind::Quota);
        assert_eq!(SarvamError::from_status(404, "x").kind(), ErrorKind::NotFound);
        assert_eq!(SarvamError::from_status(429, "x").kind(), ErrorKind::RateLimited);
        assert_eq!(SarvamError::from_status(503, "<html>").kind(), ErrorKind::Overloaded);
        assert_eq!(SarvamError::from_status(400, "x").kind(), ErrorKind::Api);
        assert!(SarvamError::from_status(503, "").is_retryable());
        assert!(!SarvamError::from_status(402, "").is_retryable());
    }
}
