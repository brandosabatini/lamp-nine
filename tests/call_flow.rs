//! End-to-end behaviour of a call, driven by a scripted mock LLM.

use lamp_nine::{
    config::Config,
    llm::{
        Llm,
        mock::{MockLlm, MockTurn},
    },
    memory::MemoryStore,
    persona::lines,
    protocol::{Incoming, Outgoing, Setup},
    security,
    session::{self, CallReport, Deps},
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};

const CALLER: &str = "+15550001111";

struct Harness {
    deps: Deps,
    mock: Arc<MockLlm>,
    _dir: tempfile::TempDir,
}

fn harness_with(turns: Vec<MockTurn>, tweak: impl FnOnce(&mut Config)) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = Config::for_tests(dir.path().to_path_buf());
    tweak(&mut cfg);
    let mock = Arc::new(MockLlm::scripted(turns));
    let llm: Arc<dyn Llm> = mock.clone();
    let deps = Deps {
        memory: Arc::new(MemoryStore::new(&cfg.data_dir).unwrap()),
        cfg: Arc::new(cfg),
        llm,
    };
    Harness {
        deps,
        mock,
        _dir: dir,
    }
}

fn harness(turns: Vec<MockTurn>) -> Harness {
    harness_with(turns, |_| {})
}

struct Call {
    tx: mpsc::Sender<Incoming>,
    rx: mpsc::Receiver<Outgoing>,
    handle: tokio::task::JoinHandle<CallReport>,
}

fn setup_msg(deps: &Deps, call_sid: &str) -> Incoming {
    let ticket = security::issue_ticket(&deps.cfg.server_secret, call_sid, 60);
    Incoming::Setup(Setup {
        call_sid: call_sid.into(),
        from: CALLER.into(),
        custom_parameters: [("ticket".to_string(), ticket)].into(),
        ..Default::default()
    })
}

async fn dial(deps: &Deps) -> Call {
    let (tx, in_rx) = mpsc::channel(64);
    let (out_tx, rx) = mpsc::channel(256);
    tx.send(setup_msg(deps, "CA1")).await.unwrap();
    let handle = tokio::spawn(session::run(deps.clone(), in_rx, out_tx));
    Call { tx, rx, handle }
}

fn say(text: &str) -> Incoming {
    Incoming::Prompt {
        voice_prompt: text.into(),
        lang: Some("en-US".into()),
        last: true,
    }
}

impl Call {
    /// Collect spoken text until a `last: true` flush (or `End`).
    async fn hear_turn(&mut self) -> (String, Vec<Outgoing>) {
        let mut text = String::new();
        let mut all = Vec::new();
        loop {
            let msg = timeout(Duration::from_secs(30), self.rx.recv())
                .await
                .expect("timed out waiting for Wren")
                .expect("channel closed");
            all.push(msg.clone());
            match msg {
                Outgoing::Text { token, last, .. } => {
                    text.push_str(&token);
                    if last {
                        return (text, all);
                    }
                }
                Outgoing::End { .. } => return (text, all),
                _ => {}
            }
        }
    }

    async fn until_end(&mut self) -> Vec<Outgoing> {
        let mut all = Vec::new();
        loop {
            match timeout(Duration::from_secs(30), self.rx.recv())
                .await
                .expect("timed out")
                .expect("closed")
            {
                m @ Outgoing::End { .. } => {
                    all.push(m);
                    return all;
                }
                m => all.push(m),
            }
        }
    }

    async fn hang_up(self) -> CallReport {
        drop(self.tx);
        timeout(Duration::from_secs(5), self.handle)
            .await
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
async fn conversation_streams_tokens_and_remembers_the_caller() {
    let h = harness(vec![
        MockTurn::say("Ada. Lovely name. ").tool(
            "remember_caller",
            json!({"name": "Ada", "fact": "keeps bees"}),
        ),
        MockTurn::say("I'll not forget it. Bees, you say?"),
    ]);
    let mut call = dial(&h.deps).await;
    call.tx
        .send(say("Hi, my name is Ada and I keep bees"))
        .await
        .unwrap();
    let (text, msgs) = call.hear_turn().await;
    // Speech before and after the tool call is one continuous turn.
    assert_eq!(text, "Ada. Lovely name. I'll not forget it. Bees, you say?");
    // Tokens are streamed word by word, not as one blob.
    assert!(
        msgs.iter()
            .filter(|m| matches!(m, Outgoing::Text { last: false, .. }))
            .count()
            >= 6
    );
    let report = call.hang_up().await;
    assert_eq!(report.ended_by, "caller-hangup");
    assert!(report.logbook_entry.is_some());

    let id = security::caller_id(&h.deps.cfg.server_secret, CALLER);
    let rec = h.deps.memory.load(&id).await;
    assert_eq!(rec.name.as_deref(), Some("Ada"));
    assert_eq!(rec.facts, ["keeps bees"]);
    assert_eq!(rec.calls, 1);
    assert_eq!(rec.logbook.len(), 1);

    // The tool loop sent the tool_result back and history alternates correctly.
    let reqs = h.mock.requests();
    assert_eq!(reqs.len(), 2);
    let roles: Vec<&str> = reqs[1]
        .messages
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "user"]);
    assert_eq!(reqs[1].messages[2]["content"][0]["type"], "tool_result");
}

