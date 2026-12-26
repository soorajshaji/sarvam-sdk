//! Task 3: SarvamClient against wiremock and the in-process sarvam-mock.

use std::time::Duration;

use futures::StreamExt;
use sarvam_sdk::models::ModelInfo;
use sarvam_sdk::{ChatRequest, ErrorKind, Message, SarvamClient, SarvamError, StreamEvent, TurnItem, TurnResult};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(base: &str) -> SarvamClient {
    SarvamClient::builder()
        .api_key("test-key")
        .base_url(base)
        .retry_base_delay(Duration::from_millis(10))
        .build()
        .unwrap()
}

async fn collect(c: &SarvamClient, req: ChatRequest) -> (Vec<StreamEvent>, Result<TurnResult, SarvamError>) {
    let s = c.stream_chat(req, CancellationToken::new());
    futures::pin_mut!(s);
    let mut events = Vec::new();
    while let Some(item) = s.next().await {
        match item {
            Ok(TurnItem::Event(e)) => events.push(e),
            Ok(TurnItem::Complete(t)) => return (events, Ok(t)),
            Err(e) => return (events, Err(e)),
        }
    }
    panic!("no Complete");
}

fn req(prompt: &str) -> ChatRequest {
    ChatRequest::new("sarvam-105b", vec![Message::user(prompt)], 256)
}

const SSE_OK: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\" world\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":2,\"total_tokens\":3}}\n\n",
    "data: [DONE]\n\n"
);

#[tokio::test]
async fn streaming_success_sends_auth_header_and_stream_flag() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/chat/completions"))
        .and(header("api-subscription-key", "test-key"))
        .respond_with(ResponseTemplate::new(200).insert_header("content-type", "text/event-stream").set_body_string(SSE_OK))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server.uri());
    let (events, turn) = collect(&c, req("hi")).await;
    let turn = turn.unwrap();
    assert_eq!(turn.content, "Hello world");
    assert_eq!(events.len(), 2);
    assert_eq!(turn.usage.unwrap().total_tokens, 3);

    let received = &server.received_requests().await.unwrap()[0];
    let body: serde_json::Value = serde_json::from_slice(&received.body).unwrap();
    assert_eq!(body["stream"], true);
    assert_eq!(body["max_tokens"], 256);
    assert!(received.headers.get("authorization").is_none(), "must use api-subscription-key, not Bearer");
}

fn err_body(code: &str) -> serde_json::Value {
    serde_json::json!({"error": {"message": "nope", "code": code, "request_id": "20250101_abc"}})
}

#[tokio::test]
async fn quota_402_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(402).set_body_json(err_body("insufficient_quota_error")))
        .expect(1)
        .mount(&server)
        .await;
    let (_, res) = collect(&client(&server.uri()), req("hi")).await;
    match res {
        Err(SarvamError::Quota(info)) => assert_eq!(info.request_id.as_deref(), Some("20250101_abc")),
        other => panic!("expected Quota, got {other:?}"),
    }
}

#[tokio::test]
async fn auth_403() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(403).set_body_json(err_body("invalid_api_key_error")))
        .expect(1)
        .mount(&server)
        .await;
    let (_, res) = collect(&client(&server.uri()), req("hi")).await;
    let err = res.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Auth);
    assert!(err.to_string().contains("invalid_api_key_error"));
}

#[tokio::test]
async fn overloaded_503_then_success_is_retried_once() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).set_body_string("upstream overloaded"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string(SSE_OK))
        .expect(1)
        .mount(&server)
        .await;
    let (_, res) = collect(&client(&server.uri()), req("hi")).await;
    assert_eq!(res.unwrap().content, "Hello world");
}

#[tokio::test]
async fn overloaded_twice_gives_up() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .expect(2)
        .mount(&server)
        .await;
    let (_, res) = collect(&client(&server.uri()), req("hi")).await;
    assert_eq!(res.unwrap_err().kind(), ErrorKind::Overloaded);
}

