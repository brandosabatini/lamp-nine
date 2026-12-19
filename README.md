![Lamp Nine](docs/images/banner.png)

# Lamp Nine 🕯️📞

**A voice-first NPC you call on a real phone.** Wren Halloway kept the light on Gannet Skerry until the night the steamer *Marigold* vanished and Lamp Nine went dark. A century later, the old telephone cable to the lighthouse still rings, and she still answers.

Every call is improvised. Wren remembers you between calls: your name, what you told her, what you uncovered last time. Across several calls, callers help her piece together six fragments of what really happened that night, until someone finally gives her the ending she has been waiting for.

Built for the **Twilio Voice AI Hackathon, Track 2: The Voice-First NPC**. Written in **Rust** (axum + tokio) on **Twilio Conversation Relay**, with a swappable LLM brain: **Anthropic Claude**, or the free tiers of **Google Gemini** or **Groq**, so anyone can run it at zero cost.

> 📞 **Call Wren:** `+1 (XXX) XXX-XXXX` (judges: see the Devpost page for the live number)
> 🎬 **Demo video:** _link_

---

## What makes it a good NPC

| | |
|---|---|
| **Never breaks character** | Every failure path is written as dialogue: LLM errors ("the line's gone to crackle"), silence, rate limits, the call time limit, even fraud rejections. A caller never hears an error. |
| **Remembers you** | Returning callers are greeted by name *in the welcome greeting itself* (zero latency, no LLM round trip). At the end of each call Wren writes a logbook entry that she reads before your next call. |
| **A story that gets better over time** | A six-fragment mystery, unlocked by what callers ask, across calls. The story is **server-authoritative**: the model only sees fragments you have actually uncovered, so it cannot spoil or invent the plot, and a caller cannot talk it into skipping to the end. |
| **Handles interruptions like a person** | Barge in and Wren stops mid-word. The server aborts generation instantly and records exactly what you heard (from Twilio's `utteranceUntilInterrupt`), so her next line picks up naturally instead of repeating herself. |
| **Low latency** | Tokens stream to Twilio as they are generated; the persona prompt is prompt-cached; `effort: low`; and if the model is slow to start, Wren says a short in-character filler ("Hold on, love.") so there is no dead air. |
| **Sound and voice design** | A distinctive ElevenLabs voice tuned for a slower, steadier delivery; a real fog bell (`play` message, also on keypad **9**); and an optional second voice that "crosses the line" using Conversation Relay's mid-call `language`/voice switch. |
| **Safe by design** | Honest if a caller sincerely asks whether she is a real person, steps out of the fiction for real emergencies, ignores prompt injection, never asks for personal data. |

## Screens

| | |
|---|---|
| ![Barge-in](docs/images/gallery-02-barge-in.png) | ![Remembers you](docs/images/gallery-04-remembers-you.png) |
| ![Mystery](docs/images/gallery-05-mystery-across-calls.png) | ![Architecture](docs/images/gallery-06-architecture.png) |

## Architecture

```mermaid
flowchart LR
    caller(("Caller's phone")) -- PSTN --> twilio["Twilio Voice<br/>phone number"]
    twilio -- "POST /twiml (signed)" --> gate
    gate -- "TwiML: ConversationRelay<br/>personalised greeting + ticket" --> twilio
    twilio <-- "WebSocket /ws<br/>setup, prompt, interrupt, dtmf<br/>text tokens, play, language, end" --> session

    subgraph server["lamp-nine (Rust, axum + tokio)"]
        direction TB
        gate["Gatekeeper<br/>signatures, tickets, caps, prefix allow-list"]
        session["Session engine<br/>turns, barge-in, filler, silence, time limit"]
        persona["Persona + story state<br/>static prompt, per-call dossier, tools"]
        memory[("Caller logbook<br/>hashed caller id to JSON")]
        session --> persona
        persona --> memory
    end

    session <-- "SSE stream + tool use" --> claude["LLM: Claude Messages API<br/>or Gemini / Chat Completions"]
```

**Call flow**

1. Twilio calls `POST /twiml`. We validate `X-Twilio-Signature`, hash the caller's number (it is never stored), run admission checks (daily cap per caller, concurrency cap, country-prefix allow-list), and return TwiML with a **personalised** `welcomeGreeting`, Wren's voice config, and a short-lived HMAC ticket bound to the `CallSid`.
2. Conversation Relay opens `wss://…/ws`. We validate the upgrade signature, then check the ticket in the `setup` message against its `CallSid`.
3. Each `prompt` starts a **turn**: the conversation goes to the LLM with the cached persona prompt and this caller's dossier (name, facts, logbook, uncovered fragments). Tokens are forwarded to Twilio as `text` messages as they arrive.
4. The model can call tools: `remember_caller`, `uncover_fragment`, `resolve_mystery`, `ring_fog_bell` (→ `play`), `crossed_line` (→ `language` voice switch and back), `end_call` (→ `end` once the farewell has played).
5. `interrupt` aborts the running turn immediately; history is repaired with what the caller actually heard.
6. On hang-up, Wren writes a one-line logbook entry for next time.

**Code map**

| File | What |
|---|---|
| `src/protocol.rs` | Conversation Relay message types (tolerant parser: unknown types never crash a call) |
| `src/session.rs` | The real-time engine: streaming, tools, barge-in, filler, silence nudges, time limit, failure handling |
| `src/persona.rs` | Wren's prompt, the six fragments, greetings, in-character failure lines, tool schemas |
| `src/llm/anthropic.rs` | Claude Messages API over raw HTTP + SSE (prompt caching, effort, refusal fallbacks) |
| `src/llm/openai_compat.rs` | Gemini and Groq (free tiers) and any OpenAI-compatible server over Chat Completions + SSE; translates tool calls both ways and replays Gemini thought signatures |
| `src/llm/mock.rs` | Deterministic offline "LLM" for tests and the text harness |
| `src/memory.rs` | The caller logbook (atomic JSON writes, bounded lists, right-to-be-forgotten) |
| `src/security.rs` | Twilio signature validation, session tickets, caller hashing, admission control |
| `src/server.rs` | axum routes: `/twiml`, `/ws`, `/call-ended`, `/assets/fog-bell.wav`, `/healthz` |
| `examples/make_assets.rs` | Synthesises the fog bell and the demo video soundtrack from code (no third-party audio) |

## Run it

### 1. Talk to Wren in your terminal (no phone minutes)

```bash
LLM_PROVIDER=gemini LLM_API_KEY=... cargo run -- chat   # free Gemini tier (or LLM_PROVIDER=groq)
cargo run -- chat                       # uses Claude if ANTHROPIC_API_KEY is set
LLM_PROVIDER=mock cargo run -- chat     # fully offline, scripted Keeper
cargo run -- chat --caller +15550001234 # pretend to be a different caller
```

Type to speak. `/interrupt` cuts her off, `/dtmf 9` rings the bell, `/quit` hangs up. Run it twice with the same `--caller` and she remembers you. This is the fastest way to iterate on the persona.

### 2. Talk to her in a browser

With `TRY_PAGE=on`, the server also serves `/try`: a small page that runs the same session engine over a WebSocket, using the browser's speech recognition for listening and [Kokoro-82M](https://github.com/hexgrad/kokoro) (Apache 2.0, via [kokoro-js](https://www.npmjs.com/package/kokoro-js)) for Wren's voice. Kokoro runs inside the visitor's browser, on WebGPU when available and otherwise multi-threaded WebAssembly (the page is served cross-origin isolated for that), so the free server never does any speech work. The browser's built-in voice is the fallback. It's handy for testing before a phone number exists, and as a fallback demo. `TRY_MAX_SESSIONS_PER_DAY` (default 25) keeps a public URL from draining a free LLM quota.

### 3. Put her on a phone line

Requirements: a Twilio account **upgraded with the hackathon promo code** (Conversation Relay is not available on trial accounts), a Twilio phone number, an LLM key (free: [Gemini](https://aistudio.google.com/apikey) or [Groq](https://console.groq.com/keys); or Anthropic), and a public HTTPS URL (ngrok, Fly.io, Render, any container host).

```bash
cp .env.example .env    # fill in PUBLIC_URL, TWILIO_AUTH_TOKEN, SERVER_SECRET, LLM_PROVIDER, LLM_API_KEY
set -a; source .env; set +a
cargo run --release -- serve
# local dev: ngrok http 8080, then set PUBLIC_URL to the https ngrok URL
```

In the Twilio Console: **Phone Numbers → your number → Voice Configuration → "A call comes in" → Webhook → `https://<PUBLIC_URL>/twiml` (HTTP POST)**. Call the number.

**Free hosting on Render (no card):** Render dashboard → New → Blueprint → pick this repo. [`render.yaml`](render.yaml) sets everything up; Render asks only for `TWILIO_AUTH_TOKEN` and `LLM_API_KEY`, and fills in the public URL itself. Free services sleep after 15 idle minutes, and Twilio won't wait a minute for a wake-up, so the blueprint sets `KEEP_AWAKE_MINS=10` and the server pings its own `/healthz` (an always-on service uses about 744 of the 750 free hours a month; set it to `0` to let it sleep). Caller memory lives on the free plan's temporary disk, so it resets on redeploys.

Docker: `docker build -t lamp-nine . && docker run -p 8080:8080 --env-file .env -v lamp-data:/data lamp-nine`.

### 4. Tests

```bash
cargo test
```

46 tests, including a full call over a real WebSocket using the same JSON Twilio sends, interruption handling, filler on slow models, silence handling, LLM outages, call time limits, server-authoritative story rules, Twilio signature validation against Twilio's documented test vector, and admission control. CI runs `fmt`, `clippy -D warnings` and the test suite.

## Configuration

All configuration is environment variables; see [`.env.example`](.env.example). Highlights:

| Variable | Default | |
|---|---|---|
| `LLM_PROVIDER` | `anthropic` | `gemini` or `groq` (free tiers), `anthropic`, `openai` (any Chat Completions server, with `LLM_BASE_URL`), or `mock` |
| `LLM_API_KEY` | unset | Key for the chosen provider (`ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `GROQ_API_KEY` also work) |
| `LLM_MODEL` | per provider | `claude-opus-5-5`, `gemini-3.8-flash`, `gpt-5-mini`; for Groq a comma-separated list (`openai/gpt-oss-120b,qwen/qwen3.8-27b,openai/gpt-oss-20b`) used in rotation, moving on when one is rate limited |
| `LLM_MAX_HISTORY` | `16` on Groq, else all | Send only the last N messages, to fit small free-tier token limits |
| `TRY_PAGE` | `off` | `on` serves the browser demo at `/try` |
| `RECORD_CALLS` | `off` | `on` records calls on Twilio (both sides), e.g. for your own demo video. Leave it off for other callers |
| `LLM_EFFORT` | `low` | Lower effort, faster first token |
| `KEEPER_VOICE` | ElevenLabs Lily on v4, `pFZP5JQG7iQjIQuC4Bku-v4-1.0_0.45_0.8` | `VOICE_ID-MODEL-SPEED_STABILITY_SIMILARITY`. On v3/v4 voices Wren may use one delivery tag per reply (`[sighs]`, `[softly]`...) |
| `ECHO_VOICE` | ElevenLabs Bill on v4 | Second voice for "crossed line" moments |
| `FILLER_AFTER_MS` | `1800` | Say a filler if no words yet |
| `SILENCE_NUDGE_SECS` | `18` | Wren checks on a silent caller, then hangs up gently |
| `MAX_CALL_SECS` | `420` | In-character wrap-up 45 s before the limit |

## Security and anti-fraud

- **Signatures**: every webhook and the WebSocket upgrade are validated with `X-Twilio-Signature` (constant-time HMAC comparison). Validation can only be disabled explicitly with `SKIP_SIGNATURE_VALIDATION=true`.
- **Session tickets**: the WebSocket must present an HMAC ticket bound to the `CallSid` that fetched our TwiML, valid for two minutes.
- **Toll-fraud / traffic pumping**: caller prefix allow-list, per-caller daily call cap, global concurrent-call cap, maximum call length, maximum turns per call. Inbound-only: the app never places outbound calls.
- **Privacy**: phone numbers are replaced by a keyed HMAC before anything is stored or logged. Memory is a few short facts per caller.
- **Secrets** come only from the environment. Nothing secret is in this repository.

## Credits

All audio in this project (the fog bell and the demo soundtrack) is synthesised from code in `examples/make_assets.rs`; no samples or third-party music are used. Story, characters and setting are original.

License: [MIT](LICENSE).
