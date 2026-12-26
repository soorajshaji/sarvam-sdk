//! Stream one reply to the terminal.
//!
//! ```text
//! cargo run -p sarvam-mock            # terminal 1
//! $env:SARVAM_BASE_URL="http://127.0.0.1:8787"; $env:SARVAM_API_KEY="dev"
//! cargo run -p sarvam-sdk --example chat -- "नमस्ते"
//! ```
//! Optional env: `SARVAM_MODEL` (default sarvam-105b).

use std::io::Write;

use futures::StreamExt;
use sarvam_sdk::{ChatRequest, Message, SarvamClient, StreamEvent, TurnItem};
use tokio_util::sync::CancellationToken;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let prompt = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    let prompt = if prompt.is_empty() { "भारत की राजधानी क्या है?".to_string() } else { prompt };
    let model = std::env::var("SARVAM_MODEL").unwrap_or_else(|_| "sarvam-105b".into());
    let client = SarvamClient::from_env()?;

    let req = ChatRequest::new(model, vec![Message::user(prompt)], 2048);
    let stream = client.stream_chat(req, CancellationToken::new());
    futures::pin_mut!(stream);
    let mut out = std::io::stdout();
    let mut thinking = false;
    while let Some(item) = stream.next().await {
        match item? {
            TurnItem::Event(StreamEvent::ThinkingDelta(t)) => {
                if !thinking {
                    write!(out, "\x1b[2m")?;
                    thinking = true;
                }
                write!(out, "{t}")?;
            }
            TurnItem::Event(StreamEvent::TextDelta(t)) => {
                if thinking {
                    write!(out, "\x1b[0m\n\n")?;
                    thinking = false;
                }
                write!(out, "{t}")?;
            }
            TurnItem::Event(_) => {}
            TurnItem::Complete(turn) => {
                if thinking {
                    write!(out, "\x1b[0m")?;
                }
                writeln!(out, "\n\n[finish_reason={:?} usage={:?}]", turn.finish_reason, turn.usage)?;
            }
        }
        out.flush()?;
    }
    Ok(())
}
