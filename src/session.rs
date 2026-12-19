//! The call engine. One `Session` per phone call, transport-agnostic: it
//! consumes [`Incoming`] events and produces [`Outgoing`] messages, so the same
//! code runs behind Twilio's WebSocket, in the text harness, and in tests.
//!
//! Real-time behaviour:
//! * LLM tokens are forwarded to Twilio the moment they arrive.
//! * If the model is slow to start, a short in-character filler is spoken.
//! * On `interrupt`, the running turn is aborted immediately and history is
//!   repaired so the model knows exactly what the caller heard.
//! * Silence, LLM failures, the call time limit and hang-ups all have
//!   in-character handling: the caller never hears an error.

use crate::{
    config::Config,
    llm::{Llm, LlmRequest, ToolUse, assistant_text},
    memory::{CallerRecord, MemoryStore},
    persona::{self, FRAGMENTS, lines},
    protocol::{Incoming, Outgoing, Setup},
    security,
};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{Instant, sleep_until},
};

const MAX_TOOL_ROUNDS: usize = 4;
const MAX_LLM_FAILURES: u32 = 3;
const FILLERS: [&str; 4] = ["Mm. ", "Hold on, love. ", "Now then. ", "Let me think. "];

#[derive(Clone)]
pub struct Deps {
    pub cfg: Arc<Config>,
    pub llm: Arc<dyn Llm>,
    pub memory: Arc<MemoryStore>,
}

/// What happened on the call; returned when the session ends.
#[derive(Debug, Default, Clone)]
pub struct CallReport {
    pub caller_id: String,
    pub turns: u32,
    pub interruptions: u32,
    pub ended_by: String,
    /// ("caller" | "keeper" | "echo", text)
    pub transcript: Vec<(String, String)>,
    pub logbook_entry: Option<String>,
}

#[derive(Default)]
struct Shared {
    messages: Vec<Value>,
    /// Text sent to TTS during the current turn.
    spoken: String,
    transcript: Vec<(String, String)>,
    record: CallerRecord,
}

enum TurnOutcome {
    Completed { end_call: Option<String> },
    Failed(anyhow::Error),
}

pub struct Session {
    deps: Deps,
    out: mpsc::Sender<Outgoing>,
    shared: Arc<Mutex<Shared>>,
    system_dynamic: String,
    caller_id: String,
    turn: Option<(JoinHandle<()>, u64)>,
    done_tx: mpsc::Sender<(u64, TurnOutcome)>,
    done_rx: Option<mpsc::Receiver<(u64, TurnOutcome)>>,
    turn_seq: u64,
    pending_note: Vec<String>,
    report: CallReport,
    llm_failures: u32,
    silence_nudges: u32,
    started: Instant,
    wrap_up_sent: bool,
}

/// Run a full call. The first incoming event must be a valid `setup`.
pub async fn run(
    deps: Deps,
    mut inbox: mpsc::Receiver<Incoming>,
    out: mpsc::Sender<Outgoing>,
) -> CallReport {
    let setup = match inbox.recv().await {
        Some(Incoming::Setup(s)) => s,
        other => {
            tracing::warn!(?other, "first message was not setup; closing");
            return CallReport {
                ended_by: "bad-setup".into(),
                ..Default::default()
            };
        }
    };
    let ticket = setup
        .custom_parameters
        .get("ticket")
        .cloned()
        .unwrap_or_default();
    if !security::verify_ticket(&deps.cfg.server_secret, &setup.call_sid, &ticket) {
        tracing::warn!(call_sid = %setup.call_sid, "invalid session ticket; closing");
        let _ = out
            .send(Outgoing::End {
                handoff_data: Some(json!({"reason": "invalid-ticket"}).to_string()),
            })
            .await;
        return CallReport {
            ended_by: "invalid-ticket".into(),
            ..Default::default()
        };
    }
    let mut session = Session::start(deps, &setup, out).await;
    session.event_loop(&mut inbox).await;
    session.finish().await
}

