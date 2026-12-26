//! HTTP transport and auth: [`SarvamClient`] and its builder.

use std::time::Duration;

use futures::{Stream, StreamExt};
use tokio_util::sync::CancellationToken;

use crate::error::SarvamError;
use crate::models::{
    parse_model_list, ChatCompletion, ChatRequest, DecisionRequest, DecisionResponse, ModelInfo, SpeechToTextRequest, SpeechToTextResponse,
    TextToSpeechRequest, TextToSpeechResponse, TranslateRequest, TranslateResponse,
};
use crate::streaming::{turn_stream, TurnItem};

pub const DEFAULT_BASE_URL: &str = "https://api.sarvam.ai";
pub const BASE_URL_ENV: &str = "SARVAM_BASE_URL";
pub const API_KEY_ENV: &str = "SARVAM_API_KEY";
const AUTH_HEADER: &str = "api-subscription-key";

/// Client for Sarvam's chat, speech, translation and decision APIs. Cheap to clone.
#[derive(Clone)]
pub struct SarvamClient {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    max_retries: u32,
    retry_base_delay: Duration,
}

impl std::fmt::Debug for SarvamClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the key.
        f.debug_struct("SarvamClient").field("base_url", &self.base_url).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone)]
pub struct SarvamClientBuilder {
    api_key: Option<String>,
    base_url: Option<String>,
    timeout: Duration,
    connect_timeout: Duration,
    max_retries: u32,
    retry_base_delay: Duration,
}

impl Default for SarvamClientBuilder {
    fn default() -> Self {
        SarvamClientBuilder {
            api_key: None,
            base_url: None,
            timeout: Duration::from_secs(120),
            connect_timeout: Duration::from_secs(15),
            max_retries: 1,
            retry_base_delay: Duration::from_millis(500),
        }
    }
}

impl SarvamClientBuilder {
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Override the base URL. Defaults to `$SARVAM_BASE_URL`, then
    /// `https://api.sarvam.ai`.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }

    /// Maximum idle time between bytes of a response (so long streams are not
    /// cut off, but a stalled one is).
    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }

    pub fn connect_timeout(mut self, t: Duration) -> Self {
        self.connect_timeout = t;
        self
    }

    /// Retries for 429/503 before the body starts. Default 1.
    pub fn max_retries(mut self, n: u32) -> Self {
        self.max_retries = n;
        self
    }

    /// Base delay for retry backoff (jittered up to 2x). Default 500 ms.
    pub fn retry_base_delay(mut self, d: Duration) -> Self {
        self.retry_base_delay = d;
        self
    }

    pub fn build(self) -> Result<SarvamClient, SarvamError> {
        let api_key = self
            .api_key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .ok_or_else(|| SarvamError::Config("API key is empty".into()))?;
        let base_url = self
            .base_url
            .or_else(|| std::env::var(BASE_URL_ENV).ok().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let base_url = base_url.trim().trim_end_matches('/').to_string();
        if !(base_url.starts_with("https://") || base_url.starts_with("http://")) {
            return Err(SarvamError::Config(format!("invalid base URL '{base_url}'")));
        }
        let http = reqwest::Client::builder()
            .connect_timeout(self.connect_timeout)
            .read_timeout(self.timeout)
            .user_agent(concat!("sarvam-sdk/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(SarvamClient {
            http,
            api_key,
            base_url,
            max_retries: self.max_retries,
            retry_base_delay: self.retry_base_delay,
        })
    }
}

impl SarvamClient {
    pub fn builder() -> SarvamClientBuilder {
        SarvamClientBuilder::default()
    }

