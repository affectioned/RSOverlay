//! Short synthesised cues for the mic mute: a soft two-note chime, falling
//! when the mic mutes and rising when it opens. Generated at start-up (no
//! asset files), at the same quiet level and gentle attack as the alert
//! sounds, played through the same one-voice winmm player
//! ([`crate::alerts::play`]) at the alert volume.

use crate::typing::{scale_pcm16, wav_pcm16_mono};

const RATE: u32 = 44_100;
/// Each note lasts this long (seconds).
const NOTE_S: f32 = 0.11;
/// Lower and higher note (Hz): a fourth apart.
const LOW: f32 = 440.0;
const HIGH: f32 = 587.33;
/// Peak level before the user's volume (-10 dBFS).
const PEAK: f32 = 0.32;

fn note(out: &mut Vec<i16>, freq: f32) {
    let n = (NOTE_S * RATE as f32) as usize;
    let attack = (0.015 * RATE as f32) as usize;
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        // Swell in over 15 ms (no click), then a bell-ish decay that is
        // ~0 by the end of the note.
        let env = if i < attack { i as f32 / attack as f32 } else { (-(t - 0.015) * 22.0).exp() };
        let fade = ((n - i) as f32 / (0.01 * RATE as f32)).min(1.0);
        // A pure tone plus a quiet octave: soft, not shrill.
        let x = (2.0 * std::f32::consts::PI * freq * t).sin() + 0.18 * (4.0 * std::f32::consts::PI * freq * t).sin();
        out.push((x / 1.18 * env * fade * PEAK * i16::MAX as f32) as i16);
    }
}

/// The cue as a WAV at `volume` (0..1). Muting falls, unmuting rises.
pub fn mic_cue(muted: bool, volume: f32) -> Vec<u8> {
    let mut s = Vec::new();
    let (a, b) = if muted { (HIGH, LOW) } else { (LOW, HIGH) };
    note(&mut s, a);
    note(&mut s, b);
    scale_pcm16(&wav_pcm16_mono(&s, RATE), volume).unwrap_or_default()
}

/// Play the cue (cuts off whatever sound is playing); silent at volume 0.
pub fn play_mic_cue(muted: bool, volume: f32) {
    if volume > 0.0 {
        crate::alerts::play(mic_cue(muted, volume));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(w: &[u8]) -> Vec<f64> {
        w[44..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c) as f64 / 32768.0).collect()
    }

    #[test]
    fn mute_and_unmute_sound_different_and_scale_with_volume() {
        let (m, u) = (mic_cue(true, 1.0), mic_cue(false, 1.0));
        assert_eq!(&m[..4], b"RIFF");
        assert_ne!(m, u);
        assert_eq!(m.len(), u.len());
        let peak = |w: &[u8]| samples(w).iter().fold(0.0_f64, |a, v| a.max(v.abs()));
        assert!(peak(&mic_cue(true, 0.5)) < peak(&m) * 0.6);
        assert_eq!(peak(&mic_cue(true, 0.0)), 0.0);
    }

    /// Same bar as the alert sounds: soft, quiet, short, no click.
    #[test]
    fn cues_are_soft() {
        for muted in [true, false] {
            let x = samples(&mic_cue(muted, 1.0));
            let e: f64 = x.iter().map(|v| v * v).sum::<f64>().max(1e-12);
            let d: f64 = x.windows(2).map(|p| (p[1] - p[0]).powi(2)).sum();
            assert!(d / e < 0.05, "not shrill ({:.3})", d / e);
            let peak = x.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
            assert!(peak <= 0.34, "quiet ({:.1} dBFS)", 20.0 * peak.log10());
            assert!(x[0].abs() < 0.001 && x[x.len() - 1].abs() < 0.01, "no click at either end");
            let secs = x.len() as f64 / RATE as f64;
            assert!((0.15..0.5).contains(&secs), "{secs} s");
        }
    }

    /// The falling cue starts on the higher note: more zero crossings in
    /// the first note than the last, and the reverse for the rising one.
    #[test]
    fn muting_falls_and_unmuting_rises() {
        let crossings = |s: &[f64]| s.windows(2).filter(|p| p[0].signum() != p[1].signum()).count();
        let half = |muted: bool| {
            let x = samples(&mic_cue(muted, 1.0));
            let h = x.len() / 2;
            (crossings(&x[..h]), crossings(&x[h..]))
        };
        let (a, b) = half(true);
        assert!(a > b, "muting falls ({a} vs {b})");
        let (a, b) = half(false);
        assert!(a < b, "unmuting rises ({a} vs {b})");
    }
}
