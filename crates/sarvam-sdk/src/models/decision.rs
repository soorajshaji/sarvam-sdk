//! Decisions (`POST /v2/systemone`, Sarvam Prism and Clef): ask typed
//! questions about one input and get a probability for every option. The
//! model writes no text, so there is nothing to parse.
//!
//! ```
//! use sarvam_sdk::models::decision::{DecisionRequest, Question};
//!
//! let req = DecisionRequest::new("All checkout payments are failing.")
//!     .question("urgent", Question::yes_no("Is this urgent?"))
//!     .question("team", Question::choice([("billing", "Payments"), ("technical", "Bugs or outages")]))
//!     .question("severity", Question::score(["minor", "major", "critical"]));
//! assert_eq!(req.questions.len(), 3);
//! ```

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::SarvamError;

/// Text only; 2-255 options per choice, 2-10 levels per score.
pub const SARVAM_PRISM: &str = "sarvam-prism";
/// Also reads base64 images; 1-255 options, 1-10 levels; identical requests give identical answers.
pub const CLEF: &str = "clef";

/// One question about the input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Question {
    /// Yes or no. Send `instructions`, `criteria`, or both.
    Noul {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        criteria: Option<YesNoCriteria>,
    },
    /// One of your options: option id to when it applies.
    Choice {
        criteria: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<Value>,
    },
    /// A level on your scale, lowest first.
    Score {
        criteria: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<Value>,
    },
}

/// When the answer is yes and when it is no.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct YesNoCriteria {
    #[serde(rename = "true", default, skip_serializing_if = "Option::is_none")]
    pub yes: Option<String>,
    #[serde(rename = "false", default, skip_serializing_if = "Option::is_none")]
    pub no: Option<String>,
}

impl Question {
    pub fn yes_no(instructions: impl Into<String>) -> Self {
        Question::Noul { instructions: Some(Value::String(instructions.into())), criteria: None }
    }

    /// `(option id, when it applies)` pairs.
    pub fn choice<I, K, V>(options: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        Question::Choice { criteria: options.into_iter().map(|(k, v)| (k.into(), v.into())).collect(), instructions: None }
    }

    /// Level descriptions, lowest first.
    pub fn score<I, S>(levels: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Question::Score { criteria: levels.into_iter().map(Into::into).collect(), instructions: None }
    }

    /// Set or replace the question's instructions.
    pub fn instructions(mut self, text: impl Into<String>) -> Self {
        let v = Some(Value::String(text.into()));
        match &mut self {
            Question::Noul { instructions, .. } | Question::Choice { instructions, .. } | Question::Score { instructions, .. } => *instructions = v,
        }
        self
    }
}

/// `POST /v2/systemone`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionRequest {
    /// Defaults to [`SARVAM_PRISM`] here.
    pub model: String,
    /// The input: text, or any JSON value (sent as compact JSON). Never truncated.
    pub state: Value,
    /// Your question id to the question. Answers come back under the same ids.
    pub questions: BTreeMap<String, Question>,
    /// Base64 images, `clef` only. URLs are refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

impl DecisionRequest {
    pub fn new(state: impl Into<Value>) -> Self {
        DecisionRequest { model: SARVAM_PRISM.into(), state: state.into(), questions: BTreeMap::new(), images: Vec::new() }
    }

    pub fn model(mut self, m: impl Into<String>) -> Self {
        self.model = m.into();
        self
    }

    pub fn question(mut self, id: impl Into<String>, q: Question) -> Self {
        self.questions.insert(id.into(), q);
        self
    }

    pub(crate) fn check(&self) -> Result<(), SarvamError> {
        if self.questions.is_empty() {
            return Err(SarvamError::Config("ask at least one question".into()));
        }
        if !self.images.is_empty() && self.model != CLEF {
            return Err(SarvamError::Config(format!("only {CLEF} reads images")));
        }
        let min = if self.model == CLEF { 1 } else { 2 };
        for (id, q) in &self.questions {
            let bad = |what: &str, n: usize, lo: usize, hi: usize| {
                Err(SarvamError::Config(format!("question '{id}': {} takes {lo} to {hi} {what}, not {n}", self.model)))
            };
            match q {
                Question::Choice { criteria, .. } if !(min..=255).contains(&criteria.len()) => return bad("options", criteria.len(), min, 255),
                Question::Score { criteria, .. } if !(min..=10).contains(&criteria.len()) => return bad("levels", criteria.len(), min, 10),
                Question::Noul { instructions: None, criteria: None } => {
                    return Err(SarvamError::Config(format!("question '{id}': a yes/no question needs instructions or criteria")))
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// The answer to one question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Answer {
    Noul {
        /// Probability of yes, 0 to 1.
        noul: f64,
    },
    Choice {
        /// The most likely option id.
        choice: String,
        /// 0 for an even split, 1 for certain. Use `probabilities[choice]` for the probability itself.
        confidence: f64,
        /// Every option's probability; they sum to 1.
        probabilities: BTreeMap<String, f64>,
    },
    Score {
        /// Expected level, 0-based, lowest first (for example 3.83).
        score: f64,
        confidence: f64,
        /// Keyed "0", "1", ... in your order.
        probabilities: BTreeMap<String, f64>,
        /// Your level descriptions, keyed the same way.
        legend: BTreeMap<String, String>,
    },
}

impl Answer {
    /// Probability of yes, for a yes/no answer.
    pub fn yes(&self) -> Option<f64> {
        match self {
            Answer::Noul { noul } => Some(*noul),
            _ => None,
        }
    }

    /// The chosen option id, for a choice answer.
    pub fn choice(&self) -> Option<&str> {
        match self {
            Answer::Choice { choice, .. } => Some(choice),
            _ => None,
        }
    }

    /// The expected level, for a score answer.
    pub fn score(&self) -> Option<f64> {
        match self {
            Answer::Score { score, .. } => Some(*score),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionUsage {
    pub input_tokens: u64,
    /// Always 0: the model returns probabilities, not text.
    #[serde(default)]
    pub output_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionResponse {
    pub model: String,
    /// One answer per question, under your question ids.
    pub answers: BTreeMap<String, Answer>,
    #[serde(default)]
    pub usage: DecisionUsage,
}
