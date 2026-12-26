//! Task 1: serde behaviour of the request/response models.

use sarvam_sdk::models::{ChatChunk, ChatCompletion};
use sarvam_sdk::*;
use serde_json::{json, Value};

fn roundtrip(m: &Message) -> Message {
    let s = serde_json::to_string(m).unwrap();
    serde_json::from_str(&s).unwrap()
}

#[test]
fn every_message_variant_roundtrips() {
    let msgs = vec![
        Message::system("You are helpful."),
        Message::Developer { content: "dev".into() },
        Message::user("नमस्ते"),
        Message::User {
            content: UserContent::Parts(vec![
                ContentPart::Text { text: "what is this".into() },
                ContentPart::ImageUrl {
                    image_url: models::ImageUrl { url: "data:image/png;base64,AAAA".into(), detail: Some("low".into()) },
                },
            ]),
        },
        Message::assistant("hi"),
        Message::Assistant {
            content: None,
            reasoning_content: None,
            tool_calls: Some(vec![ToolCall::new("call_1", "get_weather", r#"{"city":"Mumbai"}"#)]),
        },
        Message::tool("call_1", r#"{"temp":31}"#),
    ];
    for m in &msgs {
        assert_eq!(&roundtrip(m), m, "roundtrip failed for {m:?}");
    }
}

#[test]
fn assistant_tool_call_matches_documented_json() {
    let m = Message::Assistant {
        content: None,
        reasoning_content: None,
        tool_calls: Some(vec![ToolCall::new(
            "call_abc123",
            "get_weather",
            "{\"city\": \"Mumbai\", \"unit\": \"celsius\"}",
        )]),
    };
    let expected = json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": "call_abc123",
            "type": "function",
            "function": {
                "name": "get_weather",
                "arguments": "{\"city\": \"Mumbai\", \"unit\": \"celsius\"}"
            }
        }]
    });
    assert_eq!(serde_json::to_value(&m).unwrap(), expected);
}

#[test]
fn reasoning_content_is_never_sent() {
    let m = Message::Assistant {
        content: Some("answer".into()),
        reasoning_content: Some("secret thoughts".into()),
        tool_calls: None,
    };
    let v = serde_json::to_value(&m).unwrap();
    assert_eq!(v, json!({"role": "assistant", "content": "answer"}));
}

#[test]
fn tool_and_user_messages_shape() {
    assert_eq!(
        serde_json::to_value(Message::tool("c1", "ok")).unwrap(),
        json!({"role": "tool", "tool_call_id": "c1", "content": "ok"})
    );
    assert_eq!(
        serde_json::to_value(Message::user("hi")).unwrap(),
        json!({"role": "user", "content": "hi"})
    );
}

fn req_json(reasoning: ReasoningSetting) -> Value {
    let mut r = ChatRequest::new("sarvam-105b", vec![Message::user("hi")], 512);
    r.reasoning_effort = reasoning;
    serde_json::to_value(&r).unwrap()
}

#[test]
fn reasoning_setting_three_states() {
    let default = req_json(ReasoningSetting::Default);
    assert!(default.get("reasoning_effort").is_none(), "Default must omit the field");

    let off = req_json(ReasoningSetting::Off);
    assert_eq!(off.get("reasoning_effort"), Some(&Value::Null), "Off must send null");

    let high = req_json(ReasoningSetting::Level(ReasoningEffort::High));
    assert_eq!(high["reasoning_effort"], json!("high"));

    let none = req_json(ReasoningSetting::Level(ReasoningEffort::None));
    assert_eq!(none["reasoning_effort"], json!("none"));
}

#[test]
fn reasoning_setting_parses() {
    assert_eq!("default".parse::<ReasoningSetting>().unwrap(), ReasoningSetting::Default);
    assert_eq!("off".parse::<ReasoningSetting>().unwrap(), ReasoningSetting::Off);
    assert_eq!(
        "max".parse::<ReasoningSetting>().unwrap(),
        ReasoningSetting::Level(ReasoningEffort::Max)
    );
    assert!("ultra".parse::<ReasoningSetting>().is_err());
}

