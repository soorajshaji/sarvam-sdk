//! Mock of Sarvam's `/v2` chat API.
//!
//! Behaviour (deterministic, for demos and tests):
//! - `GET /v2/models`: four models mirroring the real catalogue shape.
//! - `POST /v2/chat/completions`:
//!   - missing `api-subscription-key` or the key `bad` -> 403
//!   - unknown model -> 404
//!   - last user message `!quota` -> 402, `!overload` -> 503, `!ratelimit` -> 429
//!   - `tools` present, last message is a user message that mentions a tool
//!     name (or says "use tool") -> streams a tool call with fragmented args
//!   - last message is a `tool` result -> summarizes the tool output
//!   - prompt contains "html" -> replies with an html code block
//!   - `!long` -> a long reply (useful for testing Stop)
//!   - otherwise -> reasoning deltas (if reasoning is on), then the reply word by word
//!   - `max_tokens` caps the reply (one word = one token); `finish_reason: "length"`

use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::Stream;
use serde_json::{json, Value};

#[derive(Debug, Clone)]
pub struct MockConfig {
    /// Delay between streamed chunks.
    pub latency_ms: u64,
}

impl Default for MockConfig {
    fn default() -> Self {
        MockConfig { latency_ms: 40 }
    }
}

#[derive(Clone)]
struct AppState {
    cfg: MockConfig,
    requests: Arc<Mutex<Vec<Value>>>,
}

/// Build the router.
pub fn router(cfg: MockConfig) -> Router {
    router_with_log(cfg, Arc::new(Mutex::new(Vec::new())))
}

fn router_with_log(cfg: MockConfig, requests: Arc<Mutex<Vec<Value>>>) -> Router {
    Router::new()
        .route("/v2/models", get(models))
        .route("/v2/chat/completions", post(chat))
        .with_state(AppState { cfg, requests })
}

/// A running in-process mock (for tests). Dropping it does not stop the
/// server; it lives until the runtime shuts down.
pub struct MockServer {
    pub base_url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl MockServer {
    /// Bind to a random local port and serve in the background.
    pub async fn start(cfg: MockConfig) -> MockServer {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("bind mock");
        let addr = listener.local_addr().expect("addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let app = router_with_log(cfg, requests.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        MockServer { base_url: format!("http://{addr}"), requests }
    }

    /// Bodies of every chat request received so far.
    pub fn chat_requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

// ---------------------------------------------------------------------------
// Models
// ---------------------------------------------------------------------------

pub fn model_catalog() -> Value {
    let pricing = json!({"currency":"INR","unit":"per_1m_tokens","input":0.0,"output":0.0});
    json!({
        "object": "list",
        "data": [
            {
                "id": "sarvam-105b", "object": "model", "owned_by": "sarvam", "type": "chat",
                "display_name": "Sarvam 105B", "status": "ga", "supports_tools": true,
                "context_length": 131072, "endpoints": ["/v2/chat/completions"],
                "reasoning": {"can_disable": true, "default_on": true,
                              "efforts": ["none","low","medium","high","max"], "default_effort": "medium"},
                "default_parameters": {"temperature": 1.0, "top_p": 1.0, "max_tokens": 8192},
                "pricing": pricing
            },
            {
                "id": "sarvam-105b-conversations", "object": "model", "owned_by": "sarvam", "type": "chat",
                "display_name": "Sarvam 105B Conversations", "status": "ga", "supports_tools": true,
                "context_length": 32768, "endpoints": ["/v2/chat/completions"],
                "reasoning": null,
                "default_parameters": {"temperature": 0.6, "top_p": 1.0, "max_tokens": 4096},
                "pricing": pricing
            },
            {
                "id": "glm5.3", "object": "model", "owned_by": "open-source", "type": "chat",
                "display_name": "GLM 5.3", "status": "ga", "supports_tools": true,
                "context_length": 1048576, "endpoints": ["/v2/chat/completions", "/v2/responses"],
                "reasoning": {"can_disable": false, "default_on": true,
                              "efforts": ["low","high","max"], "default_effort": "max"},
                "default_parameters": {"temperature": 1.0, "top_p": 0.95, "max_tokens": 32768},
                "pricing": pricing
            },
            {
                "id": "gemma4", "object": "model", "owned_by": "open-source", "type": "chat",
                "display_name": "Gemma 4 31B", "status": "ga", "supports_tools": true,
                "context_length": 262144, "endpoints": ["/v2/chat/completions", "/v2/responses"],
                "reasoning": null,
                "default_parameters": {"temperature": 1.0, "top_p": 0.95, "max_tokens": 8192},
                "pricing": pricing
            }
        ]
    })
}

async fn models() -> Json<Value> {
    Json(model_catalog())
}

// ---------------------------------------------------------------------------
// Chat
// ---------------------------------------------------------------------------

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let body = json!({"error": {"message": message, "code": code, "request_id": "mock_00000000"}});
    (status, Json(body)).into_response()
}

/// What the mock decided to reply with.
enum Reply {
    Text { reasoning: Option<String>, text: String },
    ToolCall { name: String, args: String },
}

async fn chat(State(st): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let key = headers.get("api-subscription-key").and_then(|v| v.to_str().ok()).unwrap_or("").trim();
    if key.is_empty() || key == "bad" {
        return error(StatusCode::FORBIDDEN, "invalid_api_key_error", "Invalid API subscription key");
    }
    let req: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_request_error", &format!("invalid JSON: {e}")),
    };
    st.requests.lock().unwrap().push(req.clone());

    let model = req["model"].as_str().unwrap_or_default().to_string();
    if !model_catalog()["data"].as_array().unwrap().iter().any(|m| m["id"] == model) {
        return error(StatusCode::NOT_FOUND, "not_found_error", &format!("Model '{model}' not found"));
    }
    let Some(messages) = req["messages"].as_array().filter(|m| !m.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "invalid_request_error", "messages must be a non-empty list");
    };
    if req.get("n").and_then(Value::as_u64).is_some_and(|n| n > 1) {
        return error(StatusCode::BAD_REQUEST, "invalid_request_error", "'n' must be at most 1.");
    }

