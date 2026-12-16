//! Twilio Conversation Relay WebSocket protocol.
//!
//! Reference: <https://www.twilio.com/docs/voice/conversationrelay/websocket-messages>
//!
//! Incoming messages are sent by Twilio to our server; outgoing messages are
//! sent by us to Twilio. Unknown incoming message types are preserved as
//! [`Incoming::Unknown`] so that a protocol addition never crashes a live call.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// The `setup` message, sent once when the WebSocket session starts.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Setup {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub account_sid: String,
    #[serde(default)]
    pub call_sid: String,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub direction: String,
    #[serde(default)]
    pub caller_name: Option<String>,
    #[serde(default)]
    pub call_type: Option<String>,
    #[serde(default)]
    pub call_status: Option<String>,
    #[serde(default)]
    pub custom_parameters: HashMap<String, String>,
}

/// Messages Twilio sends to us.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum Incoming {
    Setup(Setup),
    /// A transcribed caller utterance. `last == false` only when
    /// `partialPrompts` is enabled in TwiML.
    Prompt {
        voice_prompt: String,
        lang: Option<String>,
        last: bool,
    },
    Dtmf {
        digit: String,
    },
    /// The caller spoke over the agent. `utterance` is the text the caller
    /// actually heard before TTS was cut.
    Interrupt {
        utterance: String,
        duration_ms: u64,
    },
    Info {
        name: String,
        value: Value,
    },
    Error {
        description: String,
    },
    Unknown(Value),
}

impl Incoming {
    pub fn parse(raw: &str) -> Result<Incoming, serde_json::Error> {
        let v: Value = serde_json::from_str(raw)?;
        Ok(Self::from_value(v))
    }

    pub fn from_value(v: Value) -> Incoming {
        let s = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        match v.get("type").and_then(Value::as_str).unwrap_or_default() {
            "setup" => match serde_json::from_value::<Setup>(v.clone()) {
                Ok(setup) => Incoming::Setup(setup),
                Err(_) => Incoming::Unknown(v),
            },
            "prompt" => Incoming::Prompt {
                voice_prompt: s("voicePrompt"),
                lang: v.get("lang").and_then(Value::as_str).map(str::to_string),
                last: v.get("last").and_then(Value::as_bool).unwrap_or(true),
            },
            "dtmf" => Incoming::Dtmf { digit: s("digit") },
            "interrupt" => {
                // The docs have used both spellings over time; accept either.
                let utterance = v
                    .get("utteranceUntilInterrupt")
                    .or_else(|| v.get("utteranceUntilInterrupted"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let duration_ms = v
                    .get("durationUntilInterruptMs")
                    .or_else(|| v.get("durationUntilInterruptedMs"))
                    .and_then(|d| {
                        d.as_u64()
                            .or_else(|| d.as_str().and_then(|s| s.parse().ok()))
                    })
                    .unwrap_or(0);
                Incoming::Interrupt {
                    utterance,
                    duration_ms,
                }
            }
            "info" => Incoming::Info {
                name: s("name"),
                value: v.get("value").cloned().unwrap_or(Value::Null),
            },
            "error" => Incoming::Error {
                description: s("description"),
            },
            _ => Incoming::Unknown(v),
        }
    }
}

/// Messages we send to Twilio.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Outgoing {
    /// A chunk of text to speak. Send `last: true` to flush the TTS buffer.
    #[serde(rename_all = "camelCase")]
    Text {
        token: String,
        last: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        lang: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        interruptible: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        preemptible: Option<bool>,
    },
    /// Play an audio file (our fog bell).
    #[serde(rename_all = "camelCase")]
    Play {
        source: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        r#loop: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        preemptible: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        interruptible: Option<bool>,
    },
    /// Switch TTS / STT language or voice mid-call.
    #[serde(rename_all = "camelCase")]
    Language {
        #[serde(skip_serializing_if = "Option::is_none")]
        tts_language: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        transcription_language: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tts_provider: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        voice: Option<String>,
    },
    SendDigits {
        digits: String,
    },
    /// End the session. `handoffData` is delivered to the `<Connect action>` URL.
    #[serde(rename_all = "camelCase")]
    End {
        #[serde(skip_serializing_if = "Option::is_none")]
        handoff_data: Option<String>,
    },
}

impl Outgoing {
    pub fn token(token: impl Into<String>, last: bool) -> Self {
        Outgoing::Text {
            token: token.into(),
            last,
            lang: None,
            interruptible: None,
            preemptible: None,
        }
    }