#[tokio::test]
async fn list_models_parses_real_shape_and_ignores_unknown_fields() {
    let server = MockServer::start().await;
    // Shape copied from the live GET https://api.sarvam.ai/v2/models response.
    let body = serde_json::json!({"object":"list","data":[
        {"id":"glm5.3-flash","object":"model","created":1787640194,"owned_by":"open-source",
         "supports_image_input":true,"supports_tools":true,"context_length":1048576,"type":"chat",
         "display_name":"GLM 5.3 Flash","beta":false,"status":"ga",
         "endpoints":["/v2/chat/completions","/v2/responses"],
         "pricing":{"currency":"INR","input":13.5},
         "reasoning":{"can_disable":false,"default_on":true,"efforts":["low","high","max"],"default_effort":"high"},
         "default_parameters":{"temperature":1.0,"top_p":0.95,"max_tokens":32768}},
        {"id":"gemma4","type":"chat","display_name":"Gemma 4 31B","supports_tools":true,
         "context_length":262144,"reasoning":null,"default_parameters":{"temperature":1.0}},
        {"id":"embed-x","type":"embedding"}
    ]});
    Mock::given(method("GET"))
        .and(path("/v2/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let models = client(&server.uri()).list_models().await.unwrap();
    assert_eq!(models.len(), 3);
    let glm = &models[0];
    assert_eq!(glm.id, "glm5.3-flash");
    assert_eq!(glm.display_name, "GLM 5.3 Flash");
    assert!(glm.supports_tools);
    assert_eq!(glm.default_max_tokens, Some(32768));
    let r = glm.reasoning.as_ref().unwrap();
    assert!(!r.can_disable);
    assert_eq!(r.efforts, vec!["low", "high", "max"]);
    let gemma: &ModelInfo = &models[1];
    assert!(gemma.reasoning.is_none());
    assert_eq!(gemma.max_tokens_or_default(), 4096);
    assert!(!models[2].is_chat());
}

#[tokio::test]
async fn builder_validates_config() {
    assert!(matches!(SarvamClient::builder().api_key("  ").build(), Err(SarvamError::Config(_))));
    assert!(matches!(
        SarvamClient::builder().api_key("k").base_url("ftp://x").build(),
        Err(SarvamError::Config(_))
    ));
    let c = SarvamClient::builder().api_key("k").base_url("http://localhost:1/").build().unwrap();
    assert_eq!(c.base_url(), "http://localhost:1");
    assert!(!format!("{c:?}").contains('k') || !format!("{c:?}").contains("api_key"));
}

// --- In-process sarvam-mock --------------------------------------------------

#[tokio::test]
async fn streams_from_in_process_mock() {
    let mock = sarvam_mock::MockServer::start(sarvam_mock::MockConfig { latency_ms: 0 }).await;
    let c = client(&mock.base_url);

    let models = c.list_models().await.unwrap();
    let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["sarvam-105b", "sarvam-105b-conversations", "glm5.3", "gemma4"]);

    let (events, turn) = collect(&c, req("नमस्ते")).await;
    let turn = turn.unwrap();
    assert!(turn.content.contains("नमस्ते"), "reply echoes prompt: {}", turn.content);
    assert!(!turn.reasoning.is_empty(), "sarvam-105b reasons by default");
    assert!(matches!(events.first(), Some(StreamEvent::ThinkingDelta(_))));
    assert_eq!(turn.finish_reason.as_deref(), Some("stop"));
    assert!(turn.usage.is_some());

    // Reasoning off -> no thinking deltas.
    let mut r = req("hi");
    r.reasoning_effort = sarvam_sdk::ReasoningSetting::Off;
    let (events, _) = collect(&c, r).await;
    assert!(!events.iter().any(|e| matches!(e, StreamEvent::ThinkingDelta(_))));

    // Magic prompts and bad key.
    let (_, res) = collect(&c, req("!quota")).await;
    assert_eq!(res.unwrap_err().kind(), ErrorKind::Quota);
    let bad = SarvamClient::builder().api_key("bad").base_url(&mock.base_url).build().unwrap();
    let (_, res) = collect(&bad, req("hi")).await;
    assert_eq!(res.unwrap_err().kind(), ErrorKind::Auth);

    // max_tokens caps output.
    let mut r = req("hi");
    r.reasoning_effort = sarvam_sdk::ReasoningSetting::Off;
    r.max_tokens = 1;
    let (_, res) = collect(&c, r).await;
    assert_eq!(res.unwrap().finish_reason.as_deref(), Some("length"));
}

#[tokio::test]
async fn cancel_mid_stream() {
    let mock = sarvam_mock::MockServer::start(sarvam_mock::MockConfig { latency_ms: 20 }).await;
    let c = client(&mock.base_url);
    let cancel = CancellationToken::new();
    let s = c.stream_chat(req("!long"), cancel.clone());
    futures::pin_mut!(s);
    let mut got = 0;
    let mut cancelled = false;
    while let Some(item) = s.next().await {
        match item {
            Ok(TurnItem::Event(_)) => {
                got += 1;
                if got == 3 {
                    cancel.cancel();
                }
            }
            Ok(TurnItem::Complete(_)) => panic!("should not complete"),
            Err(SarvamError::Cancelled) => {
                cancelled = true;
                break;
            }
            Err(e) => panic!("{e}"),
        }
    }
    assert!(cancelled);
    assert_eq!(got, 3);
}
