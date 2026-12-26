//! SSE parsing for streamed chat completions.
//!
//! Two layers:
//! - [`SseDecoder`] splits raw bytes into SSE `data:` payloads. It buffers
//!   bytes (not text) and decodes UTF-8 only once a frame is complete, so a
//!   multi-byte character split across network chunks is never corrupted.
//! - [`TurnAccumulator`] turns `chat.completion.chunk` payloads into
//!   [`StreamEvent`]s and accumulates the finished [`TurnResult`], including
//!   tool calls whose `arguments` arrive in fragments keyed by `index`.

use std::collections::BTreeMap;

use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::Value;

use crate::error::SarvamError;
use crate::models::{ChatChunk, StreamEvent, ToolCall, Usage};

// ---------------------------------------------------------------------------
// SSE framing
// ---------------------------------------------------------------------------

/// Incremental SSE frame decoder.
#[derive(Debug, Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed bytes; returns the `data` payload of every completed event.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, SarvamError> {
        self.buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        while let Some((end, sep_len)) = find_frame_end(&self.buf) {
            let frame: Vec<u8> = self.buf.drain(..end + sep_len).take(end).collect();
            if let Some(data) = parse_frame(&frame)? {
                out.push(data);
            }
        }
        Ok(out)
    }

    /// Flush a trailing frame that was not terminated by a blank line.
    pub fn finish(&mut self) -> Result<Option<String>, SarvamError> {
        if self.buf.iter().all(|b| b.is_ascii_whitespace()) {
            self.buf.clear();
            return Ok(None);
        }
        let frame = std::mem::take(&mut self.buf);
        parse_frame(&frame)
    }
}

/// Find the first blank-line frame separator. Returns (frame_len, sep_len).
fn find_frame_end(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i < buf.len() {
        if buf[i] == b'\n' {
            if buf.get(i + 1) == Some(&b'\n') {
                return Some((i, 2));
            }
            if buf.get(i + 1) == Some(&b'\r') && buf.get(i + 2) == Some(&b'\n') {
                return Some((i, 3));
            }
        }
        i += 1;
    }
    None
}

/// Parse one SSE frame. Returns joined `data:` lines, or `None` for frames
/// without data (comments, keep-alives, `event:`-only frames).
fn parse_frame(frame: &[u8]) -> Result<Option<String>, SarvamError> {
    let text = std::str::from_utf8(frame)
        .map_err(|e| SarvamError::Decode(format!("invalid UTF-8 in SSE frame: {e}")))?;
    let mut data: Option<String> = None;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        if field == "data" {
            match &mut data {
                Some(d) => {
                    d.push('\n');
                    d.push_str(value);
                }
                None => data = Some(value.to_string()),
            }
        }
    }
    Ok(data)
}

// ---------------------------------------------------------------------------
// Turn accumulation
// ---------------------------------------------------------------------------

/// Everything one model turn produced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TurnResult {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<Usage>,
    pub finish_reason: Option<String>,
}

impl TurnResult {
    /// Each tool call with its arguments parsed as JSON, or the parse error.
    pub fn parsed_tool_calls(&self) -> Vec<(ToolCall, Result<Value, String>)> {
        self.tool_calls
            .iter()
            .map(|tc| (tc.clone(), parse_arguments(&tc.function.arguments)))
            .collect()
    }
}

/// Parse tool-call arguments. An empty string means "no arguments" (`{}`).
pub fn parse_arguments(raw: &str) -> Result<Value, String> {
    if raw.trim().is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    serde_json::from_str(raw).map_err(|e| format!("tool arguments are not valid JSON: {e}"))
}

#[derive(Debug, Default)]
struct PartialToolCall {
    id: Option<String>,
    name: String,
    arguments: String,
}

/// Accumulates one turn from `chat.completion.chunk` payloads.
#[derive(Debug, Default)]
pub struct TurnAccumulator {
    content: String,
    reasoning: String,
    tool_calls: BTreeMap<u32, PartialToolCall>,
    usage: Option<Usage>,
    finish_reason: Option<String>,
    done: bool,
}

