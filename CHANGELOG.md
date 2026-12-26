# Changelog

All notable changes. Versions follow [semantic versioning](https://semver.org/); before 1.0 a minor
version may break the API. Each release has an **Upgrading** section when you need to change anything.

## [0.1.1] - unreleased

### Fixed
- CI on Linux and macOS: a test import used only on Windows was unused there, which `clippy -D warnings`
  refuses. No change to the library itself; 0.1.0 and 0.1.1 behave the same.

## [0.1.0] - 2026-12-26

First release as its own repository.

### Added
- `SarvamClient::speech_to_text` (`POST /speech-to-text`, `saaras:v4`): modes, language detection,
  word and segment timestamps, key terms.
- `SarvamClient::text_to_speech` (`POST /text-to-speech`, `bulbul:v4-flash` and `bulbul:v3`), with
  `TextToSpeechResponse::decode` for the audio bytes.
- `SarvamClient::translate` (`POST /translate`, `mayura:v1` and `sarvam-translate:v1`).
- `SarvamClient::decide` (`POST /v2/systemone`, `sarvam-prism` and `clef`): yes/no, choice and score questions.
- `ApiErrorInfo::param`: the field at fault, when the API names one.
- Example `speech_and_text`.

### Changed
- The client crate is now `sarvam-sdk` (was `sarvam-rs`, a name already used on crates.io by another project).
- The keychain service for the API key is now `sarvam` (was `sarvam-desktop`).

### Upgrading
- Depend on `sarvam-sdk` and replace `sarvam_rs::` with `sarvam_sdk::` in your code.
- Nothing to do for the keychain: a key under `sarvam-desktop` is copied to `sarvam` on first read, and
  the old entry is kept.
