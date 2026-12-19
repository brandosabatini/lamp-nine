//! HTTP + WebSocket server.
//!
//! * `POST /twiml`       Twilio voice webhook: admission checks, then TwiML that
//!   connects the call to Conversation Relay.
//! * `GET  /ws`          Conversation Relay WebSocket (one session per call).
//! * `POST /call-ended`  `<Connect action>` callback.
//! * `GET  /assets/fog-bell.wav`  the bell the Keeper rings.
//! * `GET  /` (a short landing page for people who open the URL)
//! * `GET  /try`, `/try/ws`  optional browser demo (see `web_try.rs`)
//! * `GET  /healthz`

use crate::{
    config::Config,
    persona::{self, lines},
    protocol::{Incoming, Outgoing},
    security::{self, Admission, Gatekeeper},
    session::{self, Deps},
};
use axum::{
    Router,
    body::Bytes,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures::{SinkExt, StreamExt};

use tokio::sync::mpsc;

pub static FOG_BELL_WAV: &[u8] = include_bytes!("../assets/fog-bell.wav");

#[derive(Clone)]
pub struct AppState {
    pub deps: Deps,
    pub gate: Gatekeeper,
    pub try_counter: crate::web_try::TryCounter,
}

impl AppState {
    pub fn new(deps: Deps) -> Self {
        let l = &deps.cfg.limits;
        let gate = Gatekeeper::new(
            l.max_calls_per_caller_per_day,
            l.max_concurrent_calls,
            l.allowed_prefixes.clone(),
        );
        Self {
            deps,
            gate,
            try_counter: Default::default(),
        }
    }
    fn cfg(&self) -> &Config {
        &self.deps.cfg
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(home))
        .route("/healthz", get(|| async { "ok" }))
        .route("/twiml", post(twiml))
        .route("/call-ended", post(call_ended))
        .route("/ws", get(ws_upgrade))
        .route("/assets/fog-bell.wav", get(fog_bell))
        .route("/try", get(crate::web_try::page))
        .route("/try/ws", get(crate::web_try::ws))
        .with_state(state)
}

fn xml(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/xml; charset=utf-8")], body).into_response()
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn reject_twiml(line: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><Response><Say voice="Polly.Amy">{}</Say><Hangup/></Response>"#,
        xml_escape(line)
    )
}

fn signature_ok(cfg: &Config, headers: &HeaderMap, url: &str, params: &[(String, String)]) -> bool {
    if cfg.skip_signature_validation {
        return true;
    }
    let Some(token) = cfg.twilio_auth_token.as_deref() else {
        tracing::error!(
            "TWILIO_AUTH_TOKEN missing and SKIP_SIGNATURE_VALIDATION is not true: rejecting"
        );
        return false;
    };
    let sig = headers
        .get("x-twilio-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    security::validate_twilio_signature(token, url, params, sig)
}

fn parse_form(body: &[u8]) -> Vec<(String, String)> {
    form_urlencoded::parse(body).into_owned().collect()
}

/// Build the Conversation Relay TwiML for an admitted call.
pub fn connect_twiml(cfg: &Config, greeting: &str, ticket: &str) -> String {
    let v = &cfg.voice;
    let speech_model = v
        .speech_model
        .as_deref()
        .map(|m| format!(r#" speechModel="{}""#, xml_escape(m)))
        .unwrap_or_default();
    format!(
        concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<Response>{record}<Connect action="{action}">"#,
            r#"<ConversationRelay url="{ws}" welcomeGreeting="{greeting}" welcomeGreetingInterruptible="any" "#,
            r#"language="{lang}" ttsProvider="{tts}" voice="{voice}" transcriptionProvider="{stt}"{speech_model} "#,
            r#"interruptible="any" interruptSensitivity="medium" ignoreBackchannel="true" dtmfDetection="true" "#,
            r#"hints="Wren,Halloway,Marigold,Lamp Nine,Gannet Skerry,Crane Point,Tobias,Kettle Cove,lighthouse,fog bell,wreckers">"#,
            r#"<Parameter name="ticket" value="{ticket}"/>"#,
            r#"</ConversationRelay></Connect></Response>"#
        ),
        action = xml_escape(&format!("{}/call-ended", cfg.public_url)),
        ws = xml_escape(&cfg.ws_url()),
        greeting = xml_escape(greeting),
        lang = xml_escape(&v.language),
        tts = xml_escape(&v.tts_provider),
        voice = xml_escape(&v.voice),
        stt = xml_escape(&v.transcription_provider),
        speech_model = speech_model,
        ticket = xml_escape(ticket),
        record = if record_calls() {
            // Both sides, including Wren's voice, so a demo call can be downloaded
            // from the Twilio Console. Off by default: turn it on only for your own calls.
            r#"<Start><Recording channels="dual" track="both" trim="trim-silence"/></Start>"#
        } else {
            ""
        },
    )
}

fn record_calls() -> bool {
    std::env::var("RECORD_CALLS").is_ok_and(|v| v.trim() == "on")
}

async fn twiml(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let params = parse_form(&body);
    let url = format!("{}/twiml", st.cfg().public_url);
    if !signature_ok(st.cfg(), &headers, &url, &params) {
        tracing::warn!("rejected /twiml with bad signature");
        return (StatusCode::FORBIDDEN, "invalid signature").into_response();
    }
    let get = |k: &str| {
        params
            .iter()
            .find(|(pk, _)| pk == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or_default()
    };
    let (from, call_sid) = (get("From"), get("CallSid"));
    let caller = security::caller_id(&st.cfg().server_secret, from);
    match st.gate.admit_call(&caller, from) {
        Admission::Allowed => {}
        Admission::TooManyCallsToday => return xml(reject_twiml(lines::REJECT_DAILY)),
        Admission::LineBusy => return xml(reject_twiml(lines::REJECT_BUSY)),
        Admission::PrefixBlocked => {
            tracing::warn!(caller = %caller, "blocked caller prefix");
            return xml(reject_twiml(lines::REJECT_PREFIX));
        }
    }
    let record = st.deps.memory.load(&caller).await;
    let ticket = security::issue_ticket(&st.cfg().server_secret, call_sid, 120);
    xml(connect_twiml(
        st.cfg(),
        &persona::greeting(&record),
        &ticket,
    ))
}

async fn call_ended(State(st): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let params = parse_form(&body);
    let url = format!("{}/call-ended", st.cfg().public_url);
    if !signature_ok(st.cfg(), &headers, &url, &params) {
        return (StatusCode::FORBIDDEN, "invalid signature").into_response();
    }
    let get = |k: &str| {
        params
            .iter()
            .find(|(pk, _)| pk == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or_default()
    };
    tracing::info!(
        status = get("SessionStatus"),
        duration = get("SessionDuration"),
        handoff = get("HandoffData"),
        error = get("ErrorMessage"),
        "session ended"
    );
    xml(r#"<?xml version="1.0" encoding="UTF-8"?><Response><Hangup/></Response>"#.to_string())
}

async fn fog_bell() -> Response {
    (
        [
            (header::CONTENT_TYPE, "audio/wav"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        FOG_BELL_WAV,
    )
        .into_response()
}

async fn ws_upgrade(
    State(st): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if !signature_ok(st.cfg(), &headers, &st.cfg().ws_url(), &[]) {
        tracing::warn!("rejected websocket with bad signature");
        return (StatusCode::FORBIDDEN, "invalid signature").into_response();
    }
    let Some(slot) = st.gate.open_slot() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "line busy").into_response();
    };
    ws.max_message_size(64 * 1024)
        .on_upgrade(move |socket| async move {
            handle_socket(st.deps, socket).await;
            drop(slot);
        })
}

/// Bridge a WebSocket to a session.
pub async fn handle_socket(deps: Deps, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (in_tx, in_rx) = mpsc::channel::<Incoming>(64);
    let (out_tx, mut out_rx) = mpsc::channel::<Outgoing>(256);

    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let is_end = matches!(msg, Outgoing::End { .. });
            if sink
                .send(Message::Text(msg.to_json().into()))
                .await
                .is_err()
            {
                break;
            }
            if is_end {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let reader = tokio::spawn(async move {
        while let Some(Ok(msg)) = stream.next().await {
            match msg {
                Message::Text(t) => match Incoming::parse(&t) {
                    Ok(ev) => {
                        if in_tx.send(ev).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "unparseable message"),
                },
                Message::Close(_) => break,
                _ => {}
            }
        }
    });
    let report = session::run(deps, in_rx, out_tx).await;
    reader.abort();
    let _ = writer.await;
    tracing::info!(turns = report.turns, ended_by = %report.ended_by, "socket closed");
}

async fn home() -> axum::response::Html<String> {
    let try_link = if crate::web_try::enabled() {
        "<p><a href=\"/try\">Try it in your browser</a> (uses your microphone and speakers).</p>"
    } else {
        ""
    };
    axum::response::Html(format!(
        "<!doctype html><meta charset=utf-8><title>Lamp Nine</title>\
         <body style=\"font-family:Georgia,serif;max-width:36em;margin:4em auto;line-height:1.5\">\
         <h1>Lamp Nine is lit</h1>\
         <p>This is the voice server for <b>Lamp Nine</b>, a phone-call mystery built on \
         Twilio Conversation Relay. Call the phone number to talk to Wren, the keeper of \
         the lighthouse.</p>{try_link}\
         <p><a href=\"https://github.com/brandosabatini/lamp-nine\">Source code</a></p>"
    ))
}
