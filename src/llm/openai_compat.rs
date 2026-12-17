//! OpenAI-compatible Chat Completions client (raw HTTP + SSE).
//!
//! Used for `LLM_PROVIDER=gemini` (Google's free-tier Gemini API through its
//! OpenAI compatibility endpoint), `LLM_PROVIDER=groq` (Groq's free tier) and `LLM_PROVIDER=openai` (any server that
//! speaks Chat Completions: OpenAI, Groq, OpenRouter, a local Ollama...).
//!
//! The session engine keeps history in Messages API shape (content blocks with
//! `tool_use` / `tool_result`). This module translates that history to Chat
//! Completions on the way out and rebuilds content blocks on the way back, so
//! the rest of the code doesn't know which provider is answering.
//!
//! Gemini attaches a "thought signature" to each function call
//! (`extra_content.google.thought_signature`) and rejects the next request if
//! it is not sent back. Any `extra_content` on a tool call is therefore kept on
//! the `tool_use` block and replayed unchanged.

use super::{Llm, LlmRequest, LlmResponse};
use crate::config::LlmConfig;
use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
pub const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const GROQ_BASE_URL: &str = "https://api.groq.com/openai/v1";

pub struct OpenAiCompatLlm {
    http: reqwest::Client,
    cfg: LlmConfig,
}

impl OpenAiCompatLlm {
    pub fn new(cfg: LlmConfig) -> anyhow::Result<Self> {
        if cfg.api_key.is_none() {
            bail!(
                "no API key for LLM_PROVIDER={} (set LLM_API_KEY)",
                cfg.provider
            );
        }
        let http = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .connect_timeout(std::time::Duration::from_secs(5))
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .build()?;
        Ok(Self { http, cfg })
    }

    pub fn body(&self, req: &LlmRequest, stream: bool) -> Value {
        let mut body = json!({
            "model": self.cfg.model,
            "max_tokens": self.cfg.max_tokens,
            "stream": stream,
            "messages": to_chat_messages(req),
        });
        let tools = to_chat_tools(&req.tools);
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
            body["tool_choice"] = json!("auto");
        }
        if !self.cfg.effort.is_empty() && self.cfg.effort != "default" {
            body["reasoning_effort"] = json!(self.cfg.effort);
        }
        body
    }

    fn request(&self, body: &Value) -> reqwest::RequestBuilder {
        self.http
            .post(format!(
                "{}/chat/completions",
                self.cfg.base_url.trim_end_matches('/')
            ))
            .bearer_auth(self.cfg.api_key.as_deref().unwrap_or_default())
            .header("content-type", "application/json")
            .json(body)
    }
}

#[async_trait]
impl Llm for OpenAiCompatLlm {
    async fn stream(
        &self,
        req: LlmRequest,
        deltas: mpsc::Sender<String>,
    ) -> anyhow::Result<LlmResponse> {
        let body = self.body(&req, true);
        let resp = self
            .request(&body)
            .send()
            .await
            .context("sending request")?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            bail!(
                "{} HTTP {status}: {}",
                self.cfg.provider,
                text.chars().take(500).collect::<String>()
            );
        }
        let mut acc = ChatStreamAccumulator::default();
        let mut buf = String::new();
        let mut bytes = resp.bytes_stream();
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk.context("reading stream")?;
            buf.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
            while let Some(pos) = buf.find('\n') {
                let line: String = buf.drain(..pos + 1).collect();
                if let Some(text) = acc.feed_line(&line)?
                    && deltas.send(text).await.is_err()
                {
                    // Receiver gone means the turn was interrupted: stop reading.
                    return Err(anyhow!("interrupted"));
                }
            }
        }
        if !buf.trim().is_empty()
            && let Some(text) = acc.feed_line(&buf)?
        {
            let _ = deltas.send(text).await;
        }
        acc.finish()
    }

    async fn complete(&self, system: &str, user: &str) -> anyhow::Result<String> {
        let req = LlmRequest {
            system_static: system.to_string(),
            system_dynamic: String::new(),
            messages: vec![super::user_text(user)],
            tools: json!([]),
        };
        let body = self.body(&req, false);
        let resp = self.request(&body).send().await?;
        let status = resp.status();
        let v: Value = resp.json().await?;
        if !status.is_success() {
            bail!("{} HTTP {status}: {v}", self.cfg.provider);
        }
        Ok(v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or_default()
            .to_string())
    }
}

