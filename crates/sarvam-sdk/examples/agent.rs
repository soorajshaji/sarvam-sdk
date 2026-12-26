//! Agent loop with a local `get_current_time` tool.
//!
//! ```text
//! cargo run -p sarvam-mock
//! $env:SARVAM_BASE_URL="http://127.0.0.1:8787"; $env:SARVAM_API_KEY="dev"
//! cargo run -p sarvam-sdk --example agent -- "use tool get_current_time"
//! ```

use std::io::Write;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use sarvam_sdk::{Agent, Message, ReasoningSetting, RunOptions, SarvamClient, StreamEvent, Tool, ToolError, ToolRegistry};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct CurrentTime;

#[async_trait]
impl Tool for CurrentTime {
    fn name(&self) -> &str {
        "get_current_time"
    }
    fn description(&self) -> &str {
        "Get the current time in a fixed UTC offset (default IST, +05:30)."
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {
            "offset_minutes": {"type": "integer", "description": "UTC offset in minutes; IST is 330"}
        }})
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let offset = args.get("offset_minutes").and_then(Value::as_i64).unwrap_or(330);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| ToolError::execution(e.to_string()))?;
        let secs = (now.as_secs() as i64 + offset * 60).rem_euclid(86_400);
        Ok(format!(
            "{:02}:{:02}:{:02} (UTC{}{:02}:{:02})",
            secs / 3600,
            (secs / 60) % 60,
            secs % 60,
            if offset >= 0 { '+' } else { '-' },
            offset.abs() / 60,
            offset.abs() % 60
        ))
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let prompt = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let prompt = if prompt.is_empty() { "What time is it in IST? use tool get_current_time".into() } else { prompt };
    let client = SarvamClient::from_env()?;
    let tools = ToolRegistry::new().with(Arc::new(CurrentTime));
    let mut opts = RunOptions::new(std::env::var("SARVAM_MODEL").unwrap_or_else(|_| "sarvam-105b".into()), 2048);
    opts.reasoning = ReasoningSetting::Off;

    let (tx, mut rx) = mpsc::channel(64);
    let printer = tokio::spawn(async move {
        let mut out = std::io::stdout();
        while let Some(ev) = rx.recv().await {
            match ev {
                StreamEvent::TextDelta(t) => print!("{t}"),
                StreamEvent::ThinkingDelta(t) => print!("\x1b[2m{t}\x1b[0m"),
                StreamEvent::ToolCallStart { name, args, .. } => println!("\n[ToolCallStart] {name}({args})"),
                StreamEvent::ToolCallResult { output, is_error, .. } => {
                    println!("[ToolCallResult] error={is_error} {output}\n")
                }
                StreamEvent::Done { usage, finish_reason } => println!("\n[Done] {finish_reason:?} {usage:?}"),
                StreamEvent::Error { kind, message } => println!("\n[Error] {kind:?}: {message}"),
            }
            let _ = out.flush();
        }
    });
    let outcome = Agent::run(&client, &opts, vec![Message::user(prompt)], &tools, CancellationToken::new(), tx).await;
    printer.await?;
    println!("stop={:?}, {} new messages", outcome.stop, outcome.new_messages.len());
    Ok(())
}