#[test]
fn chat_request_always_has_max_tokens_and_omits_unset_options() {
    let v = req_json(ReasoningSetting::Default);
    assert_eq!(v["max_tokens"], json!(512));
    assert_eq!(v["stream"], json!(false));
    for absent in ["tools", "tool_choice", "temperature", "top_p", "stop", "parallel_tool_calls"] {
        assert!(v.get(absent).is_none(), "{absent} should be omitted");
    }
}

#[test]
fn tool_choice_serializes() {
    assert_eq!(serde_json::to_value(ToolChoice::Mode(ToolChoiceMode::Auto)).unwrap(), json!("auto"));
    let named = ToolChoice::Named(models::NamedToolChoice {
        kind: "function".into(),
        function: models::NamedFunction { name: "get_weather".into() },
    });
    assert_eq!(
        serde_json::to_value(named).unwrap(),
        json!({"type": "function", "function": {"name": "get_weather"}})
    );
}

#[test]
fn unknown_response_fields_are_ignored() {
    let body = json!({
        "id": "20250101_x",
        "object": "chat.completion",
        "created": 1735689600,
        "model": "sarvam-105b",
        "service_tier": null,
        "system_fingerprint": "abc",
        "brand_new_field": {"nested": true},
        "choices": [{
            "index": 0,
            "finish_reason": "stop",
            "logprobs": {},
            "message": {"role": "assistant", "content": "नमस्ते!", "refusal": null, "future": 1}
        }],
        "usage": {
            "completion_tokens": 18, "prompt_tokens": 12, "total_tokens": 30,
            "completion_tokens_details": {"reasoning_tokens": 5, "other": 1},
            "prompt_tokens_details": null
        }
    });
    let c: ChatCompletion = serde_json::from_value(body).unwrap();
    assert_eq!(c.choices[0].message.content.as_deref(), Some("नमस्ते!"));
    let u = c.usage.unwrap();
    assert_eq!(u.total_tokens, 30);
    assert_eq!(u.reasoning_tokens(), 5);

    let chunk: ChatChunk = serde_json::from_value(json!({
        "id": "x", "object": "chat.completion.chunk", "created": 1, "model": "m", "extra": [1],
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": "The", "weird": 2}, "finish_reason": null}]
    }))
    .unwrap();
    assert_eq!(chunk.choices[0].delta.content.as_deref(), Some("The"));
}

#[test]
fn usage_accumulates() {
    let mut a = Usage { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15, ..Default::default() };
    let b: Usage = serde_json::from_value(json!({
        "prompt_tokens": 20, "completion_tokens": 7, "total_tokens": 27,
        "completion_tokens_details": {"reasoning_tokens": 3}
    }))
    .unwrap();
    a.accumulate(&b);
    assert_eq!((a.prompt_tokens, a.completion_tokens, a.total_tokens, a.reasoning_tokens()), (30, 12, 42, 3));
}

#[test]
fn stream_event_wire_format() {
    let e = StreamEvent::ToolCallResult { id: "c1".into(), output: "ok".into(), is_error: false };
    assert_eq!(
        serde_json::to_value(&e).unwrap(),
        json!({"type": "toolCallResult", "payload": {"id": "c1", "output": "ok", "isError": false}})
    );
    assert_eq!(
        serde_json::to_value(StreamEvent::TextDelta("hi".into())).unwrap(),
        json!({"type": "textDelta", "payload": "hi"})
    );
    let done = StreamEvent::Done { usage: None, finish_reason: Some("stop".into()) };
    assert_eq!(
        serde_json::to_value(&done).unwrap(),
        json!({"type": "done", "payload": {"usage": null, "finishReason": "stop"}})
    );
    let err = StreamEvent::Error { kind: ErrorKind::RateLimited, message: "slow down".into() };
    assert_eq!(
        serde_json::to_value(&err).unwrap(),
        json!({"type": "error", "payload": {"kind": "rateLimited", "message": "slow down"}})
    );
}
