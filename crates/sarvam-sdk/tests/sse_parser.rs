//! Task 2: SSE parser and tool-call accumulator, run against SYNTHETIC
//! fixtures (see tests/fixtures/README.md).

use bytes::Bytes;
use futures::StreamExt;
use sarvam_sdk::streaming::{turn_stream, TurnItem, TurnResult};
use sarvam_sdk::{SarvamError, StreamEvent};
use serde_json::json;

fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

/// Run the parser over `bytes`, delivered in chunks of `chunk` bytes.
async fn run(bytes: Vec<u8>, chunk: usize) -> (Vec<StreamEvent>, Result<TurnResult, SarvamError>) {
    let pieces: Vec<Result<Bytes, SarvamError>> =
        bytes.chunks(chunk).map(|c| Ok(Bytes::copy_from_slice(c))).collect();
    let s = turn_stream(futures::stream::iter(pieces));
    futures::pin_mut!(s);
    let mut events = Vec::new();
    while let Some(item) = s.next().await {
        match item {
            Ok(TurnItem::Event(e)) => events.push(e),
            Ok(TurnItem::Complete(t)) => return (events, Ok(t)),
            Err(e) => return (events, Err(e)),
        }
    }
    panic!("stream ended without Complete or error");
}

/// Same input across several chunkings must give identical results.
async fn run_all_chunkings(name: &str) -> (Vec<StreamEvent>, TurnResult) {
    let bytes = fixture(name);
    let (ev_ref, res_ref) = run(bytes.clone(), bytes.len()).await;
    let res_ref = res_ref.unwrap();
    for chunk in [1, 3, 7, 64] {
        let (ev, res) = run(bytes.clone(), chunk).await;
        let res = res.unwrap();
        // Deltas may be split differently only if the SSE frames are; here
        // frames are whole, so events must match exactly.
        assert_eq!(ev, ev_ref, "{name}: events differ at chunk size {chunk}");
        assert_eq!(res, res_ref, "{name}: result differs at chunk size {chunk}");
    }
    (ev_ref, res_ref)
}