impl Session {
    async fn start(deps: Deps, setup: &Setup, out: mpsc::Sender<Outgoing>) -> Session {
        let caller_id = security::caller_id(&deps.cfg.server_secret, &setup.from);
        let record = deps.memory.load(&caller_id).await;
        let mut system_dynamic = persona::dossier(
            &record,
            security::now_secs(),
            deps.cfg.limits.max_call.as_secs() / 60,
        );
        if persona::voice_supports_tags(&deps.cfg.voice.voice) {
            system_dynamic.push_str(persona::DELIVERY_TAGS);
        }
        // Count the call now; the dossier above was built from the previous state.
        let record = deps
            .memory
            .update(&caller_id, |r| {
                r.calls += 1;
                if r.first_call == 0 {
                    r.first_call = security::now_secs();
                }
                r.last_call = security::now_secs();
            })
            .await
            .unwrap_or(record);
        tracing::info!(caller = %caller_id, calls = record.calls, "call started");
        let (done_tx, done_rx) = mpsc::channel(8);
        Session {
            done_tx,
            done_rx: Some(done_rx),
            shared: Arc::new(Mutex::new(Shared {
                record,
                ..Default::default()
            })),
            report: CallReport {
                caller_id: caller_id.clone(),
                ..Default::default()
            },
            deps,
            out,
            system_dynamic,
            caller_id,
            turn: None,
            turn_seq: 0,
            pending_note: vec![],
            llm_failures: 0,
            silence_nudges: 0,
            started: Instant::now(),
            wrap_up_sent: false,
        }
    }

    async fn event_loop(&mut self, inbox: &mut mpsc::Receiver<Incoming>) {
        let limits = self.deps.cfg.limits.clone();
        let hard_deadline = self.started + limits.max_call;
        let wrap_deadline = hard_deadline
            .checked_sub(Duration::from_secs(45))
            .unwrap_or(hard_deadline);
        // The welcome greeting is spoken by Twilio itself; start the silence clock after it.
        let mut silence_at = Instant::now() + limits.silence_nudge_after + Duration::from_secs(6);
        let mut done_rx = self.done_rx.take().expect("event loop runs once");

        loop {
            let turn_running = self.turn.is_some();
            tokio::select! {
                msg = inbox.recv() => {
                    let Some(msg) = msg else { self.report.ended_by = "caller-hangup".into(); break };
                    match msg {
                        Incoming::Prompt { voice_prompt, last, .. } => {
                            if !last || voice_prompt.trim().is_empty() { continue; }
                            silence_at = far_future();
                            self.silence_nudges = 0;
                            if self.turn.is_some() {
                                // Caller spoke before we finished generating: treat as a barge-in.
                                self.interrupt(String::new()).await;
                            }
                            self.shared.lock().unwrap().transcript.push(("caller".into(), voice_prompt.clone()));
                            if self.report.turns >= limits.max_turns_per_call {
                                self.say(lines::TOO_MANY_TURNS).await;
                                self.end_after_speaking("turn-limit", lines::TOO_MANY_TURNS).await;
                                break;
                            }
                            if !self.wrap_up_sent && Instant::now() >= wrap_deadline {
                                self.wrap_up_sent = true;
                                self.pending_note.push("(The storm is about to take the line: wrap up warmly within a turn or two, then call end_call.)".into());
                            }
                            self.start_turn(voice_prompt);
                        }
                        Incoming::Interrupt { utterance, .. } => {
                            self.interrupt(utterance).await;
                        }
                        Incoming::Dtmf { digit } => {
                            silence_at = far_future();
                            if digit == "9" {
                                self.ring_bell().await;
                                self.pending_note.push("(The caller pressed nine and rang your fog bell.)".into());
                            } else if self.turn.is_none() {
                                self.start_turn(format!("(The caller pressed the key {digit} on their telephone.)"));
                            }
                        }
                        Incoming::Setup(_) => tracing::warn!("duplicate setup ignored"),
                        Incoming::Error { description } => tracing::warn!(%description, "twilio reported an error"),
                        Incoming::Info { name, .. } => tracing::debug!(%name, "info"),
                        Incoming::Unknown(v) => tracing::debug!(%v, "unknown message"),
                    }
                }
                Some((seq, outcome)) = done_rx.recv() => {
                    // Ignore outcomes of turns that were interrupted in the meantime.
                    if self.turn.as_ref().map(|(_, s)| *s) != Some(seq) { continue; }
                    self.turn = None;
                    match outcome {
                        TurnOutcome::Completed { end_call: Some(farewell) } => {
                            self.llm_failures = 0;
                            self.end_after_speaking("keeper-goodbye", &farewell).await;
                            break;
                        }
                        TurnOutcome::Completed { end_call: None } => {
                            self.llm_failures = 0;
                            let spoken_len = self.shared.lock().unwrap().spoken.len();
                            silence_at = Instant::now() + limits.silence_nudge_after + self.speech_time(spoken_len);
                        }
                        TurnOutcome::Failed(e) => {
                            self.llm_failures += 1;
                            tracing::error!(error = %e, failures = self.llm_failures, "LLM turn failed");
                            if self.llm_failures >= MAX_LLM_FAILURES {
                                self.say(lines::LLM_DOWN).await;
                                self.end_after_speaking("llm-down", lines::LLM_DOWN).await;
                                break;
                            }
                            if self.shared.lock().unwrap().spoken.is_empty() {
                                self.say(lines::LLM_TROUBLE).await;
                            } else {
                                let _ = self.out.send(Outgoing::token("", true)).await;
                            }
                            silence_at = Instant::now() + limits.silence_nudge_after;
                        }
                    }
                }
                _ = sleep_until(silence_at), if !turn_running => {
                    self.silence_nudges += 1;
                    if self.silence_nudges >= 2 {
                        self.say(lines::SILENCE_2).await;
                        self.end_after_speaking("silence", lines::SILENCE_2).await;
                        break;
                    }
                    silence_at = far_future();
                    self.start_turn("(Silence on the line for a while. The caller has not said anything.)".into());
                }
                _ = sleep_until(hard_deadline) => {
                    if let Some((h, _)) = self.turn.take() { h.abort(); }
                    self.say(lines::TIME_UP).await;
                    self.end_after_speaking("time-limit", lines::TIME_UP).await;
                    break;
                }
            }
        }
        if let Some((h, _)) = self.turn.take() {
            h.abort();
        }
    }

