//! Task 4: agent loop against sarvam-mock (in-process) and wiremock.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sarvam_sdk::*;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

struct FnTool {
    name: &'static str,
    f: fn(Value) -> Result<String, ToolError>,
    delay: Duration,
}

#[async_trait]
impl Tool for FnTool {
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "test tool"
    }
    fn parameters_schema(&self) -> Value {
        json!({"type": "object", "properties": {"text": {"type": "string"}}})
    }
    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        tokio::time::sleep(self.delay).await;
        (self.f)(args)
    }
}

fn tool(name: &'static str, f: fn(Value) -> Result<String, ToolError>) -> Arc<dyn Tool> {
    Arc::new(FnTool { name, f, delay: Duration::ZERO })
}

fn client(base: &str) -> SarvamClient {
    SarvamClient::builder().api_key("dev").base_url(base).build().unwrap()
}

fn opts() -> RunOptions {
    let mut o = RunOptions::new("sarvam-105b", 512);
    o.reasoning = ReasoningSetting::Off;
    o
}

/// Run and collect every event.
async fn run(
    c: &SarvamClient,
    o: &RunOptions,
    prompt: &str,
    reg: &ToolRegistry,
    cancel: CancellationToken,
) -> (RunOutcome, Vec<StreamEvent>) {
    let (tx, mut rx) = mpsc::channel(1024);
    let outcome = Agent::run(c, o, vec![Message::user(prompt)], reg, cancel, tx).await;
    let mut events = Vec::new();
    while let Ok(e) = rx.try_recv() {
        events.push(e);
    }
    (outcome, events)
}

fn done_count(events: &[StreamEvent]) -> usize {
    events.iter().filter(|e| matches!(e, StreamEvent::Done { .. })).count()
}

async fn mock(latency: u64) -> sarvam_mock::MockServer {
    sarvam_mock::MockServer::start(sarvam_mock::MockConfig { latency_ms: latency }).await
}

#[tokio::test]
async fn text_only_run() {
    let m = mock(0).await;
    let (out, events) = run(&client(&m.base_url), &opts(), "hello", &ToolRegistry::new(), CancellationToken::new()).await;
    assert!(out.stop.is_finished());
    assert_eq!(out.new_messages.len(), 1);
    assert!(matches!(&out.new_messages[0], Message::Assistant { content: Some(c), tool_calls: None, .. } if c.contains("hello")));
    assert_eq!(done_count(&events), 1);
    assert!(matches!(events.last(), Some(StreamEvent::Done { .. })));
    // Empty registry: `tools` must be omitted.
    assert!(m.chat_requests()[0].get("tools").is_none());
}

#[tokio::test]
async fn one_tool_round_trip_orders_messages_and_ids() {
    let m = mock(0).await;
    let reg = ToolRegistry::new().with(tool("echo", |a| Ok(format!("echoed: {}", a["text"].as_str().unwrap_or("")))));
    let (out, events) = run(&client(&m.base_url), &opts(), "use tool echo hello", &reg, CancellationToken::new()).await;
    assert!(out.stop.is_finished(), "{:?}", out.stop);
    assert_eq!(out.new_messages.len(), 3, "{:#?}", out.new_messages);

    let Message::Assistant { content: None, tool_calls: Some(calls), .. } = &out.new_messages[0] else {
        panic!("first must be assistant tool call: {:?}", out.new_messages[0]);
    };
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "echo");
    let Message::Tool { tool_call_id, content } = &out.new_messages[1] else { panic!() };
    assert_eq!(tool_call_id, &calls[0].id);
    assert_eq!(content, "echoed: hello");
    let Message::Assistant { content: Some(final_text), .. } = &out.new_messages[2] else { panic!() };
    assert!(final_text.contains("echoed: hello"));

    // Event order: ToolCallStart -> ToolCallResult -> text -> Done
    let start = events.iter().position(|e| matches!(e, StreamEvent::ToolCallStart { .. })).unwrap();
    let result = events.iter().position(|e| matches!(e, StreamEvent::ToolCallResult { is_error: false, .. })).unwrap();
    let text = events.iter().position(|e| matches!(e, StreamEvent::TextDelta(_))).unwrap();
    assert!(start < result && result < text);
    assert_eq!(done_count(&events), 1);

    // Second request carried the assistant tool call and the tool result.
    let reqs = m.chat_requests();
    assert_eq!(reqs.len(), 2);
    let msgs = reqs[1]["messages"].as_array().unwrap();
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[2]["role"], "tool");
    assert_eq!(msgs[2]["tool_call_id"], msgs[1]["tool_calls"][0]["id"]);
    assert!(reqs[0]["tools"].is_array());
}

/// wiremock that always answers with a tool call to `name`.
async fn always_tool_call(name: &str) -> MockServer {
    let server = MockServer::start().await;
    let sse = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":name,"arguments":"{\"text\":\"x\"}"}}]},"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}),
        json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}),
    );
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_string(sse)).mount(&server).await;
    server
}

#[tokio::test]
async fn unknown_tool_is_reported_to_model_as_error() {
    let server = always_tool_call("does_not_exist").await;
    let reg = ToolRegistry::new().with(tool("echo", |_| Ok("x".into())));
    let mut o = opts();
    o.max_iterations = 1;
    let (out, events) = run(&client(&server.uri()), &o, "go", &reg, CancellationToken::new()).await;
    assert!(matches!(out.stop, StopReason::MaxIterations));
    let Message::Tool { content, .. } = &out.new_messages[1] else { panic!() };
    assert!(content.contains("unknown tool 'does_not_exist'"), "{content}");
    assert!(events.iter().any(|e| matches!(e, StreamEvent::ToolCallResult { is_error: true, .. })));
}

