//! Speech to text (`POST /speech-to-text`, Saaras) and text to speech
//! (`POST /text-to-speech`, Bulbul).
//!
//! Language codes, speakers and models are plain strings: Sarvam adds them
//! often, and each endpoint accepts its own list. The constants below are
//! the current recommended models.

use base64::Engine;
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::error::SarvamError;

/// Recommended speech-to-text model.
pub const SAARAS_V4: &str = "saaras:v4";
/// Recommended text-to-speech model (200+ persona voices such as `simran_en_customer`).
pub const BULBUL_V4_FLASH: &str = "bulbul:v4-flash";
/// Older text-to-speech model with 37 named speakers such as `shubh`.
pub const BULBUL_V3: &str = "bulbul:v3";
/// Longest text `POST /text-to-speech` accepts, in characters.
pub const TTS_MAX_CHARS: usize = 2500;
/// Pass as `language_code` to let speech to text detect the language.
pub const UNKNOWN_LANGUAGE: &str = "unknown";

/// What speech to text returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SttMode {
    /// The original language, formatted, with numbers normalised (default).
    Transcribe,
    /// Translated to English.
    Translate,
    /// Word for word, keeping filler words and spoken numbers.
    Verbatim,
    /// Romanised (Latin script).
    Translit,
    /// English words in English, Indic words in their own script.
    Codemix,
}

impl SttMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SttMode::Transcribe => "transcribe",
            SttMode::Translate => "translate",
            SttMode::Verbatim => "verbatim",
            SttMode::Translit => "translit",
            SttMode::Codemix => "codemix",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TimestampGranularity {
    /// One entry per word (`saaras:v4` only, not in `translate` mode).
    Word,
    /// One entry per chunk of audio.
    Segment,
}

impl TimestampGranularity {
    pub fn as_str(self) -> &'static str {
        match self {
            TimestampGranularity::Word => "word",
            TimestampGranularity::Segment => "segment",
        }
    }
}

/// `POST /speech-to-text`: audio of up to 30 seconds.
#[derive(Debug, Clone)]
pub struct SpeechToTextRequest {
    /// The audio file's bytes: WAV, MP3, AAC, OGG, OPUS, FLAC, M4A, WebM and others.
    pub audio: Bytes,
    /// File name sent with the audio, such as `clip.wav`. The extension helps the API detect the format.
    pub file_name: String,
    /// Defaults to [`SAARAS_V4`] here; always sent, as Sarvam recommends.
    pub model: String,
    pub mode: Option<SttMode>,
    /// BCP-47 code such as `hi-IN`, or [`UNKNOWN_LANGUAGE`] to detect it.
    pub language_code: Option<String>,
    pub timestamp_granularity: Option<TimestampGranularity>,
    /// Only needed for raw PCM (`pcm_s16le`, 16 kHz mono).
    pub input_audio_codec: Option<String>,
    /// Up to 50 names, places or terms to bias recognition toward (`saaras:v4` only).
    pub keyterms: Vec<String>,
}

impl SpeechToTextRequest {
    pub fn new(audio: impl Into<Bytes>, file_name: impl Into<String>) -> Self {
        SpeechToTextRequest {
            audio: audio.into(),
            file_name: file_name.into(),
            model: SAARAS_V4.into(),
            mode: None,
            language_code: None,
            timestamp_granularity: None,
            input_audio_codec: None,
            keyterms: Vec::new(),
        }
    }

    pub fn model(mut self, m: impl Into<String>) -> Self {
        self.model = m.into();
        self
    }
    pub fn mode(mut self, m: SttMode) -> Self {
        self.mode = Some(m);
        self
    }
    pub fn language(mut self, code: impl Into<String>) -> Self {
        self.language_code = Some(code.into());
        self
    }
    pub fn timestamps(mut self, g: TimestampGranularity) -> Self {
        self.timestamp_granularity = Some(g);
        self
    }
    pub fn keyterms<I, S>(mut self, terms: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.keyterms = terms.into_iter().map(Into::into).collect();
        self
    }