    let last = messages.last().unwrap();
    let prompt = last_user_text(messages);
    match prompt.trim() {
        "!quota" => return error(StatusCode::PAYMENT_REQUIRED, "insufficient_quota_error", "Insufficient credits"),
        "!overload" => return error(StatusCode::SERVICE_UNAVAILABLE, "model_overloaded", "Model is overloaded, retry later"),
        "!ratelimit" => return error(StatusCode::TOO_MANY_REQUESTS, "rate_limit_exceeded_error", "Rate limit exceeded"),
        _ => {}
    }

    let reply = decide_reply(&req, &model, messages, last, &prompt);
    let max_tokens = req["max_tokens"].as_u64().unwrap_or(2048) as usize;
    let stream = req["stream"].as_bool().unwrap_or(false);
    if stream {
        sse_response(reply, model, max_tokens, st.cfg.latency_ms).into_response()
    } else {
        json_response(reply, &model, max_tokens).into_response()
    }
}

fn content_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn last_user_text(messages: &[Value]) -> String {
    messages
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .map(|m| content_text(&m["content"]))
        .unwrap_or_default()
}

fn reasoning_on(model: &str, req: &Value) -> bool {
    let effort = req.get("reasoning_effort");
    let explicit_off = matches!(effort, Some(Value::Null)) || effort.and_then(Value::as_str) == Some("none");
    match model {
        "sarvam-105b" => !explicit_off,
        "glm5.3" => true,
        "gemma4" => effort.and_then(Value::as_str).is_some_and(|e| e != "none"),
        _ => false,
    }
}

