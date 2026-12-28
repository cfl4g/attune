//! Private personal delivery analytics and zero-GPU live coaching signals
//! for the local user ("You") on calls and meetings.
//!
//! Pure Rust over [`Passage`]s: never exported and requires no model calls.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::time::StreamTime;
use crate::transcript::{Passage, SpeakerId};

/// Continuous speaking streak (seconds) before a monologue cue fires.
pub const MONOLOGUE_MIN_SECS: f64 = 120.0;
/// Rolling pace window (seconds) and minimum spoken seconds inside it.
const PACE_WINDOW_SECS: f64 = 30.0;
const PACE_MIN_SPOKEN_SECS: f64 = 15.0;
/// Words-per-minute threshold above which the live pace cue fires.
pub const FAST_PACE_WPM: u32 = 185;
/// Filler-word spike window (seconds) and minimum count inside it.
const FILLER_WINDOW_SECS: f64 = 60.0;
pub const FILLER_SPIKE_COUNT: u32 = 5;
/// Overlap spike window (seconds) and minimum count inside it.
const OVERLAP_WINDOW_SECS: f64 = 60.0;
pub const OVERLAP_SPIKE_COUNT: u32 = 2;
/// Minimum speech by "You" (seconds) before showing a post-meeting scorecard.
const SCORECARD_MIN_SECS: f64 = 10.0;
/// Maximum character length for the optional local user's name.
pub const MAX_USER_NAME: usize = 60;

const SINGLE_FILLERS: &[&str] = &[
    "um",
    "uh",
    "uhm",
    "erm",
    "er",
    "ah",
    "hmm",
    "basically",
    "literally",
    "actually",
    "øh",
    "øhm",
    "altså",
    "liksom",
];

const PHRASE_FILLERS: &[&str] = &["you know", "sort of", "kind of", "i mean"];

/// One kind of live personal coaching cue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CueKind {
    UnansweredAsk,
    Monologue,
    Overlaps,
    Pace,
    Fillers,
    DatelessCommitment,
    StressSpike,
}

/// User-configurable thresholds and per-cue toggles for Labs › Live You coach.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoachConfig {
    pub monologue: bool,
    pub pace: bool,
    pub fillers: bool,
    pub overlaps: bool,
    pub unanswered_ask: bool,
    pub dateless_commitment: bool,
    /// Heart-rate elevation cue when Labs › Biometrics is connected.
    pub stress_spike: bool,
    /// Words-per-minute threshold above which the live pace cue fires.
    pub pace_wpm: u32,
    /// Continuous speaking minutes before the monologue cue fires.
    pub monologue_mins: u32,
    /// Cooldown minutes between repeated cues of the same kind.
    pub cooldown_mins: u32,
    /// Whether live coaching cues also appear in the floating mini-window.
    pub mini_window: bool,
    /// Whether coaching also runs in room (mic-only) mode when a speaker is
    /// named "You" (disabled by default; calls always use your mic track).
    pub room_mode: bool,
    /// Optional name of the local user ("You"), synced from top-level settings
    /// so live coach requests can recognize questions addressed by name.
    #[serde(skip)]
    pub user_name: Option<String>,
}

impl Default for CoachConfig {
    fn default() -> Self {
        CoachConfig {
            monologue: true,
            pace: true,
            fillers: true,
            overlaps: true,
            unanswered_ask: true,
            dateless_commitment: true,
            stress_spike: true,
            pace_wpm: FAST_PACE_WPM,
            monologue_mins: 2,
            cooldown_mins: 3,
            mini_window: true,
            room_mode: false,
            user_name: None,
        }
    }
}

/// Normalizes an optional user name: trims whitespace, collapses runs of
/// whitespace (including newlines) into single spaces, caps at
/// [`MAX_USER_NAME`] characters, and treats blank as `None`.
pub fn normalize_user_name(raw: &str) -> Option<String> {
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let capped = single_line
        .chars()
        .take(MAX_USER_NAME)
        .collect::<String>()
        .trim()
        .to_string();
    (!capped.is_empty()).then_some(capped)
}

/// A single glanceable live cue for "You".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoachCue {
    pub kind: CueKind,
    /// Short peripheral label (2-5 words).
    pub label: String,
    /// Hover tooltip with brief context.
    pub detail: String,
    pub at: StreamTime,
}