    fn speech_time(&self, chars: usize) -> Duration {
        Duration::from_secs_f32(chars as f32 / self.deps.cfg.limits.speech_chars_per_sec.max(1.0))
    }

    /// Speak a fixed line (not part of LLM history).
    async fn say(&self, text: &str) {
        self.shared
            .lock()
            .unwrap()
            .transcript
            .push(("keeper".into(), text.to_string()));
        let _ = self.out.send(Outgoing::say(text)).await;
    }

    async fn ring_bell(&self) {
        let _ = self
            .out
            .send(Outgoing::Play {
                source: format!("{}/assets/fog-bell.wav", self.deps.cfg.public_url),
                r#loop: Some(1),
                preemptible: None,
                interruptible: Some(true),
            })
            .await;
    }

    async fn end_after_speaking(&mut self, reason: &str, last_words: &str) {
        self.report.ended_by = reason.to_string();
        // Let the farewell play out before hanging up.
        tokio::time::sleep(self.speech_time(last_words.len()) + Duration::from_millis(300)).await;
        let handoff = json!({"reason": reason, "turns": self.report.turns}).to_string();
        let _ = self
            .out
            .send(Outgoing::End {
                handoff_data: Some(handoff),
            })
            .await;
    }

    fn start_turn(&mut self, caller_text: String) {
        self.report.turns += 1;
        self.turn_seq += 1;
        let mut text = String::new();
        for note in self.pending_note.drain(..) {
            text.push_str(&note);
            text.push('\n');
        }
        text.push_str(&caller_text);
        {
            let mut sh = self.shared.lock().unwrap();
            push_user_blocks(
                &mut sh.messages,
                vec![json!({"type": "text", "text": text})],
            );
            sh.spoken.clear();
        }
        let ctx = TurnCtx {
            deps: self.deps.clone(),
            shared: self.shared.clone(),
            out: self.out.clone(),
            system_dynamic: self.system_dynamic.clone(),
            caller_id: self.caller_id.clone(),
            filler: FILLERS[(self.turn_seq as usize) % FILLERS.len()],
        };
        let (seq, done) = (self.turn_seq, self.done_tx.clone());
        let handle = tokio::spawn(async move {
            let outcome = run_turn(ctx).await;
            let _ = done.send((seq, outcome)).await;
        });
        self.turn = Some((handle, seq));
    }