fn decide_reply(req: &Value, model: &str, messages: &[Value], last: &Value, prompt: &str) -> Reply {
    let reasoning = reasoning_on(model, req);
    let think = |s: &str| if reasoning { Some(s.to_string()) } else { None };

    // A tool result came back: summarize it.
    if last["role"] == "tool" {
        let call_id = last["tool_call_id"].as_str().unwrap_or_default();
        let name = messages
            .iter()
            .filter_map(|m| m["tool_calls"].as_array())
            .flatten()
            .find(|tc| tc["id"] == call_id)
            .and_then(|tc| tc["function"]["name"].as_str())
            .unwrap_or("the tool");
        let output = content_text(&last["content"]);
        return Reply::Text {
            reasoning: think("The tool returned a result. I will summarize it for the user."),
            text: format!("The tool `{name}` returned:\n\n> {output}\n\nThat completes the request."),
        };
    }

    // Maybe call a tool.
    if let Some(tools) = req["tools"].as_array().filter(|t| !t.is_empty()) {
        if last["role"] == "user" {
            let lower = prompt.to_lowercase();
            let short = |full: &str| full.rsplit("__").next().unwrap_or(full).to_lowercase();
            let mentioned = tools.iter().find(|t| {
                let n = t["function"]["name"].as_str().unwrap_or_default();
                !n.is_empty() && (lower.contains(&n.to_lowercase()) || contains_word(&lower, &short(n)))
            });
            let chosen = mentioned.or_else(|| lower.contains("use tool").then(|| &tools[0]));
            if let Some(tool) = chosen {
                let name = tool["function"]["name"].as_str().unwrap_or("tool").to_string();
                let args = build_args(&tool["function"]["parameters"], prompt, &short(&name));
                return Reply::ToolCall { name, args: args.to_string() };
            }
        }
    }

    if prompt.to_lowercase().contains("html") {
        return Reply::Text {
            reasoning: think("The user wants an HTML artifact. I will write a small self-contained page."),
            text: format!("Here is a self-contained page with a bouncing ball:\n\n```html\n{BOUNCING_BALL_HTML}\n```\n\nOpen the preview to see it run."),
        };
    }

    if prompt.trim() == "!long" {
        let para = "Monsoon clouds gather over the Western Ghats, and the first rains bring relief to farmers across the Deccan plateau.";
        let text = (1..=12).map(|i| format!("{i}. {para}")).collect::<Vec<_>>().join("\n\n");
        return Reply::Text { reasoning: think("A long answer was requested."), text };
    }

    Reply::Text {
        reasoning: think(&format!(
            "The user said \"{}\". This is the mock server, so I will reply with a canned answer that echoes the prompt.",
            prompt.chars().take(80).collect::<String>()
        )),
        text: format!(
            "This is a **mock** reply from `sarvam-mock` (model `{model}`).\n\nYou said: \"{prompt}\"\n\n- Streaming works\n- Markdown renders\n- Try `use tool echo hello`, `make an html bouncing ball` or `!quota`"
        ),
    }
}

fn contains_word(haystack: &str, word: &str) -> bool {
    !word.is_empty()
        && haystack
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
            .any(|w| w == word)
}

/// Build plausible arguments from a JSON schema. String properties get the
/// prompt text after the tool name (e.g. "use tool echo hello" -> "hello").
fn build_args(schema: &Value, prompt: &str, short_name: &str) -> Value {
    let lower = prompt.to_lowercase();
    let after = lower
        .find(short_name)
        .map(|i| prompt[i + short_name.len()..].trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| prompt.trim().to_string());
    let mut out = serde_json::Map::new();
    let mut n = 2;
    if let Some(props) = schema["properties"].as_object() {
        for (k, p) in props {
            let v = match p["type"].as_str().unwrap_or("string") {
                "string" => p["enum"].as_array().and_then(|e| e.first().cloned()).unwrap_or(json!(after)),
                "integer" | "number" => {
                    n += 1;
                    json!(n - 1)
                }
                "boolean" => json!(true),
                "array" => json!([]),
                "object" => json!({}),
                _ => Value::Null,
            };
            out.insert(k.clone(), v);
        }
    }
    Value::Object(out)
}