    /// Build from `$SARVAM_API_KEY` and `$SARVAM_BASE_URL`.
    pub fn from_env() -> Result<Self, SarvamError> {
        let key = std::env::var(API_KEY_ENV)
            .map_err(|_| SarvamError::Config(format!("{API_KEY_ENV} is not set")))?;
        Self::builder().api_key(key).build()
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    /// `GET /v2/models`.
    pub async fn list_models(&self) -> Result<Vec<ModelInfo>, SarvamError> {
        let resp = self
            .send_with_retry(|| self.http.get(self.url("/v2/models")).header(AUTH_HEADER, &self.api_key), None)
            .await?;
        let body = resp.text().await?;
        parse_model_list(&body).map_err(|e| SarvamError::Decode(format!("bad /v2/models body: {e}")))
    }

    /// Non-streaming `POST /v2/chat/completions`.
    pub async fn complete(&self, mut req: ChatRequest) -> Result<ChatCompletion, SarvamError> {
        req.stream = false;
        let resp = self.send_with_retry(|| self.chat_request(&req), None).await?;
        let body = resp.text().await?;
        serde_json::from_str(&body).map_err(|e| SarvamError::Decode(format!("bad completion body: {e}")))
    }

    /// Streaming `POST /v2/chat/completions`.
    ///
    /// Yields `TurnItem::Event` deltas, then `TurnItem::Complete` with the
    /// accumulated turn. When `cancel` fires the stream yields
    /// `Err(SarvamError::Cancelled)` and ends; the HTTP connection is dropped.
    pub fn stream_chat(
        &self,
        mut req: ChatRequest,
        cancel: CancellationToken,
    ) -> impl Stream<Item = Result<TurnItem, SarvamError>> + Send + 'static {
        req.stream = true;
        let this = self.clone();
        async_stream::try_stream! {
            let resp = this.send_with_retry(|| this.chat_request(&req), Some(&cancel)).await?;
            let inner = turn_stream(resp.bytes_stream());
            futures::pin_mut!(inner);
            loop {
                let next = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Some(Err(SarvamError::Cancelled)),
                    n = inner.next() => n,
                };
                match next {
                    Some(item) => yield item?,
                    None => break,
                }
            }
        }
    }

    /// `POST /speech-to-text`: transcribe (or translate) up to 30 seconds of audio.
    pub async fn speech_to_text(&self, req: &SpeechToTextRequest) -> Result<SpeechToTextResponse, SarvamError> {
        req.form()?;
        // A form is sent once, so each attempt builds its own (the audio bytes are shared, not copied).
        let make = || {
            let form = req.form().unwrap_or_else(|_| reqwest::multipart::Form::new());
            self.http.post(self.url("/speech-to-text")).header(AUTH_HEADER, &self.api_key).multipart(form)
        };
        self.post_and_decode("/speech-to-text", make).await
    }

    /// `POST /text-to-speech`. Use [`TextToSpeechResponse::decode`] for the audio bytes.
    pub async fn text_to_speech(&self, req: &TextToSpeechRequest) -> Result<TextToSpeechResponse, SarvamError> {
        req.check()?;
        self.post_json("/text-to-speech", req).await
    }

    /// `POST /translate`: translate short text.
    pub async fn translate(&self, req: &TranslateRequest) -> Result<TranslateResponse, SarvamError> {
        req.check()?;
        self.post_json("/translate", req).await
    }

    /// `POST /v2/systemone`: a probability for every option of every question.
    pub async fn decide(&self, req: &DecisionRequest) -> Result<DecisionResponse, SarvamError> {
        req.check()?;
        self.post_json("/v2/systemone", req).await
    }

    async fn post_json<B: serde::Serialize, T: serde::de::DeserializeOwned>(&self, path: &str, body: &B) -> Result<T, SarvamError> {
        self.post_and_decode(path, || self.http.post(self.url(path)).header(AUTH_HEADER, &self.api_key).json(body)).await
    }

    async fn post_and_decode<T, F>(&self, path: &str, make: F) -> Result<T, SarvamError>
    where
        T: serde::de::DeserializeOwned,
        F: Fn() -> reqwest::RequestBuilder,
    {
        let body = self.send_with_retry(make, None).await?.text().await?;
        serde_json::from_str(&body).map_err(|e| SarvamError::Decode(format!("bad {path} body: {e}")))
    }

    fn chat_request(&self, req: &ChatRequest) -> reqwest::RequestBuilder {
        self.http
            .post(self.url("/v2/chat/completions"))
            .header(AUTH_HEADER, &self.api_key)
            .json(req)
    }

    /// Send, mapping non-2xx statuses to errors before reading the body as
    /// data. Retries 429/503 up to `max_retries` times with jittered backoff.
    async fn send_with_retry<F>(
        &self,
        make: F,
        cancel: Option<&CancellationToken>,
    ) -> Result<reqwest::Response, SarvamError>
    where
        F: Fn() -> reqwest::RequestBuilder,
    {
        let never = CancellationToken::new();
        let cancel = cancel.unwrap_or(&never);
        let mut attempt = 0u32;
        loop {
            let resp = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(SarvamError::Cancelled),
                r = make().send() => r?,
            };
            let status = resp.status();
            if status.is_success() {
                return Ok(resp);
            }
            let body = resp.text().await.unwrap_or_default();
            let err = SarvamError::from_status(status.as_u16(), &body);
            if err.is_retryable() && attempt < self.max_retries {
                attempt += 1;
                let delay = jittered(self.retry_base_delay, attempt);
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(SarvamError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
                continue;
            }
            return Err(err);
        }
    }
}

/// `base * 2^(attempt-1)` plus up to 100% jitter.
fn jittered(base: Duration, attempt: u32) -> Duration {
    let exp = base.saturating_mul(1u32 << (attempt - 1).min(6));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let frac = f64::from(nanos % 1000) / 1000.0;
    exp + exp.mul_f64(frac)
}
