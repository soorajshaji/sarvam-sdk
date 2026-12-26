//! An unofficial, pure Rust SDK for Sarvam AI. Not made or endorsed by Sarvam AI.
//!
//! - Chat completions (V2), streamed or not, and a tool-calling agent loop ([`agent`])
//! - Speech to text and text to speech ([`models::speech`])
//! - Translation ([`models::translate`])
//! - Decisions: probabilities for typed questions ([`models::decision`])
//!
//! This crate has no UI or Tauri dependencies.

pub mod agent;
pub mod client;
pub mod error;
pub mod models;
pub mod streaming;

pub use agent::{Agent, RunOptions, RunOutcome, StopReason, Tool, ToolError, ToolRegistry};
pub use client::{SarvamClient, SarvamClientBuilder};
pub use models::{ModelInfo, ReasoningInfo};
pub use streaming::{TurnItem, TurnResult};
pub use error::{ApiErrorInfo, ErrorKind, Result, SarvamError};
pub use models::{
    Answer, ChatRequest, ContentPart, DecisionRequest, DecisionResponse, FunctionCall, FunctionDefinition, Message, Question,
    ReasoningEffort, ReasoningSetting, SpeechToTextRequest, SpeechToTextResponse, StreamEvent, TextToSpeechRequest,
    TextToSpeechResponse, ToolCall, ToolChoice, ToolChoiceMode, ToolDefinition, TranslateRequest, TranslateResponse, Usage,
    UserContent,
};
