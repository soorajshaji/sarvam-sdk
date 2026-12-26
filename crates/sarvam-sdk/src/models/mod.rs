//! Request/response schemas.

pub mod catalog;
pub mod chat;
pub mod decision;
pub mod speech;
pub mod stream;
pub mod translate;

pub use catalog::{parse_model_list, ModelInfo, ReasoningInfo, FALLBACK_MAX_TOKENS};
pub use chat::*;
pub use decision::{Answer, DecisionRequest, DecisionResponse, Question};
pub use speech::{SpeechToTextRequest, SpeechToTextResponse, TextToSpeechRequest, TextToSpeechResponse};
pub use stream::*;
pub use translate::{TranslateRequest, TranslateResponse};
