# sarvam-sdk

An **unofficial** Rust SDK for [Sarvam AI](https://www.sarvam.ai/)'s APIs, plus building blocks for agent apps.

> **Not affiliated with Sarvam AI.** This project is not made, endorsed or supported by Sarvam AI.
> "Sarvam" and the model names are theirs. For the official SDKs (Python and JavaScript), see
> [docs.sarvam.ai](https://docs.sarvam.ai/). Report problems with this SDK here, not to Sarvam support.

## What's inside

| Crate | What it does |
| --- | --- |
| [`sarvam-sdk`](crates/sarvam-sdk) | API client: chat completions (V2) with streaming and a tool-calling agent loop, speech to text, text to speech, translation and decisions. Pure Rust, no UI dependencies. |
| [`sarvam-agent-kit`](crates/sarvam-agent-kit) | For agent apps: MCP client (`mcp.json`, local and remote servers), skills (`SKILL.md`), OS keychain storage, tool-output compression. |
| `crates/dev/sarvam-mock` | A local fake of the `/v2` chat API, for tests and offline development. Not shipped. |
| `crates/dev/mcp-echo` | A tiny MCP server (`echo`, `add`) for tests. Not shipped. |

### `sarvam-sdk` APIs

| Method | Endpoint | Models |
| --- | --- | --- |
| `list_models()` | `GET /v2/models` | every chat model, with tool support and token limits |
| `complete()`, `stream_chat()` | `POST /v2/chat/completions` | `sarvam-105b` and the other `/v2` models |
| `Agent::run()` | the same, in a loop | model calls tools you register until it answers |
| `speech_to_text()` | `POST /speech-to-text` | `saaras:v4` (default): transcribe, translate to English, verbatim, translit, codemix; word or segment timestamps; key terms |
| `text_to_speech()` | `POST /text-to-speech` | `bulbul:v4-flash` (default), `bulbul:v3`; speaker, pace, pitch, loudness, codec, sample rate |
| `translate()` | `POST /translate` | `mayura:v1` (default, `auto` source detection, modes, output scripts), `sarvam-translate:v1` (22 languages) |
| `decide()` | `POST /v2/systemone` | `sarvam-prism` (default), `clef` (also images): yes/no, choice and score questions, a probability for every option |

The client retries `429` and `503` with backoff, can be cancelled mid-stream, and returns typed errors
(`Auth`, `Quota`, `RateLimited`, `Overloaded`, `NotFound`, `Api` with the field at fault, ...).
Requests that would only come back as a `400` (empty audio, text over 2,500 characters, a pace out of
range, a choice with one option) fail before anything is sent.

Audio over 30 seconds (batch speech to text), streaming speech over WebSocket, transliteration,
language identification, voice cloning, dubbing and Document AI are not covered yet.

## Use it

Add it from this repository at a release tag:

```toml
[dependencies]
sarvam-sdk = { git = "https://github.com/soorajshaji/sarvam-sdk", tag = "v0.1.1" }
# Only for agent apps:
sarvam-agent-kit = { git = "https://github.com/soorajshaji/sarvam-sdk", tag = "v0.1.1" }
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

```rust
use sarvam_sdk::{ChatRequest, Message, SarvamClient, TextToSpeechRequest, TranslateRequest};

#[tokio::main]
async fn main() -> Result<(), sarvam_sdk::SarvamError> {
    let client = SarvamClient::from_env()?; // SARVAM_API_KEY, optional SARVAM_BASE_URL

    let reply = client.complete(ChatRequest::new("sarvam-105b", vec![Message::user("नमस्ते")], 256)).await?;
    println!("{:?}", reply.choices[0].message.content);

    let hi = client.translate(&TranslateRequest::new("Your order ships tomorrow.", "en-IN", "hi-IN")).await?;
    let audio = client.text_to_speech(&TextToSpeechRequest::new(hi.translated_text, "hi-IN")).await?;
    std::fs::write("order.wav", audio.decode()?.concat()).ok();
    Ok(())
}
```

More in [`crates/sarvam-sdk/examples`](crates/sarvam-sdk/examples): `chat`, `agent`, `models` and
`speech_and_text` (translate, speak, transcribe and decide, end to end).

### API key

`SarvamClient::from_env()` reads `SARVAM_API_KEY`. `sarvam-agent-kit` can keep the key in the OS keychain
(Windows Credential Manager, macOS Keychain, Linux Secret Service) under the service `sarvam`, user
`api-key`. A key saved by older versions under `sarvam-desktop` is copied there on first read.

## Versions

Releases are git tags, `vX.Y.Z`, following [semantic versioning](https://semver.org/). Before 1.0, a minor
bump (`0.1` to `0.2`) may break things; a patch bump never does. Every crate here shares one version,
set once in [`Cargo.toml`](Cargo.toml) (`[workspace.package] version`). Changes and upgrade notes are in
[`CHANGELOG.md`](CHANGELOG.md).

To upgrade, change the `tag` in your `Cargo.toml` and run `cargo update -p sarvam-sdk`.

These crates are not on crates.io. The name `sarvam-rs` there belongs to a different project.

## Develop

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p sarvam-mock        # fake API on http://127.0.0.1:8787, any key except "bad"
```

The keychain tests touch the real OS keychain (test-only entries, deleted afterwards), so they are opt-in:
`cargo test -p sarvam-agent-kit -- --ignored keychain`.

The streaming fixtures in `crates/sarvam-sdk/tests/fixtures` are hand-written from Sarvam's docs, not
recorded; see the README there. The speech, translation and decision tests check requests and
responses against the documented shapes with a local fake server.

### Release

```powershell
./scripts/release.ps1 0.2.0     # sets the version, runs the checks, commits and tags v0.2.0
git push origin main v0.2.0
```

## License

MIT or Apache-2.0, at your option.