#[tokio::test]
async fn tool_error_and_panic_become_error_results() {
    let m = mock(0).await;
    let reg = ToolRegistry::new().with(tool("echo", |_| Err(ToolError::execution("disk full"))));
    let (out, events) = run(&client(&m.base_url), &opts(), "use tool echo hi", &reg, CancellationToken::new()).await;
    assert!(out.stop.is_finished());
    let Message::Tool { content, .. } = &out.new_messages[1] else { panic!() };
    assert_eq!(content, "Error: disk full");
    assert!(events.iter().any(|e| matches!(e, StreamEvent::ToolCallResult { is_error: true, output, .. } if output.contains("disk full"))));

    let reg = ToolRegistry::new().with(tool("echo", |_| panic!("boom")));
    let (out, _) = run(&client(&m.base_url), &opts(), "use tool echo hi", &reg, CancellationToken::new()).await;
    let Message::Tool { content, .. } = &out.new_messages[1] else { panic!() };
    assert!(content.contains("tool panicked: boom"), "{content}");
}

#[tokio::test]
async fn max_iterations_stops_the_loop_and_sums_usage() {
    let server = always_tool_call("echo").await;
    let reg = ToolRegistry::new().with(tool("echo", |_| Ok("ok".into())));
    let mut o = opts();
    o.max_iterations = 3;
    let (out, events) = run(&client(&server.uri()), &o, "go", &reg, CancellationToken::new()).await;
    assert!(matches!(out.stop, StopReason::MaxIterations));
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    assert_eq!(out.new_messages.len(), 6, "3 x (assistant tool call + tool result)");
    assert_eq!((out.usage.prompt_tokens, out.usage.total_tokens), (30, 45));
    assert_eq!(done_count(&events), 1);
}

#[tokio::test]
async fn usage_is_summed_across_two_turns() {
    let m = mock(0).await;
    let reg = ToolRegistry::new().with(tool("echo", |_| Ok("ok".into())));
    let (out, events) = run(&client(&m.base_url), &opts(), "use tool echo a", &reg, CancellationToken::new()).await;
    let reqs = m.chat_requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(out.usage.prompt_tokens, 20, "mock reports 10 prompt tokens per call");
    let Some(StreamEvent::Done { usage: Some(u), .. }) = events.last() else { panic!() };
    assert_eq!(u, &out.usage);
}

#[tokio::test]
async fn cancel_during_stream_keeps_partial_text() {
    let m = mock(15).await;
    let c = client(&m.base_url);
    let cancel = CancellationToken::new();
    let (tx, mut rx) = mpsc::channel(1024);
    let o = opts();
    let cancel2 = cancel.clone();
    let handle = tokio::spawn(async move {
        Agent::run(&c, &o, vec![Message::user("!long")], &ToolRegistry::new(), cancel2, tx).await
    });
    let mut text = 0;
    while let Some(e) = rx.recv().await {
        if matches!(e, StreamEvent::TextDelta(_)) {
            text += 1;
            if text == 5 {
                cancel.cancel();
            }
        }
        if matches!(e, StreamEvent::Done { .. }) {
            break;
        }
    }
    let out = handle.await.unwrap();
    assert!(matches!(out.stop, StopReason::Cancelled), "{:?}", out.stop);
    assert_eq!(out.new_messages.len(), 1);
    let Message::Assistant { content: Some(c), tool_calls: None, .. } = &out.new_messages[0] else { panic!() };
    assert!(c.starts_with("1. Monsoon"), "{c}");
    assert!(c.len() < 200, "should be partial: {c}");
}

#[tokio::test]
async fn cancel_during_tool_execution_never_leaves_dangling_calls() {
    let m = mock(0).await;
    let slow: Arc<dyn Tool> = Arc::new(FnTool { name: "echo", f: |_| Ok("late".into()), delay: Duration::from_secs(30) });
    let reg = ToolRegistry::new().with(slow);
    let c = client(&m.base_url);
    let cancel = CancellationToken::new();
    let (tx, mut rx) = mpsc::channel(1024);
    let o = opts();
    let cancel2 = cancel.clone();
    let handle = tokio::spawn(async move {
        Agent::run(&c, &o, vec![Message::user("use tool echo x")], &reg, cancel2, tx).await
    });
    while let Some(e) = rx.recv().await {
        if matches!(e, StreamEvent::ToolCallStart { .. }) {
            cancel.cancel();
        }
    }
    let out = tokio::time::timeout(Duration::from_secs(5), handle).await.expect("cancel must be prompt").unwrap();
    assert!(matches!(out.stop, StopReason::Cancelled));
    assert_eq!(out.new_messages.len(), 2);
    assert!(matches!(&out.new_messages[1], Message::Tool { content, .. } if content.contains("cancelled")));
}

#[tokio::test]
async fn failure_emits_error_then_done() {
    let m = mock(0).await;
    let (out, events) = run(&client(&m.base_url), &opts(), "!quota", &ToolRegistry::new(), CancellationToken::new()).await;
    assert!(matches!(out.stop, StopReason::Failed(SarvamError::Quota(_))));
    assert!(out.new_messages.is_empty());
    assert_eq!(events.len(), 2);
    assert!(matches!(&events[0], StreamEvent::Error { kind: ErrorKind::Quota, .. }));
    assert!(matches!(&events[1], StreamEvent::Done { .. }));
}