fn text(events: &[StreamEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn text_only() {
    let (events, turn) = run_all_chunkings("text_only.sse").await;
    assert_eq!(text(&events), "The rains");
    assert_eq!(events.len(), 2);
    assert_eq!(turn.content, "The rains");
    assert_eq!(turn.reasoning, "");
    assert_eq!(turn.finish_reason.as_deref(), Some("stop"));
    assert!(turn.tool_calls.is_empty());
    let u = turn.usage.unwrap();
    assert_eq!((u.prompt_tokens, u.completion_tokens, u.total_tokens), (19, 3, 22));
}

#[tokio::test]
async fn reasoning_then_text() {
    let (events, turn) = run_all_chunkings("reasoning_then_text.sse").await;
    assert_eq!(
        events,
        vec![
            StreamEvent::ThinkingDelta("The user asks".into()),
            StreamEvent::ThinkingDelta(" for the capital.".into()),
            StreamEvent::TextDelta("New".into()),
            StreamEvent::TextDelta(" Delhi.".into()),
        ]
    );
    assert_eq!(turn.reasoning, "The user asks for the capital.");
    assert_eq!(turn.content, "New Delhi.");
    assert_eq!(turn.usage.unwrap().reasoning_tokens(), 8);
}

#[tokio::test]
async fn tool_call_arguments_fragmented_across_five_chunks() {
    let (events, turn) = run_all_chunkings("tool_call_fragmented.sse").await;
    assert_eq!(turn.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(turn.tool_calls.len(), 1);
    let tc = &turn.tool_calls[0];
    assert_eq!(tc.id, "call_abc123");
    assert_eq!(tc.function.name, "get_weather");
    assert_eq!(tc.function.arguments, r#"{"city": "Mumbai", "unit": "celsius"}"#);
    assert_eq!(
        events,
        vec![StreamEvent::ToolCallStart {
            id: "call_abc123".into(),
            name: "get_weather".into(),
            args: json!({"city": "Mumbai", "unit": "celsius"}),
        }]
    );
}

#[tokio::test]
async fn two_parallel_tool_calls_with_interleaved_indexes() {
    let (events, turn) = run_all_chunkings("parallel_tool_calls.sse").await;
    let calls: Vec<_> = turn
        .tool_calls
        .iter()
        .map(|t| (t.id.as_str(), t.function.name.as_str(), t.function.arguments.as_str()))
        .collect();
    assert_eq!(
        calls,
        vec![("call_a", "get_weather", r#"{"city":"Pune"}"#), ("call_b", "get_time", r#"{"tz":"IST"}"#)]
    );
    assert_eq!(events.len(), 2);
    assert!(matches!(&events[1], StreamEvent::ToolCallStart { id, args, .. } if id == "call_b" && args == &json!({"tz":"IST"})));
    assert!(turn.usage.is_none());
}

#[tokio::test]
async fn devanagari_split_mid_character() {
    // "नमस्ते दुनिया" is 3 bytes per code point; deliver 1 byte at a time
    // so every character is split across network chunks.
    let words = ["नमस्ते", " दुनिया", "।"];
    let mut sse = String::from(": SYNTHETIC inline fixture\n\n");
    for w in words {
        sse.push_str(&format!(
            "data: {}\n\n",
            json!({"id":"d","object":"chat.completion.chunk","created":1,"model":"sarvam-105b",
                   "choices":[{"index":0,"delta":{"content": w},"finish_reason":null}]})
        ));
    }
    sse.push_str("data: {\"id\":\"d\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n");
    for chunk in [1, 2, 4, 5] {
        let (events, turn) = run(sse.clone().into_bytes(), chunk).await;
        let turn = turn.unwrap();
        assert_eq!(turn.content, "नमस्ते दुनिया।", "chunk size {chunk}");
        assert_eq!(text(&events), "नमस्ते दुनिया।");
    }
}

#[tokio::test]
async fn stream_cut_before_done_is_an_error() {
    let (events, res) = run(fixture("truncated.sse"), 9).await;
    assert_eq!(text(&events), "Half a sent", "partial deltas still flow before the error");
    match res {
        Err(SarvamError::Decode(m)) => assert_eq!(m, "stream truncated"),
        other => panic!("expected truncated error, got {other:?}"),
    }
}

#[tokio::test]
async fn invalid_tool_arguments_do_not_panic() {
    let (events, turn) = run_all_chunkings("invalid_tool_args.sse").await;
    assert_eq!(turn.tool_calls.len(), 1);
    let parsed = turn.parsed_tool_calls();
    assert!(parsed[0].1.is_err(), "bad JSON must surface as an error");
    // The start event carries the raw string so the UI can still show it.
    assert_eq!(
        events,
        vec![StreamEvent::ToolCallStart {
            id: "call_bad".into(),
            name: "get_weather".into(),
            args: json!("{\"city\": Mumbai"),
        }]
    );
}

#[tokio::test]
async fn usage_only_final_chunk_and_unterminated_done() {
    let (events, turn) = run_all_chunkings("usage_only_final.sse").await;
    assert_eq!(text(&events), "OK");
    let u = turn.usage.unwrap();
    assert_eq!(u.total_tokens, 4);
    assert_eq!(u.prompt_tokens_details.unwrap().cached_tokens, Some(2));
}

#[tokio::test]
async fn transport_error_propagates() {
    let pieces: Vec<Result<Bytes, SarvamError>> = vec![
        Ok(Bytes::from_static(b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"a\"}}]}\n\n")),
        Err(SarvamError::Decode("connection reset".into())),
    ];
    let s = turn_stream(futures::stream::iter(pieces));
    futures::pin_mut!(s);
    assert!(matches!(s.next().await, Some(Ok(TurnItem::Event(StreamEvent::TextDelta(_))))));
    assert!(matches!(s.next().await, Some(Err(SarvamError::Decode(m))) if m == "connection reset"));
}

#[tokio::test]
async fn malformed_chunk_json_is_decode_error() {
    let pieces: Vec<Result<Bytes, SarvamError>> = vec![Ok(Bytes::from_static(b"data: {not json}\n\n"))];
    let s = turn_stream(futures::stream::iter(pieces));
    futures::pin_mut!(s);
    assert!(matches!(s.next().await, Some(Err(SarvamError::Decode(_)))));
}
