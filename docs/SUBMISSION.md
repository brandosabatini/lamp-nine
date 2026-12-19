# Lamp Nine: submission kit

## Devpost text description

**Tagline:** Call a lighthouse keeper who has waited a century for your call.

### Inspiration
Phone calls used to be magic: a voice from somewhere far away, in the dark. We wanted an AI character that makes a phone call feel like that again, something you call at night, alone, and want to call back tomorrow.

### What it does
Dial the number and **Wren Halloway**, keeper of Lamp Nine on the rock of Gannet Skerry, picks up through a storm-crackled line. Her lamp went dark the night the steamer *Marigold* vanished, and she has been answering the phone ever since.

- **Every call is improvised.** Wren reacts to whatever you say, in a distinct, unhurried voice, in short spoken turns with room for you to talk.
- **She remembers you.** Call back and the very first words are yours: "Lamp Nine. Oh, it's you, Brando. Three times you've rung me. Kettle's on." She keeps a logbook of every call.
- **A mystery solved across calls.** Six fragments of what happened that night unlock depending on what you ask. Bring her the ending and the storm in her finally stops.
- **Sound design on a phone line.** Press 9 to ring the fog bell. Sometimes another voice crosses the line.
- **She never breaks character.** Outages, silence, the time limit, even rate limits are all handled as dialogue.

**Who it is for:** anyone who loves stories, interactive fiction and audio drama; a template for museums, escape rooms, theme parks and brands that want characters people can actually call.

### How we built it
- **Twilio Conversation Relay** handles speech recognition (Deepgram), ElevenLabs text-to-speech (the warm British voice "Lily" on ElevenLabs v4, with delivery tags like `[sighs]` and `[whispering]` that Wren chooses herself), turn-taking and interruption detection. A second voice plays the ghosts on a crossed line. A personalised `welcomeGreeting` is generated before the call even connects, so returning callers are greeted by name with zero extra latency.
- A **Rust** server (axum + tokio) speaks the Conversation Relay WebSocket protocol. Each call is a session actor that streams LLM tokens straight into Twilio `text` messages as they are generated. The brain is swappable with one setting: **open models on Groq's free tier** (the deployed version rotates between `gpt-oss-120b`, `qwen3.8-27b` and `gpt-oss-20b`, moving on whenever one is rate limited), **Anthropic Claude**, or **Google Gemini**.
- **Interruptions:** on `interrupt`, the running generation is aborted at once and the conversation history is repaired with exactly what the caller heard (`utteranceUntilInterrupt`), so Wren picks up naturally instead of repeating herself. `ignoreBackchannel` means an "mm-hm" doesn't cut her off.
- **Latency:** reasoning effort is set low (and on Claude the persona prompt is prompt-cached), tokens stream as they are written, and if the first word is slow Wren covers it in character ("Hold on, love.").
- **Tools drive the call:** `remember_caller`, `uncover_fragment`, `resolve_mystery`, `ring_fog_bell` (Twilio `play`), `crossed_line` (Twilio `language` message switching voice mid-call and back), `end_call` (Twilio `end` after the farewell plays).
- **Server-authoritative story:** the model only ever sees the fragments the caller has uncovered, so it cannot spoil or invent the plot and cannot be talked into the ending.
- **Safety and anti-fraud:** `X-Twilio-Signature` validation on every webhook and the WebSocket upgrade, HMAC session tickets bound to the CallSid, caller-prefix allow-list, per-caller daily caps, concurrency and call-length limits, phone numbers stored only as keyed hashes. Wren is honest if a caller sincerely asks whether she is real, and steps out of the story for real emergencies.
- **Testing without phone minutes:** a text-mode harness (`lamp-nine chat`) runs the exact same session engine in a terminal, and 46 automated tests cover a full call over a real WebSocket, barge-in, fillers, silence, LLM outages, time limits and signature validation.
- **Try it in a browser too:** `/try` runs the same session engine over a WebSocket with the browser's own speech recognition and voices, behind a daily cap so a public link can't drain the free quota.
- **Runs free:** hosted on Render's free plan (it keeps itself awake so Twilio never hits a cold start) with Groq's free tier as the brain.
- All audio (the bell and the video soundtrack) is synthesised from Rust code. No samples, no third-party music.