    /// Barge-in: stop generating, and record what the caller actually heard.
    async fn interrupt(&mut self, heard_by_twilio: String) {
        self.report.interruptions += 1;
        let was_running = if let Some((h, _)) = self.turn.take() {
            h.abort();
            true
        } else {
            false
        };
        let mut sh = self.shared.lock().unwrap();
        let heard = if heard_by_twilio.trim().is_empty() {
            sh.spoken.trim().to_string()
        } else {
            heard_by_twilio.trim().to_string()
        };
        if was_running {
            // The aborted turn's last assistant message was never stored; store what was heard.
            if sh.messages.last().is_some_and(|m| m["role"] == "user") {
                let text = if heard.is_empty() {
                    "(cut off before speaking)".to_string()
                } else {
                    format!("{heard}...")
                };
                sh.messages.push(assistant_text(&text));
            }
        }
        if !heard.is_empty() {
            self.pending_note.push(format!(
                "(The caller cut you off. They only heard you say: \"{heard}\")"
            ));
        }
        sh.spoken.clear();
    }

    async fn finish(self) -> CallReport {
        let mut report = self.report;
        let (transcript, mut record) = {
            let sh = self.shared.lock().unwrap();
            (sh.transcript.clone(), sh.record.clone())
        };
        report.transcript = transcript.clone();
        if transcript.iter().any(|(who, _)| who == "caller") {
            let text: String = transcript
                .iter()
                .map(|(w, t)| format!("{w}: {t}\n"))
                .collect();
            let text: String = text
                .chars()
                .rev()
                .take(6000)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let summary = tokio::time::timeout(
                Duration::from_secs(20),
                self.deps.llm.complete(
                    "You write Wren Halloway's lighthouse logbook. Summarize this phone call in one or two plain sentences, from Wren's point of view, noting anything she should remember next time this caller rings. No preamble.",
                    &text,
                ),
            )
            .await;
            if let Ok(Ok(summary)) = summary {
                record = self
                    .deps
                    .memory
                    .update(&self.caller_id, |r| r.add_log(&summary))
                    .await
                    .unwrap_or(record);
                report.logbook_entry = record.logbook.last().map(|e| e.summary.clone());
            }
        }
        tracing::info!(caller = %report.caller_id, turns = report.turns, interruptions = report.interruptions, ended_by = %report.ended_by, "call finished");
        report
    }
}

fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(86_400 * 365)
}

/// Append user content, merging with a trailing user message so roles always alternate.
pub fn push_user_blocks(messages: &mut Vec<Value>, mut blocks: Vec<Value>) {
    if let Some(last) = messages.last_mut()
        && last["role"] == "user"
        && let Some(arr) = last["content"].as_array_mut()
    {
        arr.append(&mut blocks);
        return;
    }
    messages.push(json!({"role": "user", "content": blocks}));
}

struct TurnCtx {
    deps: Deps,
    shared: Arc<Mutex<Shared>>,
    out: mpsc::Sender<Outgoing>,
    system_dynamic: String,
    caller_id: String,
    filler: &'static str,
}

/// Strip characters TTS would read aloud or mangle.
pub fn tts_clean(token: &str) -> String {
    token
        .chars()
        .filter(|c| !matches!(c, '*' | '#' | '`' | '~' | '|'))
        .collect()
}