    /// The multipart form. Built fresh for each attempt, since a form can only be sent once.
    pub(crate) fn form(&self) -> Result<reqwest::multipart::Form, SarvamError> {
        if self.audio.is_empty() {
            return Err(SarvamError::Config("the audio is empty".into()));
        }
        let part = reqwest::multipart::Part::stream(self.audio.clone()).file_name(self.file_name.clone());
        let mut form = reqwest::multipart::Form::new().part("file", part).text("model", self.model.clone());
        if let Some(m) = self.mode {
            form = form.text("mode", m.as_str());
        }
        if let Some(l) = &self.language_code {
            form = form.text("language_code", l.clone());
        }
        if let Some(g) = self.timestamp_granularity {
            form = form.text("timestamp_granularity", g.as_str());
        }
        if let Some(c) = &self.input_audio_codec {
            form = form.text("input_audio_codec", c.clone());
        }
        if !self.keyterms.is_empty() {
            form = form.text("keyterms", serde_json::to_string(&self.keyterms).unwrap_or_default());
        }
        Ok(form)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WordTimestamp {
    pub text: String,
    /// Seconds from the start; `None` if the word couldn't be timed.
    pub start: Option<f64>,
    pub end: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentTimestamp {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeechToTextResponse {
    #[serde(default)]
    pub request_id: Option<String>,
    pub transcript: String,
    /// The language spoken (the main one if several); `None` if none was detected.
    #[serde(default)]
    pub language_code: Option<String>,
    /// How sure the API is of `language_code`, 0 to 1, when it detected the language.
    #[serde(default)]
    pub language_probability: Option<f64>,
    #[serde(default)]
    pub words: Vec<WordTimestamp>,
    #[serde(default)]
    pub segments: Vec<SegmentTimestamp>,
}

/// Format of the audio text to speech returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioCodec {
    Wav,
    Mp3,
    Linear16,
    Mulaw,
    Alaw,
    /// Needs a sample rate of 8000, 16000, 24000 or 48000 Hz.
    Opus,
    Flac,
    Aac,
}

/// `POST /text-to-speech`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextToSpeechRequest {
    /// Up to [`TTS_MAX_CHARS`] characters. Write Indic words in their own script.
    pub text: String,
    /// One of `bn-IN`, `en-IN`, `gu-IN`, `hi-IN`, `kn-IN`, `ml-IN`, `mr-IN`, `od-IN`, `pa-IN`, `ta-IN`, `te-IN`.
    pub language_code: String,
    /// Defaults to [`BULBUL_V4_FLASH`] here; always sent, as Sarvam recommends.
    pub model: String,
    /// A voice of the chosen model, lowercase, such as `simran_en_customer` (v4) or `shubh` (v3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    /// -0.5 to 0.5.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pitch: Option<f32>,
    /// 0.5 to 2.0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pace: Option<f32>,
    /// 0.1 to 2.5.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loudness: Option<f32>,
    /// 0.01 to 1.0; lower is steadier.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// 8000, 16000, 22050 (default), 24000, 32000, 44100 or 48000.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speech_sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_audio_codec: Option<AudioCodec>,
    /// Normalise English words, numbers and dates before speaking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_preprocessing: Option<bool>,
    /// A pronunciation dictionary id (`p_` and 8 hex characters).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dict_id: Option<String>,
}

impl TextToSpeechRequest {
    pub fn new(text: impl Into<String>, language_code: impl Into<String>) -> Self {
        TextToSpeechRequest {
            text: text.into(),
            language_code: language_code.into(),
            model: BULBUL_V4_FLASH.into(),
            speaker: None,
            pitch: None,
            pace: None,
            loudness: None,
            temperature: None,
            speech_sample_rate: None,
            output_audio_codec: None,
            enable_preprocessing: None,
            dict_id: None,
        }
    }

    pub fn model(mut self, m: impl Into<String>) -> Self {
        self.model = m.into();
        self
    }
    pub fn speaker(mut self, s: impl Into<String>) -> Self {
        self.speaker = Some(s.into());
        self
    }
    pub fn pace(mut self, p: f32) -> Self {
        self.pace = Some(p);
        self
    }
    pub fn codec(mut self, c: AudioCodec) -> Self {
        self.output_audio_codec = Some(c);
        self
    }
    pub fn sample_rate(mut self, hz: u32) -> Self {
        self.speech_sample_rate = Some(hz);
        self
    }

    /// Catch the mistakes that would only come back as a `400`.
    pub(crate) fn check(&self) -> Result<(), SarvamError> {
        let n = self.text.chars().count();
        if n == 0 || n > TTS_MAX_CHARS {
            return Err(SarvamError::Config(format!("text must be 1 to {TTS_MAX_CHARS} characters, not {n}")));
        }
        let range = |name: &str, v: Option<f32>, lo: f32, hi: f32| match v {
            Some(x) if !(lo..=hi).contains(&x) => Err(SarvamError::Config(format!("{name} must be {lo} to {hi}, not {x}"))),
            _ => Ok(()),
        };
        range("pitch", self.pitch, -0.5, 0.5)?;
        range("pace", self.pace, 0.5, 2.0)?;
        range("loudness", self.loudness, 0.1, 2.5)?;
        range("temperature", self.temperature, 0.01, 1.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextToSpeechResponse {
    #[serde(default)]
    pub request_id: Option<String>,
    /// Base64 audio, in the requested codec (WAV by default).
    pub audios: Vec<String>,
}

impl TextToSpeechResponse {
    /// Each audio decoded to bytes, ready to write to a file or play.
    pub fn decode(&self) -> Result<Vec<Vec<u8>>, SarvamError> {
        self.audios
            .iter()
            .map(|a| base64::engine::general_purpose::STANDARD.decode(a.trim()).map_err(|e| SarvamError::Decode(format!("audio is not valid base64: {e}"))))
            .collect()
    }
}
