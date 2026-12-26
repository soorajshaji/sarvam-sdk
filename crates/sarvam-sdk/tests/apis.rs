//! Speech to text, text to speech, translation and decisions against wiremock:
//! the request each sends, the response each parses, and the checks done
//! before anything is sent.

use std::time::Duration;

use sarvam_sdk::models::decision::{Answer, YesNoCriteria, CLEF};
use sarvam_sdk::models::speech::{AudioCodec, SttMode, TimestampGranularity, BULBUL_V4_FLASH, SAARAS_V4};
use sarvam_sdk::models::translate::{OutputScript, TranslateMode, AUTO, SARVAM_TRANSLATE_V1};
use sarvam_sdk::{DecisionRequest, ErrorKind, Question, SarvamClient, SarvamError, SpeechToTextRequest, TextToSpeechRequest, TranslateRequest};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn client(base: &str) -> SarvamClient {
    SarvamClient::builder().api_key("test-key").base_url(base).retry_base_delay(Duration::from_millis(5)).build().unwrap()
}

fn config_error<T: std::fmt::Debug>(r: Result<T, SarvamError>) -> String {
    match r {
        Err(SarvamError::Config(m)) => m,
        other => panic!("expected a config error, got {other:?}"),
    }
}

#[tokio::test]
async fn speech_to_text_sends_a_multipart_form() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/speech-to-text"))
        .and(header("api-subscription-key", "test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "request_id": "r1",
            "transcript": "नमस्ते, आप कैसे हैं?",
            "language_code": "hi-IN",
            "words": [{"text": "नमस्ते,", "start": 0.018, "end": 0.667}, {"text": "आप", "start": null, "end": null}]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let req = SpeechToTextRequest::new(b"RIFF....WAVE".to_vec(), "clip.wav")
        .mode(SttMode::Codemix)
        .language("hi-IN")
        .timestamps(TimestampGranularity::Word)
        .keyterms(["Sarvam", "New Delhi"]);
    let out = client(&server.uri()).speech_to_text(&req).await.unwrap();
    assert_eq!(out.transcript, "नमस्ते, आप कैसे हैं?");
    assert_eq!(out.language_code.as_deref(), Some("hi-IN"));
    assert_eq!(out.words.len(), 2);
    assert_eq!(out.words[1].start, None);
    assert!(out.segments.is_empty());

    let sent = &server.received_requests().await.unwrap()[0];
    let ct = sent.headers.get("content-type").unwrap().to_str().unwrap().to_string();
    assert!(ct.starts_with("multipart/form-data; boundary="), "{ct}");
    let body = String::from_utf8_lossy(&sent.body);
    for field in [
        ("model", SAARAS_V4),
        ("mode", "codemix"),
        ("language_code", "hi-IN"),
        ("timestamp_granularity", "word"),
        ("keyterms", r#"["Sarvam","New Delhi"]"#),
    ] {
        assert!(body.contains(&format!("name=\"{}\"\r\n\r\n{}\r\n", field.0, field.1)), "missing {field:?} in\n{body}");
    }
    assert!(body.contains("name=\"file\"; filename=\"clip.wav\"") && body.contains("RIFF....WAVE"), "{body}");

    let empty = SpeechToTextRequest::new(Vec::new(), "x.wav");
    assert!(config_error(client(&server.uri()).speech_to_text(&empty).await).contains("empty"));
}

#[tokio::test]
async fn speech_to_text_retries_an_overloaded_server_with_a_fresh_form() {
    let server = MockServer::start().await;
    Mock::given(path("/speech-to-text")).respond_with(ResponseTemplate::new(503)).up_to_n_times(1).mount(&server).await;
    Mock::given(path("/speech-to-text"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"request_id": null, "transcript": "ok", "language_code": null})))
        .mount(&server)
        .await;
    let out = client(&server.uri()).speech_to_text(&SpeechToTextRequest::new(vec![1u8, 2, 3], "a.wav")).await.unwrap();
    assert_eq!(out.transcript, "ok");
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 2);
    assert!(reqs.iter().all(|r| String::from_utf8_lossy(&r.body).contains("filename=\"a.wav\"")), "both attempts carry the audio");
}

