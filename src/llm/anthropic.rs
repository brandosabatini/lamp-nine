//! Anthropic Messages API client (raw HTTP + SSE; there is no official Rust SDK).
//!
//! Latency notes:
//! * The static persona is sent as the first system block with
//!   `cache_control`, so every turn after the first reads it from the prompt cache.
//! * `output_config.effort` defaults to `low` for fast first tokens.
//! * Text deltas are forwarded to the caller the instant they arrive.

use super::{Llm, LlmRequest, LlmResponse};
use crate::config::LlmConfig;
use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;

pub const API_VERSION: &str = "2026-10-21";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

pub struct AnthropicLlm {
    http: reqwest::Client,
    cfg: LlmConfig,
}

impl AnthropicLlm {
    pub fn new(cfg: LlmConfig) -> anyhow::Result<Self> {
        if cfg.api_key.is_none() {
            bail!("ANTHROPIC_API_KEY is not set");
        }
        let http = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .connect_timeout(std::time::Duration::from_secs(5))
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .build()?;
        Ok(Self { http, cfg })
    }

    fn body(&self, req: &LlmRequest, stream: bool) -> Value {
        let mut body = json!({
            "model": self.cfg.model,
            "max_tokens": self.cfg.max_tokens,
            "stream": stream,
            "system": [
                {"type": "text", "text": req.system_static, "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": req.system_dynamic}
            ],
            "messages": req.messages,
        });
        if req.tools.as_array().is_some_and(|t| !t.is_empty()) {
            body["tools"] = req.tools.clone();
        }
        if !self.cfg.effort.is_empty() && self.cfg.effort != "default" {
            body["output_config"] = json!({"effort": self.cfg.effort});
        }
        if self.cfg.fallbacks == "default" {
            body["fallbacks"] = json!("default");
        }
        body
    }

    fn request(&self, body: &Value) -> reqwest::RequestBuilder {
        let mut rb = self
            .http
            .post(format!(
                "{}/v1/messages",
                self.cfg.base_url.trim_end_matches('/')
            ))
            .header("x-api-key", self.cfg.api_key.as_deref().unwrap_or_default())
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .json(body);
        if self.cfg.fallbacks == "default" {
            rb = rb.header("anthropic-beta", FALLBACK_BETA);
        }
        rb
    }
}

#[async_trait]
impl Llm for AnthropicLlm {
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
                "anthropic HTTP {status}: {}",
                text.chars().take(500).collect::<String>()
            );
        }
        let mut acc = SseAccumulator::default();
        let mut buf = String::new();
        let mut bytes = resp.bytes_stream();
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk.context("reading stream")?;
            buf.push_str(&String::from_utf8_lossy(&chunk));
            // SSE events are separated by a blank line.
            while let Some(pos) = buf.find("\n\n") {
                let event: String = buf.drain(..pos + 2).collect();
                for text in acc.feed_event(&event)? {
                    // Receiver gone means the turn was interrupted: stop reading.
                    if deltas.send(text).await.is_err() {
                        return Err(anyhow!("interrupted"));
                    }
                }
            }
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
        let mut body = self.body(&req, false);
        // empty text blocks are rejected
        body["system"] = json!([{"type": "text", "text": system}]);
        let resp = self.request(&body).send().await?;
        let status = resp.status();
        let v: Value = resp.json().await?;
        if !status.is_success() {
            bail!("anthropic HTTP {status}: {v}");
        }
        Ok(v["content"]
            .as_array()
            .map(|c| {
                c.iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect()
            })
            .unwrap_or_default())
    }
}

/// Incrementally rebuilds the final message from Messages API SSE events.
#[derive(Default, Debug)]
pub struct SseAccumulator {
    blocks: Vec<Value>,
    json_bufs: Vec<String>,
    stop_reason: Option<String>,
    done: bool,
}

impl SseAccumulator {
    /// Feed one SSE event (`event: ...\ndata: {...}\n\n`). Returns new text deltas.
    pub fn feed_event(&mut self, event: &str) -> anyhow::Result<Vec<String>> {
        let mut out = Vec::new();
        for line in event.lines() {
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            let v: Value =
                serde_json::from_str(data).with_context(|| format!("bad SSE json: {data}"))?;
            if let Some(t) = self.feed_data(v)? {
                out.push(t);
            }
        }
        Ok(out)
    }