#[tokio::test]
async fn returning_caller_is_recognised_in_the_dossier() {
    let h = harness(vec![
        MockTurn::default().tool("remember_caller", json!({"name": "Ada"})),
        MockTurn::say("Noted."),
        MockTurn::say("Welcome back."),
    ]);
    let mut call = dial(&h.deps).await;
    call.tx.send(say("I'm Ada")).await.unwrap();
    call.hear_turn().await;
    call.hang_up().await;

    let mut call = dial(&h.deps).await;
    call.tx.send(say("It's me again")).await.unwrap();
    call.hear_turn().await;
    call.hang_up().await;

    let reqs = h.mock.requests();
    let last = reqs.last().unwrap();
    assert!(
        last.system_dynamic.contains("rung you 1 time"),
        "{}",
        last.system_dynamic
    );
    assert!(last.system_dynamic.contains("Their name: Ada"));
    assert!(last.system_dynamic.contains("logbook"));
}

#[tokio::test]
async fn interruption_aborts_the_turn_and_records_what_was_heard() {
    let h = harness(vec![
        MockTurn::say("Let me tell you about the night the Marigold went down, it was a terrible storm and the sea was black").slow(Duration::from_millis(80)),
        MockTurn::say("Oh! Sorry love, go on."),
    ]);
    let mut call = dial(&h.deps).await;
    call.tx.send(say("What happened here?")).await.unwrap();
    // Wait for a couple of words, then barge in.
    let mut heard = String::new();
    while heard.split_whitespace().count() < 3 {
        if let Some(Outgoing::Text { token, .. }) = call.rx.recv().await {
            heard.push_str(&token);
        }
    }
    call.tx
        .send(Incoming::Interrupt {
            utterance: "Let me tell you".into(),
            duration_ms: 900,
        })
        .await
        .unwrap();
    call.tx
        .send(say("Wait, is someone else there?"))
        .await
        .unwrap();
    // Drain until the second turn's reply arrives.
    loop {
        let (t, _) = call.hear_turn().await;
        if t.contains("go on") {
            break;
        }
    }
    let report = call.hang_up().await;
    assert_eq!(report.interruptions, 1);

    let reqs = h.mock.requests();
    assert_eq!(reqs.len(), 2);
    let msgs = &reqs[1].messages;
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["content"][0]["text"], "Let me tell you...");
    let note = msgs[2]["content"][0]["text"].as_str().unwrap();
    assert!(
        note.contains("cut you off")
            && note.contains("Let me tell you")
            && note.contains("someone else"),
        "{note}"
    );
    // The aborted story never reached history in full.
    assert!(
        !serde_json::to_string(msgs)
            .unwrap()
            .contains("terrible storm")
    );
}

#[tokio::test]
async fn fragments_are_server_authoritative() {
    let h = harness(vec![
        MockTurn::default()
            .tool("uncover_fragment", json!({"fragment": 1}))
            .tool("uncover_fragment", json!({"fragment": 2})),
        MockTurn::default().tool("resolve_mystery", json!({})),
        MockTurn::say("Not yet, then."),
    ]);
    let mut call = dial(&h.deps).await;
    call.tx
        .send(say("Why is the lamp dark? Is anyone else on the rock?"))
        .await
        .unwrap();
    call.hear_turn().await;
    call.hang_up().await;

    let reqs = h.mock.requests();
    let results = &reqs[1].messages.last().unwrap()["content"];
    assert!(
        results[0]["content"]
            .as_str()
            .unwrap()
            .contains("Memory returns (1 of 6)")
    );
    assert_eq!(results[1]["is_error"], true, "only one fragment per turn");
    let resolve = &reqs[2].messages.last().unwrap()["content"][0];
    assert_eq!(
        resolve["is_error"], true,
        "cannot resolve with 1 of 6 fragments"
    );

    let rec = h
        .deps
        .memory
        .load(&security::caller_id(&h.deps.cfg.server_secret, CALLER))
        .await;
    assert_eq!(rec.fragments, [1]);
    assert!(!rec.solved);
}