/// Messages API tool definitions to Chat Completions `tools`.
pub fn to_chat_tools(tools: &Value) -> Vec<Value> {
    tools
        .as_array()
        .map(|ts| {
            ts.iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t["name"],
                            "description": t["description"],
                            "parameters": t.get("input_schema").cloned()
                                .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                        }
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn block_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Messages API history to Chat Completions messages.
pub fn to_chat_messages(req: &LlmRequest) -> Vec<Value> {
    let mut system = req.system_static.clone();
    if !req.system_dynamic.is_empty() {
        system.push_str("\n\n");
        system.push_str(&req.system_dynamic);
    }
    let mut out = vec![json!({"role": "system", "content": system})];
    for m in &req.messages {
        let role = m["role"].as_str().unwrap_or("user");
        let content = &m["content"];
        let Some(blocks) = content.as_array() else {
            out.push(json!({"role": role, "content": block_text(content)}));
            continue;
        };
        if role == "assistant" {
            let text = block_text(content);
            let calls: Vec<Value> = blocks
                .iter()
                .filter(|b| b["type"] == "tool_use")
                .map(|b| {
                    let mut call = json!({
                        "id": b["id"],
                        "type": "function",
                        "function": {
                            "name": b["name"],
                            "arguments": b.get("input").cloned().unwrap_or_else(|| json!({})).to_string(),
                        }
                    });
                    if let Some(extra) = b.get("extra_content") {
                        call["extra_content"] = extra.clone();
                    }
                    call
                })
                .collect();
            let mut msg = json!({"role": "assistant"});
            msg["content"] = if text.is_empty() && !calls.is_empty() {
                Value::Null
            } else {
                json!(text)
            };
            if !calls.is_empty() {
                msg["tool_calls"] = Value::Array(calls);
            }
            out.push(msg);
        } else {
            // Tool results must directly follow the assistant tool calls,
            // before any new user text.
            for b in blocks.iter().filter(|b| b["type"] == "tool_result") {
                let mut text = block_text(&b["content"]);
                if b["is_error"] == true {
                    text = format!("Error: {text}");
                }
                out.push(json!({
                    "role": "tool",
                    "tool_call_id": b["tool_use_id"],
                    "content": text,
                }));
            }
            let text = block_text(content);
            if !text.is_empty() {
                out.push(json!({"role": "user", "content": text}));
            }
        }
    }
    out
}

#[derive(Debug, Default)]
struct PendingCall {
    id: String,
    name: String,
    args: String,
    extra: Option<Value>,
}

/// Incrementally rebuilds the reply from Chat Completions SSE lines.
#[derive(Debug, Default)]
pub struct ChatStreamAccumulator {
    text: String,
    calls: Vec<PendingCall>,
    finish_reason: Option<String>,
    done: bool,
}

impl ChatStreamAccumulator {
    /// Feed one SSE line (`data: {...}`). Returns a text delta if there is one.
    pub fn feed_line(&mut self, line: &str) -> anyhow::Result<Option<String>> {
        let Some(data) = line.trim().strip_prefix("data:") else {
            return Ok(None);
        };
        let data = data.trim();
        if data.is_empty() {
            return Ok(None);
        }
        if data == "[DONE]" {
            self.done = true;
            return Ok(None);
        }
        let v: Value =
            serde_json::from_str(data).with_context(|| format!("bad SSE json: {data}"))?;
        self.feed_chunk(&v)
    }

    fn feed_chunk(&mut self, v: &Value) -> anyhow::Result<Option<String>> {
        if let Some(err) = v.get("error") {
            bail!("stream error: {err}");
        }
        // Some servers send a bare array of chunks.
        if let Some(arr) = v.as_array() {
            let mut out = String::new();
            for c in arr {
                if let Some(t) = self.feed_chunk(c)? {
                    out.push_str(&t);
                }
            }
            return Ok((!out.is_empty()).then_some(out));
        }
        let choice = &v["choices"][0];
        if let Some(r) = choice["finish_reason"].as_str() {
            self.finish_reason = Some(r.to_string());
        }
        let delta = &choice["delta"];
        if let Some(calls) = delta["tool_calls"].as_array() {
            for c in calls {
                self.feed_tool_call(c);
            }
        }
        let t = delta["content"].as_str().unwrap_or_default();
        if t.is_empty() {
            return Ok(None);
        }
        self.text.push_str(t);
        Ok(Some(t.to_string()))
    }

    fn feed_tool_call(&mut self, c: &Value) {
        let id = c["id"].as_str().unwrap_or_default();
        // Spec says every delta carries `index`; Gemini sometimes sends whole
        // calls without one, so fall back to matching on id.
        let idx = match c["index"].as_u64() {
            Some(i) => i as usize,
            None if !id.is_empty() && !self.calls.iter().any(|p| p.id == id) => self.calls.len(),
            None if !id.is_empty() => self.calls.iter().position(|p| p.id == id).unwrap_or(0),
            None => self.calls.len().saturating_sub(1),
        };
        while self.calls.len() <= idx {
            self.calls.push(PendingCall::default());
        }
        let p = &mut self.calls[idx];
        if !id.is_empty() {
            p.id = id.to_string();
        }
        if let Some(n) = c["function"]["name"].as_str()
            && !n.is_empty()
        {
            p.name = n.to_string();
        }
        if let Some(a) = c["function"]["arguments"].as_str() {
            p.args.push_str(a);
        }
        if let Some(extra) = c.get("extra_content") {
            p.extra = Some(extra.clone());
        }
    }

    pub fn finish(self) -> anyhow::Result<LlmResponse> {
        if !self.done && self.finish_reason.is_none() {
            bail!("stream ended early");
        }
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(json!({"type": "text", "text": self.text}));
        }
        let has_calls = self.calls.iter().any(|c| !c.name.is_empty());
        for (i, c) in self.calls.into_iter().enumerate() {
            if c.name.is_empty() {
                continue;
            }
            let input = if c.args.trim().is_empty() {
                json!({})
            } else {
                serde_json::from_str(&c.args).unwrap_or_else(|_| json!({"_invalid_json": c.args}))
            };
            let id = if c.id.is_empty() {
                format!("call_{i}")
            } else {
                c.id
            };
            let mut block = json!({"type": "tool_use", "id": id, "name": c.name, "input": input});
            if let Some(extra) = c.extra {
                block["extra_content"] = extra;
            }
            content.push(block);
        }
        // Gemini may report finish_reason "stop" even when it called tools.
        let stop_reason = if has_calls {
            "tool_use"
        } else {
            match self.finish_reason.as_deref() {
                Some("length") => "max_tokens",
                Some("content_filter") => "refusal",
                _ => "end_turn",
            }
        };
        Ok(LlmResponse {
            content,
            stop_reason: stop_reason.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(v: Value) -> String {
        format!("data: {v}\n")
    }

    #[test]
    fn rebuilds_text_and_indexed_tool_calls() {
        let mut acc = ChatStreamAccumulator::default();
        let mut text = Vec::new();
        for l in [
            line(json!({"choices":[{"delta":{"role":"assistant","content":"Lamp "}}]})),
            "\n".to_string(),
            line(json!({"choices":[{"delta":{"content":"Nine."}}]})),
            line(
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"uncover_fragment","arguments":"{\"fragm"}}]}}]}),
            ),
            line(
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"ent\": 3}"}}]}}]}),
            ),
            line(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
            "data: [DONE]\n".to_string(),
        ] {
            text.extend(acc.feed_line(&l).unwrap());
        }
        assert_eq!(text, ["Lamp ", "Nine."]);
        let r = acc.finish().unwrap();
        assert_eq!(r.stop_reason, "tool_use");
        assert_eq!(r.text(), "Lamp Nine.");
        let tu = r.tool_uses();
        assert_eq!(tu.len(), 1);
        assert_eq!(tu[0].id, "c1");
        assert_eq!(tu[0].input, json!({"fragment": 3}));
    }

    #[test]
    fn gemini_unindexed_calls_keep_thought_signature() {
        let mut acc = ChatStreamAccumulator::default();
        let sig = json!({"google": {"thought_signature": "CvcQ=="}});
        acc.feed_line(&line(json!({"choices":[{"delta":{"tool_calls":[
            {"id":"a","type":"function","extra_content":sig,"function":{"name":"ring_fog_bell","arguments":"{}"}},
            {"id":"b","type":"function","function":{"name":"remember_caller","arguments":"{\"name\":\"Brando\"}"}}
        ]},"finish_reason":"stop"}]})))
        .unwrap();
        let r = acc.finish().unwrap();
        // "stop" with tool calls still means the tools must run.
        assert_eq!(r.stop_reason, "tool_use");
        assert_eq!(r.content.len(), 2);
        assert_eq!(r.content[0]["extra_content"], sig);
        assert_eq!(r.tool_uses()[1].input, json!({"name": "Brando"}));

        // The signature goes back on the replayed tool call.
        let req = LlmRequest {
            system_static: "S".into(),
            system_dynamic: "D".into(),
            messages: vec![
                super::super::user_text("hello"),
                json!({"role": "assistant", "content": r.content}),
                json!({"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "a", "content": "Done."},
                    {"type": "tool_result", "tool_use_id": "b", "content": "No.", "is_error": true},
                    {"type": "text", "text": "(note)"}
                ]}),
            ],
            tools: json!([]),
        };
        let msgs = to_chat_messages(&req);
        assert_eq!(msgs[0], json!({"role": "system", "content": "S\n\nD"}));
        assert_eq!(msgs[1], json!({"role": "user", "content": "hello"}));
        assert_eq!(msgs[2]["content"], Value::Null);
        assert_eq!(msgs[2]["tool_calls"][0]["extra_content"], sig);
        assert_eq!(
            msgs[2]["tool_calls"][1]["function"]["arguments"],
            "{\"name\":\"Brando\"}"
        );
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "a");
        assert_eq!(msgs[4]["content"], "Error: No.");
        assert_eq!(msgs[5], json!({"role": "user", "content": "(note)"}));
    }

    #[test]
    fn errors_and_truncation_are_reported() {
        let mut acc = ChatStreamAccumulator::default();
        assert!(
            acc.feed_line(&line(json!({"error":{"code":429,"message":"quota"}})))
                .is_err()
        );
        assert!(ChatStreamAccumulator::default().finish().is_err());
    }

    #[test]
    fn request_body_shape() {
        let cfg = LlmConfig {
            provider: "gemini".into(),
            api_key: Some("k".into()),
            model: "gemini-3.8-flash".into(),
            base_url: GEMINI_BASE_URL.into(),
            effort: "low".into(),
            max_tokens: 512,
            fallbacks: "default".into(),
            timeout: std::time::Duration::from_secs(5),
        };
        let llm = OpenAiCompatLlm::new(cfg).unwrap();
        let req = LlmRequest {
            system_static: "S".into(),
            system_dynamic: "D".into(),
            messages: vec![super::super::user_text("hi")],
            tools: crate::persona::tools(),
        };
        let b = llm.body(&req, true);
        assert_eq!(b["model"], "gemini-3.8-flash");
        assert_eq!(b["reasoning_effort"], "low");
        assert_eq!(b["tools"][0]["type"], "function");
        assert!(b["tools"][0]["function"]["parameters"].is_object());
        assert!(b.get("fallbacks").is_none());
    }
}
