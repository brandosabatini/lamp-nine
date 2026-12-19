use lamp_nine::{
    build_llm,
    config::Config,
    memory::MemoryStore,
    persona,
    protocol::{Incoming, Outgoing, Setup},
    security,
    server::{self, AppState},
    session::{self, Deps},
};
use std::{io::Write, sync::Arc};
use tokio::{io::AsyncBufReadExt, sync::mpsc};

const USAGE: &str = "lamp-nine

USAGE:
  lamp-nine serve                 run the Twilio webhook + Conversation Relay WebSocket server
  lamp-nine chat [--caller NUM]   talk to Wren in your terminal (no phone minutes needed)
  lamp-nine twiml                 print example TwiML for the configured PUBLIC_URL

In chat: type to speak. /interrupt cuts Wren off mid-sentence, /dtmf 9 rings the
fog bell, /quit hangs up. Set LLM_PROVIDER=mock to run fully offline.";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "lamp_nine=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = Config::from_env();
    match args.first().map(String::as_str) {
        Some("serve") => serve(cfg).await,
        Some("chat") => {
            let caller = args
                .iter()
                .position(|a| a == "--caller")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_else(|| "+15550100100".into());
            chat(cfg, caller).await
        }
        Some("twiml") => {
            println!(
                "{}",
                server::connect_twiml(
                    &cfg,
                    &persona::greeting(&Default::default()),
                    "EXAMPLE-TICKET"
                )
            );
            Ok(())
        }
        _ => {
            println!("{USAGE}");
            Ok(())
        }
    }
}

fn deps(cfg: Config) -> anyhow::Result<Deps> {
    let llm = build_llm(&cfg)?;
    let memory = Arc::new(MemoryStore::new(&cfg.data_dir)?);
    Ok(Deps {
        cfg: Arc::new(cfg),
        llm,
        memory,
    })
}

async fn serve(cfg: Config) -> anyhow::Result<()> {
    if cfg.skip_signature_validation {
        tracing::warn!("SKIP_SIGNATURE_VALIDATION=true: do not use this in production");
    }
    let bind = cfg.bind.clone();
    let public = cfg.public_url.clone();
    let app = server::router(AppState::new(deps(cfg)?));
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!(%bind, voice_webhook = %format!("{public}/twiml"), "Lamp Nine is lit");
    keep_awake(&public);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

/// Free hosts (Render) put a service to sleep after ~15 idle minutes, and a
/// sleeping service answers Twilio's webhook too late. With KEEP_AWAKE_MINS
/// set, the server requests its own public health check on that interval.
fn keep_awake(public_url: &str) {
    let mins: u64 = std::env::var("KEEP_AWAKE_MINS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    if mins == 0 || !public_url.starts_with("https://") {
        return;
    }
    let url = format!("{public_url}/healthz");
    tracing::info!(%url, mins, "keep-awake ping enabled");
    tokio::spawn(async move {
        let http = reqwest::Client::new();
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(mins * 60));
        tick.tick().await;
        loop {
            tick.tick().await;
            if let Err(e) = http.get(&url).send().await {
                tracing::warn!(error = %e, "keep-awake ping failed");
            }
        }
    });
}

async fn chat(mut cfg: Config, caller: String) -> anyhow::Result<()> {
    if cfg.llm.provider != "mock" && cfg.llm.api_key.is_none() {
        eprintln!(
            "(no API key set for LLM_PROVIDER={}: using the offline mock Keeper)",
            cfg.llm.provider
        );
        cfg.llm.provider = "mock".into();
    }
    cfg.limits.filler_after = cfg
        .limits
        .filler_after
        .max(std::time::Duration::from_millis(1200));
    cfg.limits.speech_chars_per_sec = 200.0; // no audio to wait for in text mode
    let deps = deps(cfg)?;
    let caller_id = security::caller_id(&deps.cfg.server_secret, &caller);
    let record = deps.memory.load(&caller_id).await;
    println!(
        "\x1b[2m[ringing Lamp Nine as {caller}... call #{}]\x1b[0m",
        record.calls + 1
    );
    println!("\x1b[33mWren:\x1b[0m {}", persona::greeting(&record));

    let (in_tx, in_rx) = mpsc::channel(64);
    let (out_tx, mut out_rx) = mpsc::channel::<Outgoing>(256);
    let call_sid = "CAlocal".to_string();
    let ticket = security::issue_ticket(&deps.cfg.server_secret, &call_sid, 60);
    in_tx
        .send(Incoming::Setup(Setup {
            call_sid,
            from: caller.clone(),
            custom_parameters: [("ticket".to_string(), ticket)].into(),
            ..Default::default()
        }))
        .await?;
    let call = tokio::spawn(session::run(deps, in_rx, out_tx));

    // Signals "Wren finished speaking", so piped scripts behave like a polite caller.
    let turn_done = Arc::new(tokio::sync::Notify::new());
    let turn_done_tx = turn_done.clone();
    let printer = tokio::spawn(async move {
        let mut speaking = false;
        let seen = Arc::new(std::sync::atomic::AtomicU64::new(0));
        while let Some(msg) = out_rx.recv().await {
            let n = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            match msg {
                Outgoing::Text { token, last, .. } => {
                    if !speaking && !token.is_empty() {
                        print!("\x1b[33mWren:\x1b[0m ");
                        speaking = true;
                    }
                    print!("{token}");
                    if last && speaking {
                        println!();
                        speaking = false;
                    }
                    if last {
                        // A flush can happen mid-turn (before a bell); only signal once output goes quiet.
                        let (seen, done) = (seen.clone(), turn_done_tx.clone());
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                            if seen.load(std::sync::atomic::Ordering::SeqCst) == n {
                                done.notify_one();
                            }
                        });
                    }
                }
                Outgoing::Play { source, .. } => println!("\x1b[2m[sound: {source}]\x1b[0m"),
                Outgoing::Language { voice, .. } => {
                    println!("\x1b[2m[voice -> {}]\x1b[0m", voice.unwrap_or_default())
                }
                Outgoing::End { handoff_data } => {
                    turn_done_tx.notify_one();
                    println!(
                        "\n\x1b[2m[the line goes dead: {}]\x1b[0m",
                        handoff_data.unwrap_or_default()
                    );
                    break;
                }
                Outgoing::SendDigits { .. } => {}
            }
            let _ = std::io::stdout().flush();
        }
    });

    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim().to_string();
        if call.is_finished() {
            break;
        }
        let ev = match line.as_str() {
            "" => continue,
            "/quit" => break,
            "/interrupt" => Incoming::Interrupt {
                utterance: String::new(),
                duration_ms: 0,
            },
            l if l.starts_with("/dtmf ") => Incoming::Dtmf {
                digit: l[6..].trim().to_string(),
            },
            l => Incoming::Prompt {
                voice_prompt: l.to_string(),
                lang: Some("en-US".into()),
                last: true,
            },
        };
        let wait = matches!(ev, Incoming::Prompt { .. });
        if line != "/interrupt" && line.starts_with('/') && !line.starts_with("/dtmf") {
            eprintln!("unknown command {line}");
            continue;
        }
        if in_tx.send(ev).await.is_err() {
            break;
        }
        if wait {
            println!("\x1b[36mYou:\x1b[0m {line}");
            let _ = tokio::time::timeout(std::time::Duration::from_secs(90), turn_done.notified())
                .await;
        }
    }
    drop(in_tx);
    let report = call.await?;
    let _ = printer.await;
    if let Some(entry) = report.logbook_entry {
        println!("\x1b[2m[Wren's logbook: {entry}]\x1b[0m");
    }
    Ok(())
}