    /// A complete utterance in one message.
    pub fn say(text: impl Into<String>) -> Self {
        Self::token(text, true)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("Outgoing always serializes")
    }

    /// The spoken text in this message, if any.
    pub fn spoken(&self) -> Option<&str> {
        match self {
            Outgoing::Text { token, .. } => Some(token),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_setup() {
        let raw = json!({
            "type": "setup", "sessionId": "VX1", "accountSid": "AC1", "callSid": "CA1",
            "from": "+15551234567", "to": "+15557654321", "direction": "inbound",
            "callerName": "", "callType": "PSTN", "callStatus": "RINGING",
            "customParameters": {"ticket": "abc"}
        })
        .to_string();
        match Incoming::parse(&raw).unwrap() {
            Incoming::Setup(s) => {
                assert_eq!(s.call_sid, "CA1");
                assert_eq!(s.from, "+15551234567");
                assert_eq!(s.custom_parameters.get("ticket").unwrap(), "abc");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn parses_prompt_and_dtmf() {
        let p = Incoming::parse(
            r#"{"type":"prompt","voicePrompt":"Hello?","lang":"en-US","last":true}"#,
        )
        .unwrap();
        assert_eq!(
            p,
            Incoming::Prompt {
                voice_prompt: "Hello?".into(),
                lang: Some("en-US".into()),
                last: true
            }
        );
        let d = Incoming::parse(r#"{"type":"dtmf","digit":"9"}"#).unwrap();
        assert_eq!(d, Incoming::Dtmf { digit: "9".into() });
    }

    #[test]
    fn parses_interrupt_both_spellings() {
        let a = Incoming::parse(r#"{"type":"interrupt","utteranceUntilInterrupt":"The fog","durationUntilInterruptMs":"1200"}"#).unwrap();
        let b = Incoming::parse(r#"{"type":"interrupt","utteranceUntilInterrupted":"The fog","durationUntilInterruptedMs":1200}"#).unwrap();
        let expected = Incoming::Interrupt {
            utterance: "The fog".into(),
            duration_ms: 1200,
        };
        assert_eq!(a, expected);
        assert_eq!(b, expected);
    }

    #[test]
    fn unknown_types_do_not_fail() {
        assert!(matches!(
            Incoming::parse(r#"{"type":"brandNew","x":1}"#).unwrap(),
            Incoming::Unknown(_)
        ));
        assert!(Incoming::parse("not json").is_err());
    }

    #[test]
    fn serializes_outgoing() {
        assert_eq!(
            Outgoing::token("Hi", false).to_json(),
            r#"{"type":"text","token":"Hi","last":false}"#
        );
        let end = Outgoing::End {
            handoff_data: Some("{}".into()),
        }
        .to_json();
        assert_eq!(end, r#"{"type":"end","handoffData":"{}"}"#);
        let lang = Outgoing::Language {
            tts_language: None,
            transcription_language: None,
            tts_provider: Some("ElevenLabs".into()),
            voice: Some("abc".into()),
        };
        assert_eq!(
            lang.to_json(),
            r#"{"type":"language","ttsProvider":"ElevenLabs","voice":"abc"}"#
        );
        let play = Outgoing::Play {
            source: "https://x/bell.wav".into(),
            r#loop: Some(1),
            preemptible: None,
            interruptible: Some(true),
        };
        assert_eq!(
            play.to_json(),
            r#"{"type":"play","source":"https://x/bell.wav","loop":1,"interruptible":true}"#
        );
    }
}