/// Private post-meeting delivery metrics for "You" (never exported).
#[derive(Clone, Debug, PartialEq)]
pub struct PersonalScorecard {
    pub talk_seconds: f64,
    pub talk_share: f64,
    pub avg_wpm: u32,
    pub peak_wpm: u32,
    pub filler_count: u32,
    pub top_fillers: Vec<(String, u32)>,
    pub overlaps: u32,
    pub questions: u32,
    pub commitments: u32,
}

/// Finds which speaker represents the local user: `SpeakerId::YOU` on calls
/// (when present in `passages`), or any speaker explicitly named `"You"`.
pub fn detect_you(
    speaker_names: &BTreeMap<SpeakerId, String>,
    passages: &[Passage],
) -> Option<SpeakerId> {
    detect_you_for(speaker_names, passages, true)
}

/// Like [`detect_you`], but only matches a diarized speaker named `"You"` when
/// `allow_room_mode` is true (calls with a dedicated `SpeakerId::YOU` track
/// always match).
pub fn detect_you_for(
    speaker_names: &BTreeMap<SpeakerId, String>,
    passages: &[Passage],
    allow_room_mode: bool,
) -> Option<SpeakerId> {
    if passages.iter().any(|p| p.speaker == Some(SpeakerId::YOU)) {
        return Some(SpeakerId::YOU);
    }
    if !allow_room_mode {
        return None;
    }
    speaker_names
        .iter()
        .find(|(_, name)| name.trim().eq_ignore_ascii_case("you"))
        .map(|(&id, _)| id)
        .filter(|&id| passages.iter().any(|p| p.speaker == Some(id)))
}

/// Counts filler words/phrases in `text`, returning `(total, per_filler_counts)`.
pub fn count_fillers(text: &str) -> (u32, HashMap<String, u32>) {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect();
    let mut counts: HashMap<String, u32> = HashMap::new();
    let mut total = 0u32;
    let mut i = 0;
    while i < words.len() {
        if i + 1 < words.len() {
            let pair = format!("{} {}", words[i], words[i + 1]);
            if PHRASE_FILLERS.contains(&pair.as_str()) {
                *counts.entry(pair).or_default() += 1;
                total += 1;
                i += 2;
                continue;
            }
        }
        let w = words[i].as_str();
        if SINGLE_FILLERS.contains(&w) {
            *counts.entry(w.to_string()).or_default() += 1;
            total += 1;
        }
        i += 1;
    }
    (total, counts)
}

/// Counts how many passages by `you` started while another speaker's passage
/// was still active (within `since..=now` if `since` is given).
fn count_overlaps(passages: &[Passage], you: SpeakerId, since: Option<StreamTime>) -> u32 {
    let mut count = 0u32;
    for (idx, p) in passages.iter().enumerate() {
        if p.speaker != Some(you) {
            continue;
        }
        if let Some(floor) = since
            && p.start < floor
        {
            continue;
        }
        let overlapped = passages[..idx].iter().rev().take(8).any(|prev| {
            prev.speaker.is_some_and(|s| s != you)
                && prev.start < p.start
                && p.start < prev.end
                && prev.end.since(p.start) >= Duration::from_millis(250)
        });
        if overlapped {
            count += 1;
        }
    }
    count
}

/// Returns true when 3+ speaker turns alternated in the last 10 seconds
/// (high conversational tempo — used for adaptive throttling of low-priority cues).
pub fn is_high_crosstalk(passages: &[Passage], now: StreamTime) -> bool {
    let floor = StreamTime::from_secs_f64((now.as_secs_f64() - 10.0).max(0.0));
    let mut switches = 0usize;
    let mut last: Option<SpeakerId> = None;
    for p in passages.iter().rev() {
        if p.end < floor {
            break;
        }
        if let Some(s) = p.speaker {
            if last.is_some_and(|prev| prev != s) {
                switches += 1;
            }
            last = Some(s);
        }
    }
    switches >= 4
}

/// Computes pure-Rust live coaching cues for `you` at `now` with default config.
pub fn live_cues(passages: &[Passage], you: SpeakerId, now: StreamTime) -> Vec<CoachCue> {
    live_cues_with(passages, you, now, &CoachConfig::default())
}