fn words(s: &str) -> Vec<String> {
    // Split after spaces/newlines, keeping separators, so joining restores the text.
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in s.chars() {
        cur.push(ch);
        if ch == ' ' || ch == '\n' {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Unique tool-call ids, so history never has duplicates across turns.
fn next_call_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    format!("call_mock_{pid:x}_{n}")
}

fn split_fragments(s: &str, parts: usize) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let size = chars.len().div_ceil(parts.max(1)).max(1);
    chars.chunks(size).map(|c| c.iter().collect()).collect()
}

fn chunk(id: &str, model: &str, delta: Value, finish: Option<&str>) -> Value {
    json!({
        "id": id, "object": "chat.completion.chunk", "created": 1_735_689_600, "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]
    })
}

fn usage(prompt: usize, completion: usize, reasoning: usize) -> Value {
    json!({
        "prompt_tokens": prompt, "completion_tokens": completion, "total_tokens": prompt + completion,
        "completion_tokens_details": {"reasoning_tokens": reasoning}
    })
}

fn sse_response(
    reply: Reply,
    model: String,
    max_tokens: usize,
    latency_ms: u64,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let id = "chatcmpl-mock".to_string();
    let delay = Duration::from_millis(latency_ms);
    let stream = async_stream::stream! {
        let mut budget = max_tokens;
        let mut completion = 0usize;
        let mut reasoning_tokens = 0usize;
        let mut finish = "stop";
        let mut first = true;
        let mut role = || if std::mem::take(&mut first) { json!("assistant") } else { Value::Null };
        match reply {
            Reply::Text { reasoning, text } => {
                if let Some(r) = reasoning {
                    for w in words(&r) {
                        if budget == 0 { finish = "length"; break; }
                        budget -= 1; completion += 1; reasoning_tokens += 1;
                        tokio::time::sleep(delay).await;
                        yield Ok(Event::default().data(chunk(&id, &model, json!({"role": role(), "reasoning_content": w}), None).to_string()));
                    }
                }
                if finish != "length" {
                    for w in words(&text) {
                        if budget == 0 { finish = "length"; break; }
                        budget -= 1; completion += 1;
                        tokio::time::sleep(delay).await;
                        yield Ok(Event::default().data(chunk(&id, &model, json!({"role": role(), "content": w}), None).to_string()));
                    }
                }
            }
            Reply::ToolCall { name, args } => {
                finish = "tool_calls";
                let call_id = next_call_id();
                tokio::time::sleep(delay).await;
                yield Ok(Event::default().data(chunk(&id, &model, json!({
                    "role": role(), "content": null,
                    "tool_calls": [{"index": 0, "id": call_id, "type": "function", "function": {"name": name, "arguments": ""}}]
                }), None).to_string()));
                for frag in split_fragments(&args, 4) {
                    completion += 1;
                    tokio::time::sleep(delay).await;
                    yield Ok(Event::default().data(chunk(&id, &model, json!({
                        "tool_calls": [{"index": 0, "function": {"arguments": frag}}]
                    }), None).to_string()));
                }
            }
        }
        tokio::time::sleep(delay).await;
        yield Ok(Event::default().data(chunk(&id, &model, json!({}), Some(finish)).to_string()));
        let final_chunk = json!({
            "id": id, "object": "chat.completion.chunk", "created": 1_735_689_600, "model": model,
            "choices": [], "usage": usage(10, completion, reasoning_tokens)
        });
        yield Ok(Event::default().data(final_chunk.to_string()));
        yield Ok(Event::default().data("[DONE]"));
    };
    Sse::new(stream)
}

fn json_response(reply: Reply, model: &str, max_tokens: usize) -> Json<Value> {
    let (message, finish, completion) = match reply {
        Reply::Text { reasoning, text } => {
            let w = words(&text);
            let n = w.len().min(max_tokens);
            let finish = if n < w.len() { "length" } else { "stop" };
            (
                json!({"role": "assistant", "content": w[..n].concat(), "reasoning_content": reasoning}),
                finish,
                n,
            )
        }
        Reply::ToolCall { name, args } => (
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": next_call_id(), "type": "function", "function": {"name": name, "arguments": args}}
            ]}),
            "tool_calls",
            4,
        ),
    };
    Json(json!({
        "id": "chatcmpl-mock", "object": "chat.completion", "created": 1_735_689_600, "model": model,
        "choices": [{"index": 0, "finish_reason": finish, "message": message}],
        "usage": usage(10, completion, 0)
    }))
}

pub const BOUNCING_BALL_HTML: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<style>
  html, body { margin: 0; height: 100%; background: #0f172a; overflow: hidden; }
  #ball { position: absolute; width: 48px; height: 48px; border-radius: 50%;
          background: radial-gradient(circle at 30% 30%, #fde68a, #f97316); }
  p { position: absolute; bottom: 8px; width: 100%; text-align: center;
      color: #94a3b8; font: 14px system-ui, sans-serif; }
</style>
</head>
<body>
<div id="ball"></div>
<p>Bouncing ball (sandboxed preview)</p>
<script>
  const ball = document.getElementById('ball');
  let x = 40, y = 40, vx = 3.2, vy = 2.4;
  function step() {
    const w = innerWidth - 48, h = innerHeight - 48;
    x += vx; y += vy;
    if (x < 0 || x > w) { vx = -vx; x = Math.max(0, Math.min(w, x)); }
    if (y < 0 || y > h) { vy = -vy; y = Math.max(0, Math.min(h, y)); }
    ball.style.transform = `translate(${x}px, ${y}px)`;
    requestAnimationFrame(step);
  }
  step();
</script>
</body>
</html>"#;