#[tokio::test]
async fn text_to_speech_sends_json_and_decodes_audio() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/text-to-speech"))
        .and(body_json(json!({
            "text": "नमस्ते",
            "language_code": "hi-IN",
            "model": BULBUL_V4_FLASH,
            "speaker": "simran_hi_assistant",
            "pace": 1.25,
            "speech_sample_rate": 24000,
            "output_audio_codec": "opus"
        })))
        // "UklGRg==" is "RIFF".
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"request_id": "r2", "audios": ["UklGRg==", "AQID"]})))
        .expect(1)
        .mount(&server)
        .await;

    let req = TextToSpeechRequest::new("नमस्ते", "hi-IN").speaker("simran_hi_assistant").pace(1.25).sample_rate(24000).codec(AudioCodec::Opus);
    let out = client(&server.uri()).text_to_speech(&req).await.unwrap();
    assert_eq!(out.decode().unwrap(), vec![b"RIFF".to_vec(), vec![1, 2, 3]]);

    let c = client(&server.uri());
    assert!(config_error(c.text_to_speech(&TextToSpeechRequest::new("", "hi-IN")).await).contains("1 to 2500"));
    assert!(config_error(c.text_to_speech(&TextToSpeechRequest::new("x".repeat(2501), "hi-IN")).await).contains("not 2501"));
    assert!(config_error(c.text_to_speech(&TextToSpeechRequest::new("hi", "hi-IN").pace(3.0)).await).contains("pace"));
    let bad = sarvam_sdk::TextToSpeechResponse { request_id: None, audios: vec!["not base64!".into()] };
    assert!(matches!(bad.decode(), Err(SarvamError::Decode(_))));
}

