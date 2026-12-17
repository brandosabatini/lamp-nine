//! LLM abstraction. The session engine only needs "stream text for this
//! conversation, and tell me the final content blocks", so providers are
//! swappable (Anthropic or Gemini/OpenAI-compatible in production, a scripted mock
//! in tests and offline).

pub mod anthropic;
pub mod mock;
pub mod openai_compat;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct LlmRequest {
    /// Static persona (cacheable) followed by the per-call dossier.
    pub system_static: String,
    pub system_dynamic: String,
    /// Messages API format: `[{role, content}]`, content may be a string or blocks.
    pub messages: Vec<Value>,
    pub tools: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LlmResponse {
    /// Final assistant content blocks (text, tool_use, thinking...), to be
    /// appended to history unchanged.
    pub content: Vec<Value>,
    pub stop_reason: String,
}

impl LlmResponse {
    pub fn tool_uses(&self) -> Vec<ToolUse> {
        self.content
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .map(|b| ToolUse {
                id: b["id"].as_str().unwrap_or_default().to_string(),
                name: b["name"].as_str().unwrap_or_default().to_string(),
                input: b.get("input").cloned().unwrap_or_else(|| json!({})),
            })
            .collect()
    }

    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolUse {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[async_trait]
pub trait Llm: Send + Sync {
    /// Stream a response. Text deltas are sent on `deltas` as they arrive.
    async fn stream(
        &self,
        req: LlmRequest,
        deltas: mpsc::Sender<String>,
    ) -> anyhow::Result<LlmResponse>;

    /// One-shot, non-streaming completion (used for end-of-call logbook summaries).
    async fn complete(&self, system: &str, user: &str) -> anyhow::Result<String>;
}

pub fn user_text(text: &str) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}]})
}

pub fn assistant_text(text: &str) -> Value {
    json!({"role": "assistant", "content": [{"type": "text", "text": text}]})
}