async fn run_turn(ctx: TurnCtx) -> TurnOutcome {
    let mut uncovered_this_turn = false;
    for _round in 0..MAX_TOOL_ROUNDS {
        let req = LlmRequest {
            system_static: persona::static_system_prompt().to_string(),
            system_dynamic: ctx.system_dynamic.clone(),
            messages: ctx.shared.lock().unwrap().messages.clone(),
            tools: persona::tools(),
        };
        let (tx, mut rx) = mpsc::channel::<String>(256);
        let llm = ctx.deps.llm.clone();
        let generation = tokio::spawn(async move { llm.stream(req, tx).await });

        // Forward tokens to TTS as they arrive; cover slow starts with a filler.
        let mut first = true;
        let mut text_this_round = String::new();
        loop {
            let next = if first {
                match tokio::time::timeout(ctx.deps.cfg.limits.filler_after, rx.recv()).await {
                    Ok(v) => v,
                    Err(_) => {
                        first = false;
                        if ctx.shared.lock().unwrap().spoken.is_empty() {
                            send_spoken(&ctx, ctx.filler).await;
                        }
                        continue;
                    }
                }
            } else {
                rx.recv().await
            };
            let Some(tok) = next else { break };
            first = false;
            let tok = tts_clean(&tok);
            if tok.is_empty() {
                continue;
            }
            text_this_round.push_str(&tok);
            send_spoken(&ctx, &tok).await;
        }
        let resp = match generation.await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => return TurnOutcome::Failed(e),
            Err(e) => return TurnOutcome::Failed(anyhow::anyhow!(e)),
        };
        if !text_this_round.trim().is_empty() {
            ctx.shared
                .lock()
                .unwrap()
                .transcript
                .push(("keeper".into(), text_this_round.trim().to_string()));
        }
        if resp.stop_reason == "refusal" && resp.content.iter().all(|b| b["type"] != "text") {
            send_spoken(&ctx, lines::DIDNT_CATCH).await;
        }
        if !resp.content.is_empty() {
            ctx.shared
                .lock()
                .unwrap()
                .messages
                .push(json!({"role": "assistant", "content": resp.content.clone()}));
        }
        let tool_uses = resp.tool_uses();
        if tool_uses.is_empty() || resp.stop_reason != "tool_use" {
            break;
        }
        let mut results = Vec::new();
        let mut end_call = None;
        for tu in &tool_uses {
            let (content, is_error, ends) = execute_tool(&ctx, tu, &mut uncovered_this_turn).await;
            if ends.is_some() {
                end_call = ends;
            }
            let mut r = json!({"type": "tool_result", "tool_use_id": tu.id, "content": content});
            if is_error {
                r["is_error"] = json!(true);
            }
            results.push(r);
        }
        push_user_blocks(&mut ctx.shared.lock().unwrap().messages, results);
        if let Some(farewell) = end_call {
            let _ = ctx.out.send(Outgoing::token("", true)).await;
            return TurnOutcome::Completed {
                end_call: Some(farewell),
            };
        }
    }
    let _ = ctx.out.send(Outgoing::token("", true)).await;
    TurnOutcome::Completed { end_call: None }
}

async fn send_spoken(ctx: &TurnCtx, text: &str) {
    ctx.shared.lock().unwrap().spoken.push_str(text);
    let _ = ctx.out.send(Outgoing::token(text, false)).await;
}

