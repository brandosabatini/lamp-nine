//! Tiny dependency-free audio synthesis helpers (16-bit PCM WAV), used to
//! generate the fog bell and the demo video's original soundtrack.

use std::io::Write;

pub fn write_wav<W: Write>(
    mut w: W,
    sample_rate: u32,
    channels: u16,
    samples: &[f32],
) -> std::io::Result<()> {
    let data_len = (samples.len() * 2) as u32;
    w.write_all(b"RIFF")?;
    w.write_all(&(36 + data_len).to_le_bytes())?;
    w.write_all(b"WAVEfmt ")?;
    w.write_all(&16u32.to_le_bytes())?;
    w.write_all(&1u16.to_le_bytes())?; // PCM
    w.write_all(&channels.to_le_bytes())?;
    w.write_all(&sample_rate.to_le_bytes())?;
    w.write_all(&(sample_rate * channels as u32 * 2).to_le_bytes())?;
    w.write_all(&(channels * 2).to_le_bytes())?;
    w.write_all(&16u16.to_le_bytes())?;
    w.write_all(b"data")?;
    w.write_all(&data_len.to_le_bytes())?;
    let mut buf = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        buf.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    w.write_all(&buf)
}

/// A struck bell: inharmonic partials with exponential decay (8 kHz mono, phone quality).
pub fn fog_bell(sample_rate: u32, seconds: f32) -> Vec<f32> {
    let n = (sample_rate as f32 * seconds) as usize;
    // Partial ratios of a church-style bell (hum, prime, tierce, quint, nominal...).
    let partials: [(f32, f32, f32); 6] = [
        (0.5, 0.35, 0.9),
        (1.0, 0.6, 1.6),
        (1.19, 0.3, 2.2),
        (1.5, 0.25, 2.6),
        (2.0, 0.3, 3.2),
        (2.74, 0.15, 4.5),
    ];
    let base = 330.0f32;
    let mut out = vec![0f32; n];
    for strike in [0.0f32, 1.6] {
        let start = (strike * sample_rate as f32) as usize;
        for (i, s) in out.iter_mut().enumerate().skip(start) {
            let t = (i - start) as f32 / sample_rate as f32;
            let mut v = 0.0;
            for (ratio, amp, decay) in partials {
                v += amp
                    * (2.0 * std::f32::consts::PI * base * ratio * t).sin()
                    * (-decay * t).exp();
            }
            let attack = (t / 0.004).min(1.0);
            *s += 0.45 * v * attack;
        }
    }
    let peak = out.iter().fold(0f32, |m, s| m.max(s.abs())).max(1e-6);
    out.iter().map(|s| s / peak * 0.8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wav_header_is_valid() {
        let samples = fog_bell(8000, 0.5);
        let mut bytes = Vec::new();
        write_wav(&mut bytes, 8000, 1, &samples).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(bytes.len(), 44 + samples.len() * 2);
        assert!(samples.iter().all(|s| s.abs() <= 1.0));
    }
}
