//! Generates every audio asset from code, so nothing in the project carries
//! third-party copyright:
//!
//! * `assets/fog-bell.wav`   the bell the Keeper rings on calls (8 kHz, phone quality)
//! * `media/soundtrack.wav`  an original ambient piece for the demo video (44.1 kHz stereo)
//!
//! Run: `cargo run --release --example make_assets`

use lamp_nine::wav::{fog_bell, write_wav};
use std::{f32::consts::PI, fs::File, io::BufWriter};

const SR: u32 = 44_100;

/// Deterministic xorshift noise (no rand crate, reproducible output).
struct Noise(u64);
impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    }
}

fn midi_hz(m: f32) -> f32 {
    440.0 * 2f32.powf((m - 69.0) / 12.0)
}

fn soundtrack(seconds: f32) -> Vec<f32> {
    let n = (seconds * SR as f32) as usize;
    let mut left = vec![0f32; n];
    let mut right = vec![0f32; n];
    let beat = 60.0 / 72.0;
    let chord_len = beat * 8.0;
    // D minor: i - VI - III - VII  (Dm, Bb, F, C), MIDI note numbers.
    let chords: [[f32; 4]; 4] = [
        [50.0, 57.0, 62.0, 65.0],
        [46.0, 53.0, 58.0, 62.0],
        [53.0, 60.0, 65.0, 69.0],
        [48.0, 55.0, 60.0, 64.0],
    ];
    // Arpeggio pattern over chord tones (index into chord, +12 for octave up).
    let pattern: [(usize, f32); 8] = [
        (0, 12.0),
        (2, 12.0),
        (3, 12.0),
        (2, 12.0),
        (1, 24.0),
        (3, 12.0),
        (2, 12.0),
        (1, 12.0),
    ];

    // Pad + bass: detuned sines through a soft lowpass, chord crossfades.
    let mut lp_l = 0f32;
    let mut lp_r = 0f32;
    for i in 0..n {
        let t = i as f32 / SR as f32;
        let ci = ((t / chord_len) as usize) % chords.len();
        let local = (t % chord_len) / chord_len;
        let env = (local * 6.0).min(1.0) * ((1.0 - local) * 6.0).min(1.0) * 0.8 + 0.2;
        let mut pl = 0f32;
        let mut pr = 0f32;
        for (k, m) in chords[ci].iter().enumerate() {
            let f = midi_hz(*m + 12.0);
            pl += (2.0 * PI * f * 0.998 * t + k as f32).sin();
            pr += (2.0 * PI * f * 1.002 * t + k as f32 * 2.0).sin();
        }
        let bass = (2.0 * PI * midi_hz(chords[ci][0] - 12.0) * t).sin() * 0.5;
        let a = 0.02;
        lp_l += a * (pl * 0.12 * env - lp_l);
        lp_r += a * (pr * 0.12 * env - lp_r);
        left[i] += lp_l * 2.2 + bass * 0.18 * env;
        right[i] += lp_r * 2.2 + bass * 0.18 * env;
    }

    // Plucked arpeggio (music box / harp-like), starts after the intro.
    let step = beat / 2.0;
    let mut s = 0usize;
    loop {
        let start_t = 4.0 * beat + s as f32 * step;
        if start_t >= seconds - 6.0 {
            break;
        }
        let ci = ((start_t / chord_len) as usize) % chords.len();
        let (idx, oct) = pattern[s % pattern.len()];
        let f = midi_hz(chords[ci][idx] + oct);
        let start = (start_t * SR as f32) as usize;
        let len = (2.5 * SR as f32) as usize;
        let pan = if s.is_multiple_of(2) { 0.35 } else { 0.65 };
        let vel = if s.is_multiple_of(4) { 0.16 } else { 0.11 };
        for j in 0..len.min(n - start) {
            let t = j as f32 / SR as f32;
            let env = (-3.2 * t).exp() * (t / 0.003).min(1.0);
            let v = ((2.0 * PI * f * t).sin()
                + 0.3 * (4.0 * PI * f * t).sin()
                + 0.08 * (6.0 * PI * f * t).sin())
                * env
                * vel;
            left[start + j] += v * (1.0 - pan);
            right[start + j] += v * pan;
        }
        s += 1;
    }

    // Sea: lowpassed noise with slow swells.
    let mut noise = Noise(0x9E37_79B9_7F4A_7C15);
    let (mut sl, mut sr) = (0f32, 0f32);
    for i in 0..n {
        let t = i as f32 / SR as f32;
        let swell = 0.5 + 0.5 * (2.0 * PI * t / 9.0).sin();
        sl += 0.01 * (noise.next() - sl);
        sr += 0.01 * (noise.next() - sr);
        left[i] += sl * 0.9 * swell;
        right[i] += sr * 0.9 * (1.0 - 0.3 * swell);
    }

    // Fades + normalise, interleave.
    let peak = left
        .iter()
        .chain(right.iter())
        .fold(0f32, |m, s| m.max(s.abs()))
        .max(1e-6);
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        let t = i as f32 / SR as f32;
        let fade = (t / 3.0).min(1.0) * ((seconds - t) / 5.0).clamp(0.0, 1.0);
        out.push(left[i] / peak * 0.7 * fade);
        out.push(right[i] / peak * 0.7 * fade);
    }
    out
}

fn main() -> std::io::Result<()> {
    std::fs::create_dir_all("assets")?;
    std::fs::create_dir_all("media")?;
    write_wav(
        BufWriter::new(File::create("assets/fog-bell.wav")?),
        8000,
        1,
        &fog_bell(8000, 4.0),
    )?;
    println!("wrote assets/fog-bell.wav");
    let secs: f32 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(170.0);
    write_wav(
        BufWriter::new(File::create("media/soundtrack.wav")?),
        SR,
        2,
        &soundtrack(secs),
    )?;
    println!("wrote media/soundtrack.wav ({secs}s)");
    Ok(())
}
