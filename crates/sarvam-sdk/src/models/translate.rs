//! Translate short text (`POST /translate`, Mayura and Sarvam Translate).

use serde::{Deserialize, Serialize};

use crate::error::SarvamError;

/// 11 languages, every mode and output script, and `auto` source detection. Up to 1,000 characters.
pub const MAYURA_V1: &str = "mayura:v1";
/// All 22 scheduled languages of India, formal mode only. Up to 2,000 characters.
pub const SARVAM_TRANSLATE_V1: &str = "sarvam-translate:v1";
/// Pass as the source language to let `mayura:v1` detect it.
pub const AUTO: &str = "auto";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TranslateMode {
    Formal,
    ModernColloquial,
    ClassicColloquial,
    CodeMixed,
}

/// Script of the translated text (`mayura:v1` only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputScript {
    /// Latin script, such as `aapka EMI pending hai`.
    Roman,
    FullyNative,
    SpokenFormInNative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NumeralsFormat {
    /// 0-9 (default).
    International,
    /// The language's own digits, such as ९८४०.
    Native,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeakerGender {
    Male,
    Female,
}

/// `POST /translate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslateRequest {
    pub input: String,
    /// BCP-47 code such as `en-IN`, or [`AUTO`] (`mayura:v1` only).
    pub source_language_code: String,
    pub target_language_code: String,
    /// Defaults to [`MAYURA_V1`] here.
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<TranslateMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_script: Option<OutputScript>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub numerals_format: Option<NumeralsFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speaker_gender: Option<SpeakerGender>,
}

impl TranslateRequest {
    pub fn new(input: impl Into<String>, source: impl Into<String>, target: impl Into<String>) -> Self {
        TranslateRequest {
            input: input.into(),
            source_language_code: source.into(),
            target_language_code: target.into(),
            model: MAYURA_V1.into(),
            mode: None,
            output_script: None,
            numerals_format: None,
            speaker_gender: None,
        }
    }

    pub fn model(mut self, m: impl Into<String>) -> Self {
        self.model = m.into();
        self
    }
    pub fn mode(mut self, m: TranslateMode) -> Self {
        self.mode = Some(m);
        self
    }
    pub fn output_script(mut self, s: OutputScript) -> Self {
        self.output_script = Some(s);
        self
    }
    pub fn numerals(mut self, n: NumeralsFormat) -> Self {
        self.numerals_format = Some(n);
        self
    }
    pub fn speaker_gender(mut self, g: SpeakerGender) -> Self {
        self.speaker_gender = Some(g);
        self
    }

    pub(crate) fn check(&self) -> Result<(), SarvamError> {
        let max = if self.model == SARVAM_TRANSLATE_V1 { 2000 } else { 1000 };
        let n = self.input.chars().count();
        if n == 0 || n > max {
            return Err(SarvamError::Config(format!("{} translates 1 to {max} characters, not {n}", self.model)));
        }
        if self.source_language_code == AUTO && self.model == SARVAM_TRANSLATE_V1 {
            return Err(SarvamError::Config("only mayura:v1 detects the source language; set source_language_code".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslateResponse {
    #[serde(default)]
    pub request_id: Option<String>,
    pub translated_text: String,
    /// The source language, as given or as detected.
    pub source_language_code: String,
}