    fn feed_data(&mut self, v: Value) -> anyhow::Result<Option<String>> {
        let idx = v["index"].as_u64().unwrap_or(0) as usize;
        match v["type"].as_str().unwrap_or_default() {
            "content_block_start" => {
                while self.blocks.len() <= idx {
                    self.blocks.push(Value::Null);
                    self.json_bufs.push(String::new());
                }
                self.blocks[idx] = v["content_block"].clone();
            }
            "content_block_delta" => {
                let Some(block) = self.blocks.get_mut(idx) else {
                    bail!("delta for unknown block {idx}")
                };
                let d = &v["delta"];
                match d["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        let t = d["text"].as_str().unwrap_or_default();
                        let cur = block["text"].as_str().unwrap_or_default().to_string();
                        block["text"] = json!(cur + t);
                        if !t.is_empty() {
                            return Ok(Some(t.to_string()));
                        }
                    }
                    "input_json_delta" => {
                        self.json_bufs[idx].push_str(d["partial_json"].as_str().unwrap_or_default())
                    }
                    "thinking_delta" => {
                        let cur = block["thinking"].as_str().unwrap_or_default().to_string();
                        block["thinking"] = json!(cur + d["thinking"].as_str().unwrap_or_default());
                    }
                    "signature_delta" => block["signature"] = d["signature"].clone(),
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(block) = self.blocks.get_mut(idx)
                    && (block["type"] == "tool_use" || block["type"] == "server_tool_use")
                {
                    let raw = std::mem::take(&mut self.json_bufs[idx]);
                    let input = if raw.trim().is_empty() {
                        json!({})
                    } else {
                        // Tolerate truncated JSON: treat as empty input rather than crash a call.
                        serde_json::from_str(&raw).unwrap_or_else(|_| json!({"_invalid_json": raw}))
                    };
                    block["input"] = input;
                }
            }
            "message_delta" => {
                if let Some(r) = v["delta"]["stop_reason"].as_str() {
                    self.stop_reason = Some(r.to_string());
                }
            }
            "message_stop" => self.done = true,
            "error" => bail!("stream error: {}", v["error"]),
            _ => {} // message_start, ping
        }
        Ok(None)
    }

    pub fn finish(self) -> anyhow::Result<LlmResponse> {
        if !self.done && self.stop_reason.is_none() {
            bail!("stream ended early");
        }
        Ok(LlmResponse {
            content: self.blocks.into_iter().filter(|b| !b.is_null()).collect(),
            stop_reason: self.stop_reason.unwrap_or_else(|| "end_turn".into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(name: &str, data: Value) -> String {
        format!("event: {name}\ndata: {data}\n\n")
    }

    #[test]
    fn rebuilds_text_thinking_and_tool_use() {
        let mut acc = SseAccumulator::default();
        let mut text = Vec::new();
        let events = [
            ev(
                "message_start",
                json!({"type":"message_start","message":{"id":"m"}}),
            ),
            ev(
                "content_block_start",
                json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
            ),
            ev(
                "content_block_delta",
                json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}),
            ),
            ev(
                "content_block_stop",
                json!({"type":"content_block_stop","index":0}),
            ),
            ev(
                "content_block_start",
                json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
            ),
            ev(
                "content_block_delta",
                json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Lamp "}}),
            ),
            ev("ping", json!({"type":"ping"})),
            ev(
                "content_block_delta",
                json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Nine."}}),
            ),
            ev(
                "content_block_stop",
                json!({"type":"content_block_stop","index":1}),
            ),
            ev(
                "content_block_start",
                json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"tu1","name":"uncover_fragment","input":{}}}),
            ),
            ev(
                "content_block_delta",
                json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"fragm"}}),
            ),
            ev(
                "content_block_delta",
                json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"ent\": 3}"}}),
            ),
            ev(
                "content_block_stop",
                json!({"type":"content_block_stop","index":2}),
            ),
            ev(
                "message_delta",
                json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            ),
            ev("message_stop", json!({"type":"message_stop"})),
        ];
        for e in &events {
            text.extend(acc.feed_event(e).unwrap());
        }
        assert_eq!(text, ["Lamp ", "Nine."]);
        let r = acc.finish().unwrap();
        assert_eq!(r.stop_reason, "tool_use");
        assert_eq!(
            r.content[0],
            json!({"type":"thinking","thinking":"","signature":"sig"})
        );
        assert_eq!(r.text(), "Lamp Nine.");
        let tu = r.tool_uses();
        assert_eq!(tu.len(), 1);
        assert_eq!(tu[0].input, json!({"fragment": 3}));
    }

    #[test]
    fn stream_error_is_reported() {
        let mut acc = SseAccumulator::default();
        assert!(
            acc.feed_event(&ev(
                "error",
                json!({"type":"error","error":{"type":"overloaded_error"}})
            ))
            .is_err()
        );
        assert!(SseAccumulator::default().finish().is_err());
    }

    #[test]
    fn request_body_shape() {
        let cfg = LlmConfig {
            provider: "anthropic".into(),
            api_key: Some("k".into()),
            model: "claude-opus-5-5".into(),
            base_url: "https://api.anthropic.com".into(),
            effort: "low".into(),
            max_tokens: 512,
            fallbacks: "default".into(),
            timeout: std::time::Duration::from_secs(5),
        };
        let llm = AnthropicLlm::new(cfg).unwrap();
        let req = LlmRequest {
            system_static: "S".into(),
            system_dynamic: "D".into(),
            messages: vec![super::super::user_text("hi")],
            tools: crate::persona::tools(),
        };
        let b = llm.body(&req, true);
        assert_eq!(b["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(b["output_config"]["effort"], "low");
        assert_eq!(b["fallbacks"], "default");
        assert!(
            b.get("temperature").is_none(),
            "sampling params are rejected on API version {API_VERSION}"
        );
        assert!(b.get("thinking").is_none());
    }
}
