//! Text to speech, speech to text, translation and a decision, against the
//! real API (these endpoints are not in `sarvam-mock`).
//!
//! ```text
//! $env:SARVAM_API_KEY="..."
//! cargo run -p sarvam-sdk --example speech_and_text
//! ```
//! Writes `hello.wav` in the current folder.

use sarvam_sdk::models::translate::AUTO;
use sarvam_sdk::{DecisionRequest, Question, SarvamClient, SpeechToTextRequest, TextToSpeechRequest, TranslateRequest};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = SarvamClient::from_env()?;

    let hindi = client.translate(&TranslateRequest::new("Your order ships tomorrow.", AUTO, "hi-IN")).await?;
    println!("translated ({} to hi-IN): {}", hindi.source_language_code, hindi.translated_text);

    let speech = client.text_to_speech(&TextToSpeechRequest::new(&hindi.translated_text, "hi-IN")).await?;
    let wav = speech.decode()?.concat();
    std::fs::write("hello.wav", &wav)?;
    println!("wrote hello.wav ({} bytes)", wav.len());

    let heard = client.speech_to_text(&SpeechToTextRequest::new(wav, "hello.wav").language("hi-IN")).await?;
    println!("heard back: {}", heard.transcript);

    let d = client
        .decide(
            &DecisionRequest::new(heard.transcript)
                .question("about_delivery", Question::yes_no("Is this about a delivery?"))
                .question("mood", Question::choice([("positive", "Good news"), ("neutral", "Just information"), ("negative", "Bad news")])),
        )
        .await?;
    println!("about delivery: {:.2}", d.answers["about_delivery"].yes().unwrap_or_default());
    println!("mood: {}", d.answers["mood"].choice().unwrap_or("?"));
    Ok(())
}