/// Run one tool. Returns (tool_result content, is_error, Some(farewell) if the call should end).
async fn execute_tool(
    ctx: &TurnCtx,
    tu: &ToolUse,
    uncovered_this_turn: &mut bool,
) -> (String, bool, Option<String>) {
    let mem = &ctx.deps.memory;
    let id = &ctx.caller_id;
    let s = |k: &str| tu.input.get(k).and_then(Value::as_str).map(str::to_string);
    tracing::info!(tool = %tu.name, input = %tu.input, "tool call");
    match tu.name.as_str() {
        "remember_caller" => {
            let name = s("name").as_deref().and_then(persona::clean_name);
            let nickname = s("nickname").as_deref().and_then(persona::clean_name);
            let fact = s("fact");
            let rec = mem
                .update(id, |r| {
                    if name.is_some() {
                        r.name = name.clone();
                    }
                    if nickname.is_some() {
                        r.nickname = nickname.clone();
                    }
                    if let Some(f) = &fact {
                        r.remember_fact(f);
                    }
                })
                .await;
            match rec {
                Ok(r) => {
                    ctx.shared.lock().unwrap().record = r;
                    ("Written in the logbook.".into(), false, None)
                }
                Err(e) => (format!("The logbook is soaked: {e}"), true, None),
            }
        }
        "uncover_fragment" => {
            let Some(n) = tu
                .input
                .get("fragment")
                .and_then(Value::as_u64)
                .filter(|n| (1..=6).contains(n))
            else {
                return (
                    "There is no such fragment. Fragments are numbered one to six.".into(),
                    true,
                    None,
                );
            };
            let frag = &FRAGMENTS[(n - 1) as usize];
            let already = ctx
                .shared
                .lock()
                .unwrap()
                .record
                .fragments
                .contains(&frag.id);
            if already {
                return (
                    format!("Wren already remembers this: {}", frag.memory),
                    false,
                    None,
                );
            }
            if *uncovered_this_turn {
                return ("Wren's head is swimming; one memory at a time. Do not uncover another this turn.".into(), true, None);
            }
            *uncovered_this_turn = true;
            match mem
                .update(id, |r| {
                    r.add_fragment(frag.id);
                })
                .await
            {
                Ok(r) => {
                    let found = r.fragments.len();
                    ctx.shared.lock().unwrap().record = r;
                    (
                        format!(
                            "Memory returns ({found} of 6): {} Tell it in your own words, slowly, as it comes back to you.",
                            frag.memory
                        ),
                        false,
                        None,
                    )
                }
                Err(e) => (format!("The memory slipped away: {e}"), true, None),
            }
        }
        "resolve_mystery" => {
            let found = ctx.shared.lock().unwrap().record.fragments.len();
            if found < FRAGMENTS.len() {
                return (
                    format!(
                        "Not yet: only {found} of 6 fragments are uncovered. Wren cannot be sure of anything until she remembers the rest."
                    ),
                    true,
                    None,
                );
            }
            match mem.update(id, |r| r.solved = true).await {
                Ok(r) => {
                    ctx.shared.lock().unwrap().record = r;
                    (
                        format!(
                            "{} Let the relief land. Thank the caller for giving you your rest.",
                            persona::RESOLUTION
                        ),
                        false,
                        None,
                    )
                }
                Err(e) => (format!("The ink ran: {e}"), true, None),
            }
        }
        "ring_fog_bell" => {
            // Flush any pending text so the bell lands after the words.
            let _ = ctx.out.send(Outgoing::token("", true)).await;
            let _ = ctx
                .out
                .send(Outgoing::Play {
                    source: format!("{}/assets/fog-bell.wav", ctx.deps.cfg.public_url),
                    r#loop: Some(1),
                    preemptible: None,
                    interruptible: Some(true),
                })
                .await;
            ("The bell rang out over the water.".into(), false, None)
        }
        "crossed_line" => {
            let words: String = s("words").unwrap_or_default().chars().take(200).collect();
            if words.trim().is_empty() {
                return ("Nothing came through.".into(), true, None);
            }
            let _ = ctx.out.send(Outgoing::token("", true)).await;
            let v = &ctx.deps.cfg.voice;
            if let Some(echo) = &v.echo_voice {
                let switch = |voice: &str| Outgoing::Language {
                    tts_language: Some(v.language.clone()),
                    transcription_language: None,
                    tts_provider: Some(v.tts_provider.clone()),
                    voice: Some(voice.to_string()),
                };
                let _ = ctx.out.send(switch(echo)).await;
                let _ = ctx.out.send(Outgoing::say(words.clone())).await;
                let _ = ctx.out.send(switch(&v.voice)).await;
            } else {
                let _ = ctx
                    .out
                    .send(Outgoing::say(format!("... {words} ...")))
                    .await;
            }
            ctx.shared
                .lock()
                .unwrap()
                .transcript
                .push(("echo".into(), words));
            (
                "The other voice faded into static. React to it.".into(),
                false,
                None,
            )
        }
        "end_call" => {
            let farewell = s("farewell").unwrap_or_else(|| "Mind the rocks. Good night.".into());
            send_spoken(ctx, &farewell).await;
            ctx.shared
                .lock()
                .unwrap()
                .transcript
                .push(("keeper".into(), farewell.clone()));
            ("Call ending.".into(), false, Some(farewell))
        }
        other => (format!("Unknown tool {other}"), true, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_blocks_merge_to_keep_alternation() {
        let mut m = vec![];
        push_user_blocks(&mut m, vec![json!({"type":"text","text":"a"})]);
        push_user_blocks(&mut m, vec![json!({"type":"text","text":"b"})]);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0]["content"].as_array().unwrap().len(), 2);
        m.push(assistant_text("x"));
        push_user_blocks(&mut m, vec![json!({"type":"text","text":"c"})]);
        assert_eq!(m.len(), 3);
    }

    #[test]
    fn tts_clean_strips_markdown() {
        assert_eq!(tts_clean("**Hello** #there `x`"), "Hello there x");
    }
}
