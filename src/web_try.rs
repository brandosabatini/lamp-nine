//! `/try`: talk to Wren from a browser, using the same session engine as a
//! phone call. Off unless `TRY_PAGE=on`.
//!
//! The page uses the browser's own speech recognition and speech synthesis
//! (Chrome, Edge, Safari), so it works as a voice demo without a phone line.
//! A daily cap keeps a public URL from draining a free LLM quota.

use crate::{
    persona,
    protocol::{Incoming, Outgoing, Setup},
    security,
    server::AppState,
};
use axum::{
    extract::{
        Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::StatusCode,
    response::{Html, IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
use tokio::sync::mpsc;

/// Sessions opened today (UTC day number, count).
#[derive(Clone, Default)]
pub struct TryCounter(Arc<Mutex<(u64, u32)>>);

impl TryCounter {
    /// Count one session; false once today's cap is reached.
    pub fn admit(&self, cap: u32) -> bool {
        let today = security::now_secs() / 86_400;
        let mut g = self.0.lock().unwrap();
        if g.0 != today {
            *g = (today, 0);
        }
        if g.1 >= cap {
            return false;
        }
        g.1 += 1;
        true
    }
}

static WEB_CALLS: AtomicU32 = AtomicU32::new(0);

pub fn enabled() -> bool {
    std::env::var("TRY_PAGE").is_ok_and(|v| v.trim() == "on")
}

fn daily_cap() -> u32 {
    std::env::var("TRY_MAX_SESSIONS_PER_DAY")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(25)
}

pub async fn page() -> Response {
    if !enabled() {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    Html(PAGE).into_response()
}

#[derive(Deserialize)]
pub struct TryParams {
    /// Random id the page keeps in localStorage, so Wren remembers a browser.
    #[serde(default)]
    visitor: String,
}

pub async fn ws(
    State(st): State<AppState>,
    Query(p): Query<TryParams>,
    ws: WebSocketUpgrade,
) -> Response {
    if !enabled() {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    if !st.try_counter.admit(daily_cap()) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            "the line is closed for tonight",
        )
            .into_response();
    }
    let Some(slot) = st.gate.open_slot() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "line busy").into_response();
    };
    let visitor: String = p
        .visitor
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(32)
        .collect();
    ws.max_message_size(8 * 1024)
        .on_upgrade(move |socket| async move {
            bridge(st, socket, visitor).await;
            drop(slot);
        })
}

async fn bridge(st: AppState, socket: WebSocket, visitor: String) {
    let deps = st.deps.clone();
    let from = format!("web-{visitor}");
    let caller_id = security::caller_id(&deps.cfg.server_secret, &from);
    let record = deps.memory.load(&caller_id).await;
    let n = WEB_CALLS.fetch_add(1, Ordering::Relaxed);
    let call_sid = format!("CAweb{n}{}", security::now_secs());
    let ticket = security::issue_ticket(&deps.cfg.server_secret, &call_sid, 60);

    let (mut sink, mut stream) = socket.split();
    let greeting = json!({"type": "greeting", "text": persona::greeting(&record)}).to_string();
    if sink.send(Message::Text(greeting.into())).await.is_err() {
        return;
    }

    let (in_tx, in_rx) = mpsc::channel::<Incoming>(64);
    let (out_tx, mut out_rx) = mpsc::channel::<Outgoing>(256);
    let _ = in_tx
        .send(Incoming::Setup(Setup {
            call_sid,
            from,
            custom_parameters: [("ticket".to_string(), ticket)].into(),
            ..Default::default()
        }))
        .await;

    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let is_end = matches!(msg, Outgoing::End { .. });
            if sink
                .send(Message::Text(msg.to_json().into()))
                .await
                .is_err()
                || is_end
            {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let reader = tokio::spawn(async move {
        while let Some(Ok(Message::Text(t))) = stream.next().await {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else {
                continue;
            };
            let ev = match v["type"].as_str().unwrap_or_default() {
                "prompt" => {
                    let text: String = v["text"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(500)
                        .collect();
                    if text.trim().is_empty() {
                        continue;
                    }
                    Incoming::Prompt {
                        voice_prompt: text,
                        lang: Some("en-US".into()),
                        last: true,
                    }
                }
                "interrupt" => Incoming::Interrupt {
                    utterance: v["heard"].as_str().unwrap_or_default().to_string(),
                    duration_ms: 0,
                },
                "dtmf" => Incoming::Dtmf {
                    digit: v["digit"].as_str().unwrap_or("9").chars().take(1).collect(),
                },
                _ => continue,
            };
            if in_tx.send(ev).await.is_err() {
                break;
            }
        }
    });
    let report = crate::session::run(deps, in_rx, out_tx).await;
    reader.abort();
    let _ = writer.await;
    tracing::info!(turns = report.turns, ended_by = %report.ended_by, "web session closed");
}

const PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Lamp Nine: ring the lighthouse</title>
<style>
 body{margin:0;background:#0b1220;color:#e8e2d0;font-family:Georgia,serif;display:flex;justify-content:center}
 main{width:min(40em,94vw);padding:2em 0}
 h1{font-weight:normal;letter-spacing:.04em;margin:.2em 0} p.sub{color:#9aa4b8;margin-top:0}
 #log{background:#111a2e;border:1px solid #24324f;border-radius:10px;padding:1em;height:55vh;overflow-y:auto}
 .w{color:#f3c969;margin:.5em 0} .u{color:#9fd3ff;margin:.5em 0;text-align:right} .s{color:#6f7a90;font-style:italic;margin:.4em 0;font-size:.9em}
 form{display:flex;gap:.5em;margin-top:.8em} input{flex:1;padding:.7em;border-radius:8px;border:1px solid #24324f;background:#0e1628;color:#e8e2d0;font:inherit}
 button{padding:.7em 1em;border-radius:8px;border:0;background:#f3c969;color:#1a1300;font:inherit;cursor:pointer} button.alt{background:#24324f;color:#e8e2d0}
 button:disabled{opacity:.5;cursor:default} .row{display:flex;gap:.5em;margin-top:.6em;flex-wrap:wrap}
</style></head><body><main>
<h1>Lamp Nine</h1>
<p class="sub">A lighthouse keeper who has waited a century for your call. Type, or press the microphone and speak.</p>
<div id="log"></div>
<form id="f"><input id="t" autocomplete="off" placeholder="Say something to Wren..." disabled><button id="send" disabled>Send</button></form>
<div class="row"><button class="alt" id="ring">Ring the line</button><button class="alt" id="mic" disabled>Hold to speak</button><button class="alt" id="bell" disabled>Press 9 (fog bell)</button><button class="alt" id="hang" disabled>Hang up</button></div>
<p class="sub" style="margin-top:1em;font-size:.85em">Browser voice: <select id="voice" style="background:#0e1628;color:#e8e2d0;border:1px solid #24324f;border-radius:6px;padding:.2em"></select><br>
This is a browser demo of the phone experience, using your browser's own voices. For the most human one, open this page in Microsoft Edge and pick a "(natural)" voice. On the phone, Wren speaks with an ElevenLabs voice.</p>
<script>
const log=document.getElementById('log'),t=document.getElementById('t');
let ws=null,cur=null,curText='',queue='',voice=null,echo=false;
const id=localStorage.lampVisitor||(localStorage.lampVisitor=Math.random().toString(36).slice(2,14));
function line(cls,txt){const d=document.createElement('div');d.className=cls;d.textContent=txt;log.appendChild(d);log.scrollTop=log.scrollHeight;return d}
// Best voices first: neural "Natural"/"Online" voices (Edge, Windows 11, macOS),
// then Google's network voices, then any British or English female voice.
const PREFS=[/(sonia|libby|maisie|abbi|bella|hollie).*natural/i,/natural.*en-gb/i,/en-gb.*natural/i,/natural|neural|online/i,/google uk english female/i,/serena|kate|stephanie|martha|fiona|moira/i,/female/i];
const sel=document.getElementById('voice');
function score(v){if(!v.lang.toLowerCase().startsWith('en'))return 99;const i=PREFS.findIndex(r=>r.test(v.name+' '+v.lang));return (i<0?PREFS.length:i)+(v.lang.toLowerCase()==='en-gb'?0:.5)}
function loadVoices(){const vs=speechSynthesis.getVoices().filter(v=>v.lang.toLowerCase().startsWith('en')).sort((a,b)=>score(a)-score(b));if(!vs.length)return;
 const keep=localStorage.lampVoice;sel.innerHTML='';for(const v of vs){const o=document.createElement('option');o.value=v.name;o.textContent=v.name.replace(/Microsoft |Google /,'')+(/natural|online/i.test(v.name)?'  (natural)':'');sel.appendChild(o)}
 sel.value=vs.some(v=>v.name===keep)?keep:vs[0].name;voice=vs.find(v=>v.name===sel.value)}
sel.onchange=()=>{localStorage.lampVoice=sel.value;voice=speechSynthesis.getVoices().find(v=>v.name===sel.value)};
speechSynthesis.onvoiceschanged=loadVoices;loadVoices();
// Wren's phone voice understands tags like [sighs]; the browser would read them out.
function clean(s){return s.replace(/\[[a-z ]{2,24}\]\s*/gi,'')}
function speak(s){s=clean(s);if(!s.trim())return;const u=new SpeechSynthesisUtterance(s);if(voice)u.voice=voice;
 const natural=voice&&/natural|online/i.test(voice.name);u.rate=echo?1:(natural?1:.92);u.pitch=echo?.6:(natural?1:.95);speechSynthesis.speak(u)}
function flushSpeech(force){const m=force?queue.length:Math.max(queue.lastIndexOf('. '),queue.lastIndexOf('? '),queue.lastIndexOf('! '))+1;if(m>0){speak(queue.slice(0,m));queue=queue.slice(m)}}
function setUp(on){for(const b of ['send','mic','bell','hang'])document.getElementById(b).disabled=!on;t.disabled=!on;document.getElementById('ring').disabled=on;if(on)t.focus()}
document.getElementById('ring').onclick=()=>{
 const proto=location.protocol==='https:'?'wss':'ws';
 ws=new WebSocket(`${proto}://${location.host}/try/ws?visitor=${id}`);
 line('s','ringing...');
 ws.onmessage=e=>{const m=JSON.parse(e.data);
  if(m.type==='greeting'){line('w','Wren: '+m.text);speak(m.text);setUp(true)}
  else if(m.type==='text'){if(!cur&&m.token){cur=line('w','Wren: ');curText=''}if(cur){curText+=m.token;cur.textContent='Wren: '+clean(curText);queue+=m.token;flushSpeech(false)}if(m.last){flushSpeech(true);cur=null}log.scrollTop=log.scrollHeight}
  else if(m.type==='play'){line('s','[the fog bell rings]');new Audio(m.source).play().catch(()=>{})}
  else if(m.type==='language'){echo=!echo;line('s',echo?'[the line crackles: another voice]':'[the crackle fades]')}
  else if(m.type==='end'){flushSpeech(true);line('s','[the line goes dead]');ws.close()}};
 ws.onclose=()=>{setUp(false);ws=null};
 ws.onerror=()=>line('s','[no answer. The line may be closed for tonight.]');
};
document.getElementById('f').onsubmit=e=>{e.preventDefault();const s=t.value.trim();if(!s||!ws)return;
 if(speechSynthesis.speaking){speechSynthesis.cancel();ws.send(JSON.stringify({type:'interrupt',heard:curText}));cur=null;queue=''}
 line('u',s);ws.send(JSON.stringify({type:'prompt',text:s}));t.value=''};
document.getElementById('bell').onclick=()=>ws&&ws.send(JSON.stringify({type:'dtmf',digit:'9'}));
document.getElementById('hang').onclick=()=>{speechSynthesis.cancel();ws&&ws.close()};
const SR=window.SpeechRecognition||window.webkitSpeechRecognition,mic=document.getElementById('mic');
if(!SR){mic.title='Speech recognition is not available in this browser';mic.style.display='none'}
else{const r=new SR();r.lang='en-US';r.interimResults=false;
 r.onresult=e=>{t.value=e.results[0][0].transcript;document.getElementById('f').requestSubmit()};
 mic.onmousedown=mic.ontouchstart=()=>{speechSynthesis.cancel();try{r.start()}catch(_){}};mic.onmouseup=mic.ontouchend=()=>r.stop()}
</script></main></body></html>
"#;