#[tokio::test]
async fn translate_sends_its_options_and_reads_the_detected_language() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate"))
        .and(body_json(json!({
            "input": "Your EMI of Rs. 3000 is pending.",
            "source_language_code": "auto",
            "target_language_code": "hi-IN",
            "model": "mayura:v1",
            "mode": "modern-colloquial",
            "output_script": "roman"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "request_id": "r3",
            "translated_text": "aapka Rs. 3000 ka EMI pending hai.",
            "source_language_code": "en-IN"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let req = TranslateRequest::new("Your EMI of Rs. 3000 is pending.", AUTO, "hi-IN").mode(TranslateMode::ModernColloquial).output_script(OutputScript::Roman);
    let out = client(&server.uri()).translate(&req).await.unwrap();
    assert_eq!(out.translated_text, "aapka Rs. 3000 ka EMI pending hai.");
    assert_eq!(out.source_language_code, "en-IN");

    let c = client(&server.uri());
    assert!(config_error(c.translate(&TranslateRequest::new("x".repeat(1001), "en-IN", "hi-IN")).await).contains("1000"));
    assert!(c.translate(&TranslateRequest::new("x".repeat(1001), "en-IN", "hi-IN").model(SARVAM_TRANSLATE_V1)).await.is_err(), "the mock has no match, so this one is sent");
    assert!(config_error(c.translate(&TranslateRequest::new("hi", AUTO, "ta-IN").model(SARVAM_TRANSLATE_V1)).await).contains("only mayura:v1"));
}

#[tokio::test]
async fn decisions_send_typed_questions_and_read_each_answer() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/systemone"))
        .and(body_json(json!({
            "model": "sarvam-prism",
            "state": "All checkout payments are failing.",
            "questions": {
                "department": {"type": "choice", "criteria": {"billing": "Payments", "technical": "Bugs"}, "instructions": "Which team?"},
                "severity": {"type": "score", "criteria": ["minor", "major", "critical"]},
                "urgent": {"type": "noul", "instructions": "Is this urgent?", "criteria": {"true": "Money is being lost"}}
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "sarvam-prism",
            "answers": {
                "department": {"type": "choice", "choice": "billing", "confidence": 0.71, "probabilities": {"billing": 0.8, "technical": 0.2}},
                "severity": {"type": "score", "score": 1.83, "confidence": 0.9, "probabilities": {"0": 0.02, "1": 0.13, "2": 0.85}, "legend": {"0": "minor", "1": "major", "2": "critical"}},
                "urgent": {"type": "noul", "noul": 0.97}
            },
            "usage": {"input_tokens": 153, "output_tokens": 0}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let urgent = Question::Noul { instructions: Some(json!("Is this urgent?")), criteria: Some(YesNoCriteria { yes: Some("Money is being lost".into()), no: None }) };
    let req = DecisionRequest::new("All checkout payments are failing.")
        .question("department", Question::choice([("billing", "Payments"), ("technical", "Bugs")]).instructions("Which team?"))
        .question("severity", Question::score(["minor", "major", "critical"]))
        .question("urgent", urgent);
    let out = client(&server.uri()).decide(&req).await.unwrap();
    assert_eq!(out.answers["department"].choice(), Some("billing"));
    assert_eq!(out.answers["severity"].score(), Some(1.83));
    assert_eq!(out.answers["urgent"].yes(), Some(0.97));
    assert!(matches!(&out.answers["severity"], Answer::Score { legend, .. } if legend["2"] == "critical"));
    assert_eq!(out.usage.input_tokens, 153);

    let c = client(&server.uri());
    assert!(config_error(c.decide(&DecisionRequest::new("x")).await).contains("at least one question"));
    assert!(config_error(c.decide(&DecisionRequest::new("x").question("q", Question::choice([("only", "one")]))).await).contains("2 to 255 options"));
    assert!(c.decide(&DecisionRequest::new("x").model(CLEF).question("q", Question::choice([("only", "one")]))).await.is_err(), "clef allows one option, so it is sent");
    let mut with_image = DecisionRequest::new("x").question("q", Question::yes_no("?"));
    with_image.images.push("iVBORw0KGgo=".into());
    assert!(config_error(c.decide(&with_image).await).contains("only clef"));
}

#[tokio::test]
async fn api_errors_keep_their_kind_and_the_field_at_fault() {
    let server = MockServer::start().await;
    Mock::given(path("/v2/systemone"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({"error": {
            "message": "unknown key", "code": "unprocessable_entity_error", "request_id": "r9", "param": "questions.urgent.noul.instruction"
        }})))
        .mount(&server)
        .await;
    Mock::given(path("/translate")).respond_with(ResponseTemplate::new(402).set_body_json(json!({"error": {"message": "no credits", "code": "insufficient_quota_error", "request_id": null}}))).mount(&server).await;
    Mock::given(path("/text-to-speech")).respond_with(|_: &Request| ResponseTemplate::new(403).set_body_string("<html>forbidden</html>")).mount(&server).await;

    let c = client(&server.uri());
    let e = c.decide(&DecisionRequest::new("x").question("urgent", Question::yes_no("?"))).await.unwrap_err();
    assert!(matches!(&e, SarvamError::Api { status: 422, info } if info.param.as_deref() == Some("questions.urgent.noul.instruction")), "{e:?}");
    assert!(e.to_string().contains("at questions.urgent.noul.instruction"), "{e}");
    let e = c.translate(&TranslateRequest::new("hi", "en-IN", "hi-IN")).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Quota);
    assert_eq!(server.received_requests().await.unwrap().iter().filter(|r| r.url.path() == "/translate").count(), 1, "402 is not retried");
    let e = c.text_to_speech(&TextToSpeechRequest::new("hi", "en-IN")).await.unwrap_err();
    assert_eq!(e.kind(), ErrorKind::Auth);
}
