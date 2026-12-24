//! Echo suppression, with the cases Hex tests it on (anomalyco/hex@e8cbeb9,
//! `src/meeting/transcript.rs` and `src/meeting/echo.rs` tests; see
//! `THIRD_PARTY_NOTICES.md`).

use attune_core::echo::{EchoEnvelope, Signal, TranscriptEntry, suppress_echo};
use attune_core::engine::AudioKind;

const RATE: u32 = 16_000;

fn entry(source: AudioKind, start_ms: u64, end_ms: u64, text: &str) -> TranscriptEntry {
    TranscriptEntry {
        source,
        start_ms,
        end_ms,
        text: text.into(),
    }
}

/// Deterministic pseudo-speech: noise shaped by syllable-like bursts whose
/// rhythm depends on `seed` (Hex's `echo::tests::speech`).
fn speech(seconds: f32, seed: u32) -> Vec<f32> {
    let mut state = seed.wrapping_mul(2_654_435_761).max(1);
    let mut noise = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state as f32 / u32::MAX as f32) * 2.0 - 1.0
    };
    let samples = (seconds * RATE as f32) as usize;
    let syllable = 0.11 + (seed % 7) as f32 * 0.013;
    (0..samples)
        .map(|index| {
            let time = index as f32 / RATE as f32;
            let phase = (time / syllable).fract();
            let word = ((time / (syllable * (3.0 + (seed % 3) as f32))).floor() as u32 + seed) % 4;
            let envelope = if word == 0 {
                0.02
            } else {
                (phase * std::f32::consts::PI).sin()
            };
            noise() * 0.2 * envelope
        })
        .collect()
}

/// The microphone hears the system audio `delay_ms` later, attenuated, over
/// a little room noise.
fn bleed(system: &[f32], delay_ms: usize, gain: f32) -> Vec<f32> {
    let delay = delay_ms * RATE as usize / 1_000;
    let mut state: u32 = 3_u32.wrapping_mul(747_796_405).max(1);
    let mut microphone: Vec<f32> = (0..system.len())
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            ((state as f32 / u32::MAX as f32) * 2.0 - 1.0) * 0.001
        })
        .collect();
    for (index, sample) in system.iter().enumerate() {
        if let Some(target) = microphone.get_mut(index + delay) {
            *target += sample * gain;
        }
    }
    microphone
}

fn envelope(system: &[f32], microphone: &[f32]) -> EchoEnvelope {
    let mut envelope = EchoEnvelope::default();
    for (source, samples) in [
        (AudioKind::System, system),
        (AudioKind::Microphone, microphone),
    ] {
        for (index, packet) in samples.chunks(160).enumerate() {
            envelope.push(source, index as u64 * 10, packet, RATE);
        }
    }
    envelope
}

fn texts(kept: &[TranscriptEntry]) -> Vec<&str> {
    kept.iter().map(|entry| entry.text.as_str()).collect()
}

#[test]
fn speaker_echo_of_remote_speech_is_dropped() {
    let entries = vec![
        entry(
            AudioKind::System,
            10_000,
            12_400,
            "Does it have AISDK support?",
        ),
        entry(
            AudioKind::Microphone,
            10_300,
            12_900,
            "Does it have AICK support?",
        ),
        entry(
            AudioKind::Microphone,
            13_100,
            15_000,
            "Yes, since version two.",
        ),
    ];
    let (kept, dropped) = suppress_echo(entries, |_, _| None);
    assert_eq!(dropped, 1);
    assert_eq!(
        texts(&kept),
        ["Does it have AISDK support?", "Yes, since version two."]
    );
}

#[test]
fn the_signal_overrides_word_matching_both_ways() {
    let entries = vec![
        entry(
            AudioKind::System,
            1_000,
            3_000,
            "We could make twenty games.",
        ),
        entry(AudioKind::Microphone, 1_100, 3_000, "We can make plenty."),
        entry(AudioKind::System, 10_000, 11_000, "Yeah, totally."),
        entry(AudioKind::Microphone, 10_050, 11_000, "Yeah, totally."),
    ];
    let (kept, dropped) = suppress_echo(entries, |start, _| {
        Some(if start < 5_000 {
            Signal::Bleed
        } else {
            Signal::Local
        })
    });
    assert_eq!(dropped, 1);
    assert_eq!(
        texts(&kept),
        [
            "We could make twenty games.",
            "Yeah, totally.",
            "Yeah, totally."
        ]
    );
}

#[test]
fn synthetic_speaker_bleed_is_dropped_and_double_talk_kept() {
    let system = speech(12.0, 11);
    let mut microphone = bleed(&system, 80, 0.1);
    for (offset, sample) in speech(3.0, 29).iter().enumerate() {
        microphone[7 * RATE as usize + offset] += sample * 0.9;
    }
    let envelope = envelope(&system, &microphone);
    assert_eq!(envelope.assess(1_100, 4_000), Some(Signal::Bleed));
    assert_eq!(envelope.assess(7_000, 10_000), Some(Signal::Local));
    let entries = vec![
        entry(AudioKind::System, 1_000, 4_000, "Ship the beta on Friday."),
        entry(
            AudioKind::Microphone,
            1_100,
            4_000,
            "Shipped a better Friday.",
        ),
        entry(AudioKind::System, 7_000, 10_000, "Then we tell everyone."),
        entry(AudioKind::Microphone, 7_000, 10_000, "Wait, which beta?"),
    ];
    let (kept, dropped) = suppress_echo(entries, |start, end| envelope.assess(start, end));
    assert_eq!(dropped, 1);
    assert!(texts(&kept).contains(&"Wait, which beta?"));
    assert!(!texts(&kept).contains(&"Shipped a better Friday."));
}