### Challenges
Making interruptions feel human: it is not enough to stop talking, the character must know what the caller actually heard. Keeping a long-running mystery consistent across calls without letting the model improvise the plot away.

### Accomplishments
A character people call back. A complete voice experience where no failure ever sounds like a failure.

### What's next
A real Twilio Voice JS SDK dial-in for the browser page, more keepers on more lighthouses that know each other, multilingual callers using Conversation Relay language switching, and Twilio Conversation Memory for cross-channel recall (text Wren a postcard).

**Built with:** rust, tokio, axum, twilio, conversation-relay, elevenlabs, deepgram, groq, anthropic, claude, gemini, render, websockets

### Try it
Call Wren: **phone number coming soon**. Or talk to her in your browser: https://lamp-nine.onrender.com/try (Chrome or Edge, allow the microphone; Wren's voice there is the open-source Kokoro model running in your browser). Code: https://github.com/brandosabatini/lamp-nine (MIT)

## Demo video script (target 2:30, hard limit under 3:00)

Record the real call on speaker with screen capture of live captions or a phone screen. Live call first, explanation later.

| Time | Picture | Sound |
|---|---|---|
| 0:00-0:15 | Phone on speaker, number dialled, call connects. Captions. | **Real call.** Wren: "Lamp Nine, Wren Halloway speaking. You'll have to shout, the storm's taken half the wire. Who's this, then?" You: "It's Brando. Why is your light out?" Wren answers (fragment 1). |
| 0:15-0:25 | Title card: Lamp Nine. "Call a lighthouse keeper who has waited a century for your call." | Soundtrack in. |
| 0:25-0:45 | Call continues. Ask about the Marigold, **interrupt her mid-sentence** ("Wait, was someone else on the rock?"). Caption: "Barge-in: she stops instantly and knows what you heard". | Real call audio. |
| 0:45-1:00 | Press 9: the fog bell. If ECHO_VOICE is set, show a crossed-line moment. | Real call audio. |
| 1:00-1:25 | Hang up, call again: she greets you by name. Caption: "Call #2: she remembers you". Show the logbook entry in the terminal briefly. | Real call audio. |
| 1:25-1:55 | Architecture diagram (README). Voice-over: Conversation Relay does speech-to-text, ElevenLabs TTS and turn-taking; a Rust server streams the LLM's tokens over the WebSocket; tools ring bells, switch voices, uncover the story; the story is server-authoritative. | Voice-over + soft soundtrack. |
| 1:55-2:15 | Quick cuts: `cargo test` 45 passing, `lamp-nine chat` text harness, signature validation code. Voice-over: never breaks character, anti-fraud, privacy. | Voice-over. |
| 2:15-2:30 | Card: phone number, GitHub link, "She has kept the light for a hundred years. She is still waiting." | Soundtrack out. |

Music: `media/soundtrack.wav` generated by `cargo run --release --example make_assets` (original, synthesised in code, no copyright).

## Launch checklist
1. Request the $25 promo code (form linked from the Devpost Resources page; fulfilment pauses Dec 23 to Jan 4; deadline Jan 22, 2027 12:00 PT). Redeem: Console > Billing > Overview > Add more funds > Redeem promo code.
2. Buy or use a Twilio number; set its Voice webhook to `https://<PUBLIC_URL>/twiml` (POST).
3. Deploy (Docker or `cargo run --release -- serve`) with `.env` filled in; keep `/data` on a persistent volume.
4. Make the GitHub repository **public** (MIT license shows at the top).
5. Record the demo video with a real call, upload to YouTube as public, under 3 minutes.
6. Put the phone number in the Devpost submission so judges can call.
7. After judging: release the number and shut down the server.