/// Computes pure-Rust live coaching cues for `you` at `now`, respecting `config`.
pub fn live_cues_with(
    passages: &[Passage],
    you: SpeakerId,
    now: StreamTime,
    config: &CoachConfig,
) -> Vec<CoachCue> {
    let mut cues = Vec::new();
    let now_s = now.as_secs_f64();

    // 1. Monologue streak (only while `you` is the latest speaker).
    if config.monologue
        && let Some(last) = passages.last()
        && last.speaker == Some(you)
    {
        let mut streak_start = last.start;
        for p in passages.iter().rev().skip(1) {
            if p.speaker == Some(you) {
                streak_start = p.start;
            } else {
                break;
            }
        }
        let min_secs = (config.monologue_mins.max(1) as f64) * 60.0;
        let streak_secs = (last.end.as_secs_f64() - streak_start.as_secs_f64()).max(0.0);
        if streak_secs >= min_secs {
            let mins = (streak_secs / 60.0).floor() as u32;
            cues.push(CoachCue {
                kind: CueKind::Monologue,
                label: format!("{mins}m straight — check in?"),
                detail: format!(
                    "You have been speaking continuously for {mins} min. Pause to invite others in."
                ),
                at: now,
            });
        }
    }

    // 2. Overlap spike in the last 60 s.
    if config.overlaps {
        let overlap_floor = StreamTime::from_secs_f64((now_s - OVERLAP_WINDOW_SECS).max(0.0));
        let overlaps = count_overlaps(passages, you, Some(overlap_floor));
        if overlaps >= OVERLAP_SPIKE_COUNT {
            cues.push(CoachCue {
                kind: CueKind::Overlaps,
                label: format!("{overlaps} overlaps in 1m"),
                detail: "You jumped in while another speaker was still finishing.".into(),
                at: now,
            });
        }
    }

    // Adaptive throttling: suppress lower-priority delivery cues during fast crosstalk.
    if is_high_crosstalk(passages, now) {
        return cues;
    }

    // 3. Fast pace over the last 30 s of `you`'s speech (prorating any passage
    //    that straddles the window start).
    if config.pace {
        let pace_floor = StreamTime::from_secs_f64((now_s - PACE_WINDOW_SECS).max(0.0));
        let mut spoken_secs = 0.0;
        let mut words = 0.0;
        for p in passages.iter().rev() {
            if p.end < pace_floor {
                break;
            }
            if p.speaker == Some(you) {
                let full = p.end.since(p.start).as_secs_f64();
                if full > 0.0 {
                    let clipped_start = p.start.max(pace_floor);
                    let in_window = p.end.since(clipped_start).as_secs_f64();
                    let frac = (in_window / full).clamp(0.0, 1.0);
                    spoken_secs += in_window;
                    words += p.text().split_whitespace().count() as f64 * frac;
                }
            }
        }
        if spoken_secs >= PACE_MIN_SPOKEN_SECS {
            let wpm = ((words / spoken_secs) * 60.0).round() as u32;
            if wpm > config.pace_wpm {
                cues.push(CoachCue {
                    kind: CueKind::Pace,
                    label: format!("Fast · {wpm} wpm"),
                    detail: format!(
                        "Your last 30 s averaged {wpm} words/min (target ~140–170 wpm)."
                    ),
                    at: now,
                });
            }
        }
    }

    // 4. Filler spike in the last 60 s.
    if config.fillers {
        let filler_floor = StreamTime::from_secs_f64((now_s - FILLER_WINDOW_SECS).max(0.0));
        let mut filler_total = 0u32;
        let mut filler_counts: HashMap<String, u32> = HashMap::new();
        for p in passages.iter().rev() {
            if p.end < filler_floor {
                break;
            }
            if p.speaker == Some(you) {
                let (n, map) = count_fillers(&p.text());
                filler_total += n;
                for (k, v) in map {
                    *filler_counts.entry(k).or_default() += v;
                }
            }
        }
        if filler_total >= FILLER_SPIKE_COUNT {
            let top = filler_counts
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)))
                .map(|(w, _)| format!(" (mostly \"{w}\")"))
                .unwrap_or_default();
            cues.push(CoachCue {
                kind: CueKind::Fillers,
                label: format!("Fillers · {filler_total}/min"),
                detail: format!("{filler_total} filler words in the last minute{top}."),
                at: now,
            });
        }
    }

    cues
}

