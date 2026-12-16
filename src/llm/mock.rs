//! A deterministic, offline LLM.
//!
//! * In tests, push scripted [`MockTurn`]s to control exactly what "the model" says.
//! * With an empty script it improvises a tiny keyword-driven Keeper, which is
//!   enough to exercise every tool path in the text harness without an API key.

use super::{Llm, LlmRequest, LlmResponse};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Mutex, time::Duration};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Default)]
pub struct MockTurn {
    pub chunks: Vec<String>,
    pub tools: Vec<(String, Value)>,
    pub chunk_delay: Duration,
    pub fail: bool,
}

impl MockTurn {
    pub fn say(text: &str) -> Self {
        Self {
            chunks: text.split_inclusive(' ').map(str::to_string).collect(),
            ..Default::default()
        }
    }
    pub fn tool(mut self, name: &str, input: Value) -> Self {
        self.tools.push((name.to_string(), input));
        self
    }
    pub fn slow(mut self, per_chunk: Duration) -> Self {
        self.chunk_delay = per_chunk;
        self
    }
    pub fn failing() -> Self {
        Self {
            fail: true,
            ..Default::default()
        }
    }
}

#[derive(Default)]
pub struct MockLlm {
    script: Mutex<VecDeque<MockTurn>>,
    requests: Mutex<Vec<LlmRequest>>,
}

impl MockLlm {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn scripted(turns: Vec<MockTurn>) -> Self {
        Self {
            script: Mutex::new(turns.into()),
            ..Default::default()
        }
    }
    pub fn push(&self, t: MockTurn) {
        self.script.lock().unwrap().push_back(t);
    }
    /// Every request the session made, for assertions.
    pub fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn improvise(req: &LlmRequest) -> MockTurn {
        let last = req.messages.last().cloned().unwrap_or(Value::Null);
        let blocks = last["content"].as_array().cloned().unwrap_or_default();
        if let Some(tr) = blocks.iter().find(|b| b["type"] == "tool_result") {
            let content = tr["content"].as_str().unwrap_or_default();
            if let Some(memory) = content.strip_prefix("Memory returns") {
                let memory = memory.split_once(": ").map(|(_, m)| m).unwrap_or(memory);
                let first_sentence = memory.split_inclusive(". ").next().unwrap_or(memory);
                return MockTurn::say(&format!(
                    "Oh. It's coming back to me. {}",
                    first_sentence.trim()
                ));
            }
            return MockTurn::say("There now. Go on, love.");
        }
        let said: String = blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<String>()
            .to_lowercase();
        if said.contains("bye") {
            return MockTurn::default().tool(
                "end_call",
                json!({"farewell": "Mind the rocks, sailor. Good night."}),
            );
        }
        if said.contains("bell") {
            return MockTurn::say("Hark. ").tool("ring_fog_bell", json!({}));
        }
        if let Some(i) = said.find("my name is ") {
            let name: String = said[i + 11..]
                .split_whitespace()
                .next()
                .unwrap_or("")
                .chars()
                .filter(|c| c.is_alphabetic())
                .collect();
            let mut name_cap = name.clone();
            if let Some(f) = name_cap.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            return MockTurn::say(&format!("{name_cap}. I'll write that in the log. "))
                .tool("remember_caller", json!({"name": name_cap}));
        }
        if said.contains("lamp") || said.contains("light") {
            return MockTurn::say("The lamp? Let me think. ")
                .tool("uncover_fragment", json!({"fragment": 1}));
        }
        if said.contains("ship") || said.contains("wreck") {
            return MockTurn::say("Ships. Yes. ").tool("uncover_fragment", json!({"fragment": 3}));
        }
        MockTurn::say("Aye, I hear you over the wind. Tell me more, love?")
    }
}

#[async_trait]
impl Llm for MockLlm {
    async fn stream(
        &self,
        req: LlmRequest,
        deltas: mpsc::Sender<String>,
    ) -> anyhow::Result<LlmResponse> {
        self.requests.lock().unwrap().push(req.clone());
        let turn = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Self::improvise(&req));
        if turn.fail {
            anyhow::bail!("mock failure");
        }
        let mut content = Vec::new();
        let full: String = turn.chunks.concat();
        for c in &turn.chunks {
            if !turn.chunk_delay.is_zero() {
                tokio::time::sleep(turn.chunk_delay).await;
            }
            if deltas.send(c.clone()).await.is_err() {
                anyhow::bail!("interrupted");
            }
        }
        if !full.is_empty() {
            content.push(json!({"type": "text", "text": full}));
        }
        let n = self.requests.lock().unwrap().len();
        for (i, (name, input)) in turn.tools.iter().enumerate() {
            content.push(json!({"type": "tool_use", "id": format!("toolu_mock_{n}_{i}"), "name": name, "input": input}));
        }
        let stop_reason = if turn.tools.is_empty() {
            "end_turn"
        } else {
            "tool_use"
        };
        Ok(LlmResponse {
            content,
            stop_reason: stop_reason.into(),
        })
    }

    async fn complete(&self, _system: &str, user: &str) -> anyhow::Result<String> {
        let gist: String = user
            .chars()
            .rev()
            .take(80)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        Ok(format!(
            "A caller rang in the storm. Last words on the wire: {}",
            gist.trim()
        ))
    }
}
