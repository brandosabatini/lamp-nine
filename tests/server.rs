//! HTTP webhook and real WebSocket tests (the same wire format Twilio uses).

use axum::{body::Body, http::Request};
use futures::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use lamp_nine::{
    config::Config,
    llm::{
        Llm,
        mock::{MockLlm, MockTurn},
    },
    memory::MemoryStore,
    security,
    server::{self, AppState},
    session::Deps,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tower::ServiceExt;

fn state(turns: Vec<MockTurn>) -> (AppState, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config::for_tests(dir.path().to_path_buf());
    let llm: Arc<dyn Llm> = Arc::new(MockLlm::scripted(turns));
    let deps = Deps {
        memory: Arc::new(MemoryStore::new(&cfg.data_dir).unwrap()),
        cfg: Arc::new(cfg),
        llm,
    };
    (AppState::new(deps), dir)
}

fn form(params: &[(&str, &str)]) -> (String, Vec<(String, String)>) {
    let body = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params)
        .finish();
    (
        body,
        params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}

async fn post_twiml(st: &AppState, from: &str, sign: bool) -> (u16, String) {
    let (body, params) = form(&[
        ("CallSid", "CA42"),
        ("From", from),
        ("To", "+15557654321"),
        ("AccountSid", "ACtest"),
    ]);
    let mut req =
        Request::post("/twiml").header("content-type", "application/x-www-form-urlencoded");
    if sign {
        let sig = security::twilio_signature("test-auth-token", "https://lamp.test/twiml", &params);
        req = req.header("x-twilio-signature", sig);
    }
    let resp = server::router(st.clone())
        .oneshot(req.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn twiml_requires_a_valid_signature() {
    let (st, _d) = state(vec![]);
    let (status, _) = post_twiml(&st, "+15550001111", false).await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn twiml_connects_to_conversation_relay() {
    let (st, _d) = state(vec![]);
    let (status, xml) = post_twiml(&st, "+15550001111", true).await;
    assert_eq!(status, 200);
    assert!(
        xml.contains(r#"<ConversationRelay url="wss://lamp.test/ws""#),
        "{xml}"
    );
    assert!(xml.contains(r#"welcomeGreeting="Lamp Nine, Wren Halloway speaking."#));
    assert!(xml.contains(r#"ttsProvider="ElevenLabs" voice="keeper""#));
    assert!(xml.contains(r#"interruptible="any""#));
    assert!(xml.contains(r#"<Connect action="https://lamp.test/call-ended">"#));
    // The ticket is bound to this CallSid.
    let ticket = xml
        .split(r#"<Parameter name="ticket" value=""#)
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert!(security::verify_ticket("test-secret", "CA42", ticket));
    assert!(
        !xml.contains("+15550001111"),
        "phone numbers never echo back"
    );
}

#[tokio::test]
async fn daily_cap_rejects_in_character() {
    let (st, _d) = state(vec![]);
    for _ in 0..3 {
        assert!(
            post_twiml(&st, "+15550002222", true)
                .await
                .1
                .contains("ConversationRelay")
        );
    }
    let (_, xml) = post_twiml(&st, "+15550002222", true).await;
    assert!(
        xml.contains("<Say") && xml.contains("<Hangup/>") && !xml.contains("ConversationRelay"),
        "{xml}"
    );
}

#[tokio::test]
async fn fog_bell_is_served() {
    let (st, _d) = state(vec![]);
    let resp = server::router(st)
        .oneshot(
            Request::get("/assets/fog-bell.wav")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "audio/wav");
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..4], b"RIFF");
}

async fn spawn_server(st: AppState) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, server::router(st)).await.unwrap() });
    addr
}

#[tokio::test]
async fn websocket_rejects_unsigned_upgrade() {
    let (st, _d) = state(vec![]);
    let addr = spawn_server(st).await;
    let err = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("403"), "{err}");
}

#[tokio::test]
async fn full_call_over_a_real_websocket() {
    let (st, _d) = state(vec![
        MockTurn::say("Ahoy there. ").tool("ring_fog_bell", json!({})),
        MockTurn::default().tool("end_call", json!({"farewell": "Good night, sailor."})),
    ]);
    let addr = spawn_server(st).await;
    let mut req = format!("ws://{addr}/ws").into_client_request().unwrap();
    let sig = security::twilio_signature("test-auth-token", "wss://lamp.test/ws", &[]);
    req.headers_mut()
        .insert("x-twilio-signature", sig.parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();

    let ticket = security::issue_ticket("test-secret", "CA77", 60);
    ws.send(Message::text(json!({"type":"setup","sessionId":"VX1","callSid":"CA77","from":"+15550003333","to":"+1555","direction":"inbound","customParameters":{"ticket": ticket}}).to_string())).await.unwrap();
    ws.send(Message::text(json!({"type":"prompt","voicePrompt":"Hello? Is this the lighthouse?","lang":"en-US","last":true}).to_string())).await.unwrap();

    let mut got: Vec<Value> = Vec::new();
    while let Some(Ok(msg)) = ws.next().await {
        if let Message::Text(t) = msg {
            let v: Value = serde_json::from_str(&t).unwrap();
            let end = v["type"] == "end";
            got.push(v);
            if end {
                ws.send(Message::text(
                    json!({"type":"prompt","voicePrompt":"bye","last":true}).to_string(),
                ))
                .await
                .ok();
                ws.send(Message::text(json!({"type":"goodbye"}).to_string()))
                    .await
                    .ok();
                ws.send(Message::text(
                    json!({"type":"prompt","voicePrompt":"bye"}).to_string(),
                ))
                .await
                .ok();
                break;
            }
        }
    }
    let types: Vec<&str> = got.iter().map(|v| v["type"].as_str().unwrap()).collect();
    assert!(
        types.contains(&"text") && types.contains(&"play"),
        "{types:?}"
    );
    assert_eq!(*types.last().unwrap(), "end");
    let handoff: Value =
        serde_json::from_str(got.last().unwrap()["handoffData"].as_str().unwrap()).unwrap();
    assert_eq!(handoff["reason"], "keeper-goodbye");
    let spoken: String = got.iter().filter_map(|v| v["token"].as_str()).collect();
    assert_eq!(spoken, "Ahoy there. Good night, sailor.");
}
