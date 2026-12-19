//! Lamp Nine: a Voice-First NPC for Twilio Conversation Relay.
//!
//! Call the number, and Wren Halloway, keeper of a lighthouse that went dark a
//! century ago, picks up. See README.md for the architecture.

pub mod config;
pub mod llm;
pub mod memory;
pub mod persona;
pub mod protocol;
pub mod security;
pub mod server;
pub mod session;
pub mod wav;
pub mod web_try;

use std::sync::Arc;

/// Build the LLM backend named by `LLM_PROVIDER`.
pub fn build_llm(cfg: &config::Config) -> anyhow::Result<Arc<dyn llm::Llm>> {
    match cfg.llm.provider.as_str() {
        "mock" => Ok(Arc::new(llm::mock::MockLlm::new())),
        "anthropic" => Ok(Arc::new(llm::anthropic::AnthropicLlm::new(
            cfg.llm.clone(),
        )?)),
        "gemini" | "groq" | "openai" => Ok(Arc::new(llm::openai_compat::OpenAiCompatLlm::new(
            cfg.llm.clone(),
        )?)),
        other => anyhow::bail!(
            "unknown LLM_PROVIDER {other:?} (expected anthropic, gemini, groq, openai or mock)"
        ),
    }
}