/// Computes the private post-meeting personal scorecard for `you`.
pub fn scorecard(
    passages: &[Passage],
    you: SpeakerId,
    commitments: u32,
) -> Option<PersonalScorecard> {
    let mut total_secs = 0.0;
    let mut you_secs = 0.0;
    let mut you_words = 0usize;
    let mut peak_wpm = 0u32;
    let mut filler_count = 0u32;
    let mut filler_map: HashMap<String, u32> = HashMap::new();
    let mut questions = 0u32;

    for p in passages {
        let Some(speaker) = p.speaker else {
            continue;
        };
        let dur = p.end.since(p.start).as_secs_f64();
        total_secs += dur;
        if speaker != you {
            continue;
        }
        you_secs += dur;
        let text = p.text();
        let wc = text.split_whitespace().count();
        you_words += wc;
        if dur >= 4.0 && wc >= 8 {
            let wpm = ((wc as f64 / dur) * 60.0).round() as u32;
            peak_wpm = peak_wpm.max(wpm);
        }
        let (n, map) = count_fillers(&text);
        filler_count += n;
        for (k, v) in map {
            *filler_map.entry(k).or_default() += v;
        }
        if text.contains('?') {
            questions += 1;
        }
    }

    if you_secs < SCORECARD_MIN_SECS {
        return None;
    }
    let avg_wpm = ((you_words as f64 / you_secs) * 60.0).round() as u32;
    let peak_wpm = peak_wpm.max(avg_wpm);
    let talk_share = if total_secs > 0.0 {
        (you_secs / total_secs).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut top_fillers: Vec<(String, u32)> = filler_map.into_iter().collect();
    top_fillers.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    top_fillers.truncate(2);

    Some(PersonalScorecard {
        talk_seconds: you_secs,
        talk_share,
        avg_wpm,
        peak_wpm,
        filler_count,
        top_fillers,
        overlaps: count_overlaps(passages, you, None),
        questions,
        commitments,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{PassageId, TurnId};

    fn passage(id: u64, speaker: SpeakerId, start: f64, end: f64, text: &str) -> Passage {
        Passage {
            id: PassageId(TurnId(id)),
            speaker: Some(speaker),
            start: StreamTime::from_secs_f64(start),
            end: StreamTime::from_secs_f64(end),
            turns: Vec::new(),
            final_text: text.into(),
            draft_text: String::new(),
        }
    }

    #[test]
    fn scorecard_measures_pace_fillers_overlaps_and_questions() {
        let other = SpeakerId(0);
        let you = SpeakerId::YOU;
        let passages = vec![
            passage(1, other, 0.0, 10.0, "Can you walk us through the rollout?"),
            passage(
                2,
                you,
                9.5, // overlaps other by 0.5 s
                29.5,
                "Um sure, so basically I mean we are ready for Friday, right? Um does that work?",
            ),
        ];
        let card = scorecard(&passages, you, 2).unwrap();
        assert!((card.talk_seconds - 20.0).abs() < 1e-6);
        assert_eq!(card.overlaps, 1);
        assert_eq!(card.questions, 1);
        assert_eq!(card.commitments, 2);
        assert_eq!(card.filler_count, 4); // um x2, basically, i mean
        assert_eq!(card.top_fillers[0], ("um".to_string(), 2));
    }

    #[test]
    fn live_cues_detect_monologue_and_fast_pace() {
        let you = SpeakerId::YOU;
        let fast_words = vec!["word"; 100].join(" ");
        let passages = vec![
            passage(1, you, 0.0, 100.0, "Opening remarks on the roadmap."),
            passage(2, you, 100.0, 130.0, &fast_words), // 100 words in 30s = 200 wpm, 130s streak
        ];
        let cues = live_cues(&passages, you, StreamTime::from_secs_f64(130.0));
        assert!(cues.iter().any(|c| c.kind == CueKind::Monologue));
        assert!(cues.iter().any(|c| c.kind == CueKind::Pace));
    }

    #[test]
    fn normalize_user_name_trims_collapses_lines_caps_and_treats_blank_as_none() {
        assert_eq!(normalize_user_name(""), None);
        assert_eq!(normalize_user_name("   \n\t  "), None);
        assert_eq!(normalize_user_name("  Anna  "), Some("Anna".into()));
        assert_eq!(
            normalize_user_name("  Anna\n  Lindholm\t "),
            Some("Anna Lindholm".into())
        );
        let long = "a".repeat(MAX_USER_NAME + 25);
        let normalized = normalize_user_name(&long).unwrap();
        assert_eq!(normalized.chars().count(), MAX_USER_NAME);
    }
}
