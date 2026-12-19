"""Build the Lamp Nine demo video.

python build.py <kokoro.onnx> <voices.bin> <soundtrack.wav> <workdir> [call_media]

Without call_media, the first 30 s are a silent placeholder card. With it (a
video, or an audio recording of a real call such as a Twilio call recording),
that clip opens the video with no music, then the narrated part follows with
soft music underneath. Outputs <workdir>/lamp-nine-demo.mp4 and captions.srt.
"""
import os, sys, json, subprocess
from PIL import Image, ImageDraw, ImageFont, ImageFilter

KOKORO, VOICES, MUSIC, WORK = sys.argv[1:5]
CALL = sys.argv[5] if len(sys.argv) > 5 else None
os.makedirs(WORK, exist_ok=True)
W, H = 1280, 720
F = '/usr/share/fonts/truetype/dejavu/'
font = lambda n, s: ImageFont.truetype(F + n, s)
serif_b = lambda s: font('DejaVuSerif-Bold.ttf', s)
serif = lambda s: font('DejaVuSerif.ttf', s)
sans = lambda s: font('DejaVuSans.ttf', s)
sans_b = lambda s: font('DejaVuSans-Bold.ttf', s)
NAVY = (10, 16, 30); AMBER = (255, 190, 90); FOG = (200, 210, 225); DIM = (120, 135, 160); RED = (240, 90, 80)