impl TurnAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// True once `data: [DONE]` was seen.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Text accumulated so far (used to keep partial replies on cancel).
    pub fn partial_content(&self) -> &str {
        &self.content
    }

    pub fn partial_reasoning(&self) -> &str {
        &self.reasoning
    }

    /// Process one SSE `data` payload, returning delta events to forward.
    pub fn on_data(&mut self, data: &str) -> Result<Vec<StreamEvent>, SarvamError> {
        let data = data.trim();
        if data.is_empty() || self.done {
            return Ok(Vec::new());
        }
        if data == "[DONE]" {
            self.done = true;
            return Ok(Vec::new());
        }
        let chunk: ChatChunk = serde_json::from_str(data)
            .map_err(|e| SarvamError::Decode(format!("bad stream chunk: {e}: {}", truncate(data, 200))))?;

        let mut events = Vec::new();
        if let Some(u) = chunk.usage {
            self.usage = Some(u);
        }
        // Only `n = 1` is supported by the API; take choice 0.
        if let Some(choice) = chunk.choices.into_iter().find(|c| c.index == 0) {
            let d = choice.delta;
            if let Some(r) = d.reasoning_content.filter(|s| !s.is_empty()) {
                self.reasoning.push_str(&r);
                events.push(StreamEvent::ThinkingDelta(r));
            }
            if let Some(c) = d.content.filter(|s| !s.is_empty()) {
                self.content.push_str(&c);
                events.push(StreamEvent::TextDelta(c));
            }
            for tc in d.tool_calls.unwrap_or_default() {
                let p = self.tool_calls.entry(tc.index).or_default();
                if let Some(id) = tc.id.filter(|s| !s.is_empty()) {
                    p.id = Some(id);
                }
                if let Some(f) = tc.function {
                    if let Some(n) = f.name {
                        p.name.push_str(&n);
                    }
                    if let Some(a) = f.arguments {
                        p.arguments.push_str(&a);
                    }
                }
            }
            if let Some(fr) = choice.finish_reason {
                self.finish_reason = Some(fr);
            }
        }
        Ok(events)
    }

    /// Finish the turn. Fails with `Decode("stream truncated")` if the stream
    /// ended with neither `[DONE]` nor a `finish_reason`.
    pub fn finish(self) -> Result<TurnResult, SarvamError> {
        if !self.done && self.finish_reason.is_none() {
            return Err(SarvamError::Decode("stream truncated".into()));
        }
        let tool_calls = self
            .tool_calls
            .into_iter()
            .map(|(index, p)| ToolCall::new(p.id.unwrap_or_else(|| format!("call_{index}")), p.name, p.arguments))
            .collect();
        Ok(TurnResult {
            content: self.content,
            reasoning: self.reasoning,
            tool_calls,
            usage: self.usage,
            finish_reason: self.finish_reason,
        })
    }
}

/// `ToolCallStart` events for a finished turn. Arguments that fail to parse
/// are passed through as the raw string; the agent reports them as errors.
pub fn tool_call_start_events(turn: &TurnResult) -> Vec<StreamEvent> {
    turn.parsed_tool_calls()
        .into_iter()
        .map(|(tc, parsed)| StreamEvent::ToolCallStart {
            id: tc.id,
            name: tc.function.name,
            args: parsed.unwrap_or(Value::String(tc.function.arguments)),
        })
        .collect()
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

// ---------------------------------------------------------------------------
// Stream adapter
// ---------------------------------------------------------------------------

/// Item yielded while one turn streams.
#[derive(Debug, Clone, PartialEq)]
pub enum TurnItem {
    /// `ThinkingDelta` / `TextDelta` while streaming, then one
    /// `ToolCallStart` per tool call right before `Complete`.
    Event(StreamEvent),
    /// The turn finished. Always the last item on success.
    Complete(TurnResult),
}

/// Turn a byte stream (e.g. a `reqwest` response body) into [`TurnItem`]s.
pub fn turn_stream<S, E>(bytes: S) -> impl Stream<Item = Result<TurnItem, SarvamError>> + Send
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: Into<SarvamError> + Send + 'static,
{
    async_stream::try_stream! {
        let mut decoder = SseDecoder::new();
        let mut acc = TurnAccumulator::new();
        futures::pin_mut!(bytes);
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk.map_err(Into::into)?;
            for data in decoder.push(&chunk)? {
                for ev in acc.on_data(&data)? {
                    yield TurnItem::Event(ev);
                }
            }
            if acc.is_done() {
                break;
            }
        }
        if !acc.is_done() {
            if let Some(data) = decoder.finish()? {
                for ev in acc.on_data(&data)? {
                    yield TurnItem::Event(ev);
                }
            }
        }
        let turn = acc.finish()?;
        for ev in tool_call_start_events(&turn) {
            yield TurnItem::Event(ev);
        }
        yield TurnItem::Complete(turn);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_handles_crlf_comments_and_multiline() {
        let mut d = SseDecoder::new();
        let out = d.push(b": keep-alive\r\n\r\ndata: a\r\ndata: b\r\n\r\nevent: x\n\n").unwrap();
        assert_eq!(out, vec!["a\nb".to_string()]);
    }

    #[test]
    fn decoder_flushes_unterminated_frame() {
        let mut d = SseDecoder::new();
        assert!(d.push(b"data: [DONE]").unwrap().is_empty());
        assert_eq!(d.finish().unwrap().as_deref(), Some("[DONE]"));
    }
}