#[tokio::test]
async fn keeper_can_ring_the_bell_cross_the_line_and_hang_up() {
    let h = harness(vec![
        MockTurn::say("Listen. ")
            .tool("ring_fog_bell", json!({}))
            .tool(
                "crossed_line",
                json!({"words": "Marigold calling Lamp Nine"}),
            ),
        MockTurn::default().tool("end_call", json!({"farewell": "Mind the rocks."})),
    ]);
    let mut call = dial(&h.deps).await;
    call.tx.send(say("Ring the bell!")).await.unwrap();
    let mut msgs = call.until_end().await;
    msgs.retain(|m| !matches!(m, Outgoing::Text { token, .. } if token.is_empty()));
    let kinds: Vec<String> = msgs
        .iter()
        .map(|m| match m {
            Outgoing::Text { token, .. } => format!("text:{token}"),
            Outgoing::Play { source, .. } => format!("play:{}", source.rsplit('/').next().unwrap()),
            Outgoing::Language { voice, .. } => format!("voice:{}", voice.clone().unwrap()),
            Outgoing::End { .. } => "end".into(),
            Outgoing::SendDigits { .. } => "digits".into(),
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "text:Listen. ",
            "play:fog-bell.wav",
            "voice:echo",
            "text:Marigold calling Lamp Nine",
            "voice:keeper",
            "text:Mind the rocks.",
            "end"
        ]
    );
    let report = call.handle.await.unwrap();
    assert_eq!(report.ended_by, "keeper-goodbye");
}

#[tokio::test]
async fn dtmf_nine_rings_the_bell_without_the_llm() {
    let h = harness(vec![]);
    let mut call = dial(&h.deps).await;
    call.tx
        .send(Incoming::Dtmf { digit: "9".into() })
        .await
        .unwrap();
    let m = timeout(Duration::from_secs(2), call.rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(m, Outgoing::Play { .. }));
    call.hang_up().await;
    assert!(h.mock.requests().is_empty());
}

#[tokio::test]
async fn llm_failures_are_handled_in_character() {
    let h = harness(vec![
        MockTurn::failing(),
        MockTurn::failing(),
        MockTurn::failing(),
    ]);
    let mut call = dial(&h.deps).await;
    call.tx.send(say("Hello?")).await.unwrap();
    let (t, _) = call.hear_turn().await;
    assert_eq!(t, lines::LLM_TROUBLE);
    call.tx.send(say("Hello??")).await.unwrap();
    assert_eq!(call.hear_turn().await.0, lines::LLM_TROUBLE);
    call.tx.send(say("HELLO")).await.unwrap();
    let msgs = call.until_end().await;
    assert!(msgs.iter().any(|m| m.spoken() == Some(lines::LLM_DOWN)));
    let report = call.handle.await.unwrap();
    assert_eq!(report.ended_by, "llm-down");
}

#[tokio::test]
async fn slow_model_gets_a_filler_line() {
    let h = harness_with(
        vec![MockTurn::say("There you are.").slow(Duration::from_millis(400))],
        |c| {
            c.limits.filler_after = Duration::from_millis(100);
        },
    );
    let mut call = dial(&h.deps).await;
    call.tx.send(say("Hello")).await.unwrap();
    let (t, _) = call.hear_turn().await;
    assert!(t.ends_with("There you are."), "{t}");
    assert_ne!(t, "There you are.", "a filler should come first");
    call.hang_up().await;
}

#[tokio::test]
async fn silence_is_nudged_then_the_call_ends_gracefully() {
    let h = harness_with(vec![MockTurn::say("Still there, love?")], |c| {
        c.limits.silence_nudge_after = Duration::from_millis(50);
    });
    tokio::time::pause();
    let mut call = dial(&h.deps).await;
    let all = call.until_end().await;
    let spoken: String = all.iter().filter_map(|m| m.spoken()).collect();
    assert!(spoken.contains("Still there, love?"));
    assert!(spoken.contains(lines::SILENCE_2));
    assert_eq!(call.handle.await.unwrap().ended_by, "silence");
}

#[tokio::test]
async fn call_time_limit_is_enforced() {
    let h = harness_with(vec![], |c| {
        c.limits.max_call = Duration::from_secs(5);
    });
    tokio::time::pause();
    let mut call = dial(&h.deps).await;
    let all = call.until_end().await;
    assert!(all.iter().any(|m| m.spoken() == Some(lines::TIME_UP)));
    assert_eq!(call.handle.await.unwrap().ended_by, "time-limit");
}

#[tokio::test]
async fn invalid_ticket_is_rejected_before_any_llm_call() {
    let h = harness(vec![]);
    let (tx, in_rx) = mpsc::channel(4);
    let (out_tx, mut rx) = mpsc::channel(4);
    tx.send(Incoming::Setup(Setup {
        call_sid: "CA1".into(),
        from: CALLER.into(),
        ..Default::default()
    }))
    .await
    .unwrap();
    let report = session::run(h.deps.clone(), in_rx, out_tx).await;
    assert_eq!(report.ended_by, "invalid-ticket");
    assert!(matches!(rx.recv().await, Some(Outgoing::End { .. })));
    assert!(h.mock.requests().is_empty());
}
