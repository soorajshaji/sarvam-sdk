//! The agent loop: `LLM -> tool_calls -> Tool::execute -> LLM`, until the
//! model answers without tools, the iteration cap is hit, the caller cancels,
//! or an error occurs.
//!
//! The loop streams [`StreamEvent`]s for the UI over an `mpsc` channel and
//! separately returns the messages to persist in [`RunOutcome::new_messages`].

use std::panic::AssertUnwindSafe;

use futures::{FutureExt, StreamExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::tool::{ToolError, ToolRegistry};
use crate::client::SarvamClient;
use crate::error::SarvamError;
use crate::models::{ChatRequest, Message, ReasoningSetting, StreamEvent, ToolCall, ToolChoice, Usage};
use crate::streaming::{parse_arguments, TurnItem, TurnResult};

/// Options for one agent run.
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub model: String,
    pub reasoning: ReasoningSetting,
    /// Sent with every request.
    pub max_tokens: u32,
    /// Maximum number of model calls in one run. Default 8.
    pub max_iterations: u32,
    pub temperature: Option<f32>,
    pub tool_choice: Option<ToolChoice>,
    pub parallel_tool_calls: Option<bool>,
}

impl RunOptions {
    pub fn new(model: impl Into<String>, max_tokens: u32) -> Self {
        RunOptions {
            model: model.into(),
            reasoning: ReasoningSetting::Default,
            max_tokens,
            max_iterations: 8,
            temperature: None,
            tool_choice: None,
            parallel_tool_calls: None,
        }
    }
}

/// Why the run stopped.
#[derive(Debug)]
pub enum StopReason {
    /// The model answered without requesting tools.
    Finished,
    Cancelled,
    MaxIterations,
    Failed(SarvamError),
}

impl StopReason {
    pub fn is_finished(&self) -> bool {
        matches!(self, StopReason::Finished)
    }
}

/// Result of [`Agent::run`].
#[derive(Debug)]
pub struct RunOutcome {
    /// Messages produced by the run, in order: assistant turns (with
    /// `tool_calls`) followed by one `Tool` message per call. On cancel or
    /// failure the partial assistant text (if any) is the last message. Every
    /// assistant `tool_calls` entry always has a matching `Tool` message.
    pub new_messages: Vec<Message>,
    /// Usage summed over every model call.
    pub usage: Usage,
    pub stop: StopReason,
    /// `finish_reason` of the last model call.
    pub finish_reason: Option<String>,
}

/// Stateless agent runner.
pub struct Agent;

impl Agent {
    /// Run the loop. Sends exactly one `StreamEvent::Done` at the end (after
    /// an `Error` event on failure). A closed `events` receiver does not stop
    /// the run; use `cancel` for that.
    pub async fn run(
        client: &SarvamClient,
        opts: &RunOptions,
        history: Vec<Message>,
        tools: &ToolRegistry,
        cancel: CancellationToken,
        events: mpsc::Sender<StreamEvent>,
    ) -> RunOutcome {
        let mut run = Run { events, new_messages: Vec::new(), usage: Usage::default(), any_usage: false, finish_reason: None };
        let stop = run.drive(client, opts, history, tools, &cancel).await;
        if let StopReason::Failed(e) = &stop {
            run.emit(StreamEvent::error(e)).await;
        }
        let usage = run.any_usage.then(|| run.usage.clone());
        run.emit(StreamEvent::Done { usage, finish_reason: run.finish_reason.clone() }).await;
        RunOutcome { new_messages: run.new_messages, usage: run.usage, stop, finish_reason: run.finish_reason }
    }
}

struct Run {
    events: mpsc::Sender<StreamEvent>,
    new_messages: Vec<Message>,
    usage: Usage,
    any_usage: bool,
    finish_reason: Option<String>,
}

impl Run {
    async fn emit(&self, e: StreamEvent) {
        let _ = self.events.send(e).await;
    }

    fn push_partial(&mut self, content: String, reasoning: String) {
        if !content.is_empty() || !reasoning.is_empty() {
            self.new_messages.push(Message::Assistant {
                content: (!content.is_empty()).then_some(content),
                reasoning_content: (!reasoning.is_empty()).then_some(reasoning),
                tool_calls: None,
            });
        }
    }