def run(*a):
    subprocess.run(a, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

def dur(path):
    out = subprocess.run(['ffprobe', '-v', 'error', '-show_entries', 'format=duration', '-of', 'json', path],
                         capture_output=True, text=True, check=True).stdout
    return float(json.loads(out)['format']['duration'])

def make_bg():
    im = Image.new('RGB', (W, H), NAVY); d = ImageDraw.Draw(im)
    for y in range(H):
        t = y / H; d.line([(0, y), (W, y)], fill=(int(10 + 18 * t), int(16 + 22 * t), int(30 + 30 * t)))
    beam = Image.new('L', (W // 4, H // 4), 0); bd = ImageDraw.Draw(beam)
    bd.polygon([(1120 // 4, (H - 385) // 4), (0, (H - 385) // 4 - 80), (0, (H - 385) // 4 + 20)], fill=60)
    beam = beam.filter(ImageFilter.GaussianBlur(8)).resize((W, H))
    im = Image.composite(Image.new('RGB', (W, H), (255, 210, 140)), im, beam)
    d = ImageDraw.Draw(im)
    d.rectangle([0, H - 120, W, H], fill=(8, 12, 22))
    d.polygon([(980, H - 120), (1060, H - 170), (1180, H - 165), (1260, H - 120)], fill=(5, 8, 14))
    d.polygon([(1085, H - 165), (1155, H - 165), (1140, H - 370), (1100, H - 370)], fill=(18, 22, 34))
    d.rectangle([1092, H - 400, 1148, H - 370], fill=(18, 22, 34))
    d.ellipse([1105, H - 395, 1135, H - 375], fill=AMBER)
    return im
BG = make_bg()

def wrap(d, text, fnt, maxw):
    words = text.split(); lines = []; cur = ''
    for w in words:
        t = (cur + ' ' + w).strip()
        if d.textlength(t, font=fnt) <= maxw: cur = t
        else: lines.append(cur); cur = w
    if cur: lines.append(cur)
    return lines

def transcript(items, header, badge=None):
    im = BG.copy(); d = ImageDraw.Draw(im)
    d.rounded_rectangle([60, 50, 860, 670], radius=28, fill=(16, 22, 38), outline=(60, 75, 100), width=2)
    d.text((90, 76), header, font=sans_b(22), fill=FOG)
    y = 130
    for who, text in items:
        col = AMBER if who == 'Wren' else (150, 200, 255) if who == 'You' else (190, 140, 255)
        d.text((90, y), who.upper(), font=sans_b(16), fill=col); y += 24
        for ln in wrap(d, text, serif(22), 720):
            d.text((90, y), ln, font=serif(22), fill=FOG); y += 30
        y += 12
    if badge:
        d.rounded_rectangle([90, 615, 90 + d.textlength(badge, font=sans_b(18)) + 30, 650], radius=16, fill=(60, 40, 10))
        d.text((105, 621), badge, font=sans_b(18), fill=AMBER)
    return im

def card(title, subtitle=None, bullets=(), kicker=None):
    im = BG.copy(); d = ImageDraw.Draw(im); y = 110
    if kicker: d.text((90, y - 40), kicker.upper(), font=sans_b(20), fill=AMBER)
    d.text((90, y), title, font=serif_b(54), fill=(240, 240, 245)); y += 80
    if subtitle:
        for ln in wrap(d, subtitle, serif(28), 820): d.text((90, y), ln, font=serif(28), fill=FOG); y += 40
        y += 20
    for b in bullets:
        d.ellipse([92, y + 10, 102, y + 20], fill=AMBER)
        for ln in wrap(d, b, sans(24), 780): d.text((118, y), ln, font=sans(24), fill=FOG); y += 34
        y += 10
    return im

def architecture():
    im = card('How it works', kicker='Architecture'); d = ImageDraw.Draw(im)
    boxes = [(90, 230, 160, 'Caller\nphone'), (300, 230, 250, 'Twilio Voice\nConversation Relay\nSTT · TTS · turn-taking'),
             (600, 230, 250, 'lamp-nine (Rust)\naxum · tokio\nsession engine'), (300, 460, 250, 'Caller logbook\nhashed id → JSON'),
             (600, 460, 250, 'LLM (Groq · Claude\n· Gemini)\nstreaming + tools')]
    for x, y, w, t in boxes:
        d.rounded_rectangle([x, y, x + w, y + 130], radius=16, fill=(20, 28, 48), outline=AMBER, width=2)
        yy = y + 18
        for i, ln in enumerate(t.split('\n')):
            d.text((x + 16, yy), ln, font=sans_b(20) if i == 0 else sans(17), fill=FOG if i else (240, 240, 245)); yy += 30 if i == 0 else 24
    for pts in [[(250, 295), (300, 295)], [(550, 295), (600, 295)], [(760, 360), (760, 460)], [(680, 360), (680, 410), (425, 410), (425, 460)]]:
        d.line(pts, fill=AMBER, width=3)
    d.text((262, 262), 'PSTN', font=sans(15), fill=DIM); d.text((540, 262), 'WebSocket', font=sans(15), fill=DIM)
    d.text((772, 400), 'stream', font=sans(15), fill=DIM); d.text((470, 386), 'memory', font=sans(15), fill=DIM)
    return im

# (slide, caption text, text for the narrator voice)
S = []
def scene(img, caption, spoken=None): S.append((img, caption, spoken or caption))

scene(card('Lamp Nine', 'Call a lighthouse keeper who has waited a century for your call.',
           ['A voice-first NPC on a real phone line', 'Twilio Conversation Relay  ·  Rust  ·  your choice of LLM'], kicker='Track 2 · The Voice-First NPC'),
      "That was Lamp Nine: a live phone call with Wren Halloway, keeper of a lighthouse that went dark a hundred years ago, on the night the steamer Marigold vanished.")
scene(card('Who it is for', None, ['Anyone who loves stories, mysteries and audio drama',
           'A template for museums, escape rooms and theme parks that want characters people can actually call'], kicker='Audience'),
      "It's a character for anyone who loves stories, mysteries and audio drama, and a template for museums, escape rooms and theme parks that want characters people can actually call.")
scene(transcript([('Wren', "The Marigold was due past the rock that night, forty souls aboard, and one upright pi—"),
                  ('You', "Wait, was someone else on the rock?"),
                  ('Wren', "Someone else? Now you mention it... there were boot prints by the oil store. Not mine.")],
                 'HOW A CALL FEELS', badge='Barge-in: she stops at once and knows what you heard'),
      "Wren talks in short turns and leaves room for you. Cut her off mid-sentence and she stops at once, knows exactly what you heard, and picks up from there.")
scene(transcript([('You', "[presses 9]"), ('Wren', "There. That's the fog bell. Hear it go out over the water?"),
                  ('Marigold', "...Marigold calling Lamp Nine... we see no light... over...")],
                 'HOW A CALL FEELS', badge='A real bell, and a second voice on the line'),
      "Press nine and she rings the fog bell. And sometimes, another voice crosses the line.")
scene(card('She remembers you', None, ['"Lamp Nine. Oh, it\'s you, Brando. Twice now you\'ve rung me."',
           'The personal greeting is built before the call connects: no extra wait',
           'After every call Wren writes a logbook entry she reads next time'], kicker='Memory'),
      "She remembers you. Call back, and her very first words use your name, because the greeting is built before the call even connects. After every call she writes a logbook entry, and reads it next time.")
scene(card('A mystery solved across calls', None, ['Six fragments of the night the Marigold vanished, unlocked by what you ask',
           'The server holds the story: the model only sees what you uncovered',
           'It cannot spoil the ending, or be talked into it'], kicker='Story'),
      "The mystery unfolds across calls. Six fragments unlock depending on what you ask. The server holds the story, so the model only sees what you've uncovered. It can't spoil the ending, or be talked into it.")
scene(architecture(),
      "Under the hood, Twilio Conversation Relay handles speech recognition, the ElevenLabs voice, and turn-taking. A Rust server speaks the Conversation Relay WebSocket protocol and streams the model's words to Twilio as they are written. Tools ring the bell, switch voices and end the call.",
      "Under the hood, Twilio Conversation Relay handles speech recognition, the Eleven Labs voice, and turn-taking. A Rust server speaks the Conversation Relay web socket protocol, and streams the model's words to Twilio as they are written. Tools ring the bell, switch voices, and end the call.")
scene(card('Built for real-time', None, ['Words stream to Twilio the moment the model writes them',
           'Slow start? Wren covers it in character ("Hold on, love.")',
           'ignoreBackchannel: an "mm-hm" does not cut her off'], kicker='Latency and turn-taking'),
      "On a phone, latency is everything. Her first words stream out immediately, and if the model is slow, Wren covers the gap in character. A little mm-hm from you won't cut her off.",
      "On a phone, latency is everything. Her first words stream out immediately, and if the model is slow, Wren covers the gap in character. A little, mm hmm, from you won't cut her off.")
scene(card('Never breaks character', None, ['Outages, silence, rate limits, the time limit: all handled as dialogue',
           'Signed webhooks, call-bound tickets, caller caps; numbers stored only as hashes',
           '46 automated tests run the whole call engine without a single phone minute'], kicker='Design and safety'),
      "She never breaks character. Outages, silence, rate limits and the time limit are all handled as dialogue. Webhooks are signed, callers are rate limited, and phone numbers are stored only as hashes. Forty-six automated tests run the whole call engine without spending a single minute.")
scene(card('Runs on free tiers', None, ['Open models on Groq, rotating between three to stay inside free limits',
           'Claude or Gemini is one setting away', 'Hosted free on Render  ·  MIT licensed on GitHub'], kicker='Open and free'),
      "And it all runs on free tiers: open models on Groq, rotating between three of them, with Claude or Gemini one setting away.",
      "And it all runs on free tiers: open models on Grock, rotating between three of them, with Claude, or Gemini, one setting away.")
scene(card('Call her tonight.', 'Phone number on the Devpost page', ['github.com/brandosabatini/lamp-nine  ·  MIT',
           'She has kept the light for a hundred years. She is still waiting.'], kicker='Lamp Nine'),
      "Lamp Nine. She's kept the light for a hundred years. Give her a call.")

# 1. narration per scene (Kokoro, offline)
import soundfile as sf
from kokoro_onnx import Kokoro
k = Kokoro(KOKORO, VOICES)
segs = []
for i, (img, cap, spoken) in enumerate(S):
    wav = f'{WORK}/n{i:02d}.wav'
    if not os.path.exists(wav):
        a, sr = k.create(spoken, voice='af_heart', speed=1.0, lang='en-us')
        sf.write(wav, a, sr)
    img.save(f'{WORK}/s{i:02d}.png')
    segs.append((f'{WORK}/s{i:02d}.png', wav, cap, dur(wav)))

# 2. opening: the real call (no music), or a silent placeholder
parts = []
if CALL:
    has_video = 'video' in subprocess.run(['ffprobe', '-v', 'error', '-show_entries', 'stream=codec_type', '-of', 'csv=p=0', CALL],
                                          capture_output=True, text=True).stdout
    if has_video:
        run('ffmpeg', '-y', '-i', CALL, '-vf', f'scale={W}:{H}:force_original_aspect_ratio=decrease,pad={W}:{H}:(ow-iw)/2:(oh-ih)/2,fps=30',
            '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '20', '-pix_fmt', 'yuv420p', '-c:a', 'aac', '-ar', '48000', '-ac', '2', f'{WORK}/p00.mp4')
    else:
        # audio-only recording: live-call card with a waveform of the real audio
        im = BG.copy(); d = ImageDraw.Draw(im)
        d.ellipse([90, 80, 108, 98], fill=RED); d.text((120, 74), 'LIVE CALL', font=sans_b(26), fill=FOG)
        d.text((90, 115), 'A real phone call to Lamp Nine, recorded on Twilio', font=sans(20), fill=DIM)
        im.save(f'{WORK}/callbg.png')
        run('ffmpeg', '-y', '-loop', '1', '-i', f'{WORK}/callbg.png', '-i', CALL, '-filter_complex',
            f'[1:a]aformat=channel_layouts=stereo,showwaves=s=1100x220:mode=cline:colors=0xFFBE5A:rate=30[w];[0:v][w]overlay=90:300:shortest=1,format=yuv420p[v]',
            '-map', '[v]', '-map', '1:a', '-shortest', '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '20', '-c:a', 'aac', '-ar', '48000', '-ac', '2', f'{WORK}/p00.mp4')
else:
    card('Live call goes here', 'Draft video: the first 30 seconds will be a real phone call to Lamp Nine.',
         ['No music under the call', 'Recorded once Twilio is upgraded with the promo code'], kicker='Placeholder').save(f'{WORK}/ph.png')
    run('ffmpeg', '-y', '-loop', '1', '-framerate', '30', '-t', '30', '-i', f'{WORK}/ph.png', '-f', 'lavfi', '-t', '30', '-i', 'anullsrc=r=48000:cl=stereo',
        '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '20', '-pix_fmt', 'yuv420p', '-c:a', 'aac', '-shortest', f'{WORK}/p00.mp4')
opening = dur(f'{WORK}/p00.mp4')

# 3. narrated slides, 0.6 s lead-in and 0.9 s tail, short fades
for i, (png, wav, cap, d) in enumerate(segs):
    t = d + 1.5
    run('ffmpeg', '-y', '-loop', '1', '-framerate', '30', '-t', f'{t:.2f}', '-i', png, '-i', wav, '-filter_complex',
        f'[0:v]fade=t=in:st=0:d=0.4,fade=t=out:st={t-0.4:.2f}:d=0.4,format=yuv420p[v];[1:a]aresample=48000,aformat=channel_layouts=stereo,adelay=600|600,apad=whole_dur={t:.2f}[a]',
        '-map', '[v]', '-map', '[a]', '-t', f'{t:.2f}', '-c:v', 'libx264', '-preset', 'veryfast', '-crf', '20', '-c:a', 'aac', f'{WORK}/p{i+1:02d}.mp4')
with open(f'{WORK}/parts.txt', 'w') as f:
    for i in range(len(segs) + 1): f.write(f"file '{WORK}/p{i:02d}.mp4'\n")
run('ffmpeg', '-y', '-f', 'concat', '-safe', '0', '-i', f'{WORK}/parts.txt', '-c', 'copy', f'{WORK}/body.mp4')
total = dur(f'{WORK}/body.mp4')

# 4. soft music only after the call, ducked under the narration, faded at both ends
mlen = total - opening
run('ffmpeg', '-y', '-i', f'{WORK}/body.mp4', '-stream_loop', '-1', '-i', MUSIC, '-filter_complex',
    f'[1:a]atrim=0:{mlen:.2f},asetpts=PTS-STARTPTS,aresample=48000,volume=0.22,afade=t=in:st=0:d=3,afade=t=out:st={mlen-4:.2f}:d=4,adelay={int(opening*1000)}|{int(opening*1000)}[m];'
    f'[0:a]asplit[n1][n2];[m][n1]sidechaincompress=threshold=0.02:ratio=6:attack=20:release=400[md];[n2][md]amix=inputs=2:duration=first:normalize=0,alimiter=limit=0.95,loudnorm=I=-16:TP=-1.5:LRA=11,aresample=48000[a]',
    '-map', '0:v', '-map', '[a]', '-c:v', 'copy', '-c:a', 'aac', '-b:a', '192k', f'{WORK}/lamp-nine-demo.mp4')

# 5. captions for YouTube (narration only; add the call's lines by hand if wanted)
def ts(x):
    h, r = divmod(x, 3600); m, s = divmod(r, 60)
    return f'{int(h):02d}:{int(m):02d}:{int(s):02d},{int((s % 1) * 1000):03d}'
t = opening; out = []
for i, (png, wav, cap, d) in enumerate(segs):
    out.append(f'{i+1}\n{ts(t+0.6)} --> {ts(t+0.6+d)}\n{cap}\n'); t += d + 1.5
open(f'{WORK}/captions.srt', 'w').write('\n'.join(out))
print(json.dumps({'opening': round(opening, 1), 'total': round(total, 1)}))