    async fn drive(
        &mut self,
        client: &SarvamClient,
        opts: &RunOptions,
        mut messages: Vec<Message>,
        tools: &ToolRegistry,
        cancel: &CancellationToken,
    ) -> StopReason {
        let definitions = (!tools.is_empty()).then(|| tools.definitions());
        for _ in 0..opts.max_iterations.max(1) {
            if cancel.is_cancelled() {
                return StopReason::Cancelled;
            }
            let mut req = ChatRequest::new(&opts.model, messages.clone(), opts.max_tokens);
            req.reasoning_effort = opts.reasoning;
            req.temperature = opts.temperature;
            if definitions.is_some() {
                req.tools = definitions.clone();
                req.tool_choice = opts.tool_choice.clone();
                req.parallel_tool_calls = opts.parallel_tool_calls;
            }

            // ---- stream one model turn ----
            let stream = client.stream_chat(req, cancel.clone());
            futures::pin_mut!(stream);
            let (mut partial_text, mut partial_reasoning) = (String::new(), String::new());
            let mut turn: Option<TurnResult> = None;
            while let Some(item) = stream.next().await {
                match item {
                    Ok(TurnItem::Event(e)) => {
                        match &e {
                            StreamEvent::TextDelta(t) => partial_text.push_str(t),
                            StreamEvent::ThinkingDelta(t) => partial_reasoning.push_str(t),
                            _ => {}
                        }
                        self.emit(e).await;
                    }
                    Ok(TurnItem::Complete(t)) => turn = Some(t),
                    Err(SarvamError::Cancelled) => {
                        self.push_partial(partial_text, partial_reasoning);
                        return StopReason::Cancelled;
                    }
                    Err(e) => {
                        self.push_partial(partial_text, partial_reasoning);
                        return StopReason::Failed(e);
                    }
                }
            }
            let Some(turn) = turn else {
                self.push_partial(partial_text, partial_reasoning);
                return StopReason::Failed(SarvamError::Decode("stream ended without a result".into()));
            };
            if let Some(u) = &turn.usage {
                self.usage.accumulate(u);
                self.any_usage = true;
            }
            self.finish_reason = turn.finish_reason.clone();

            let content = (!turn.content.is_empty()).then(|| turn.content.clone());
            let reasoning = (!turn.reasoning.is_empty()).then(|| turn.reasoning.clone());
            if turn.tool_calls.is_empty() {
                let msg = Message::Assistant { content, reasoning_content: reasoning, tool_calls: None };
                self.new_messages.push(msg);
                return StopReason::Finished;
            }

            // ---- execute tool calls concurrently ----
            let assistant = Message::Assistant {
                content,
                reasoning_content: reasoning,
                tool_calls: Some(turn.tool_calls.clone()),
            };
            self.new_messages.push(assistant.clone());
            messages.push(assistant);

            let calls = turn.tool_calls.clone();
            let futs = calls.iter().map(|tc| execute_call(tools, tc));
            let results = tokio::select! {
                biased;
                _ = cancel.cancelled() => None,
                r = futures::future::join_all(futs) => Some(r),
            };
            let cancelled = results.is_none();
            let results = results.unwrap_or_else(|| {
                calls.iter().map(|_| Err(ToolError::execution("cancelled before the tool finished"))).collect()
            });
            for (tc, res) in calls.iter().zip(results) {
                let (output, is_error) = match res {
                    Ok(out) => (out, false),
                    Err(e) => (format!("Error: {e}"), true),
                };
                self.emit(StreamEvent::ToolCallResult { id: tc.id.clone(), output: output.clone(), is_error }).await;
                let msg = Message::tool(tc.id.clone(), output);
                self.new_messages.push(msg.clone());
                messages.push(msg);
            }
            if cancelled {
                return StopReason::Cancelled;
            }
        }
        StopReason::MaxIterations
    }
}

async fn execute_call(tools: &ToolRegistry, tc: &ToolCall) -> Result<String, ToolError> {
    let Some(tool) = tools.get(&tc.function.name) else {
        return Err(ToolError::Unknown(tc.function.name.clone()));
    };
    let args = parse_arguments(&tc.function.arguments).map_err(ToolError::InvalidArguments)?;
    match AssertUnwindSafe(tool.execute_call(&tc.id, args)).catch_unwind().await {
        Ok(r) => r,
        Err(panic) => {
            let msg = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".into());
            Err(ToolError::execution(format!("tool panicked: {msg}")))
        }
    }
}
