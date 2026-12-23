//! Post-meeting speaker name identification: one short request on the
//! post-meeting model (`Attune Gemma 4 E4B v2`) reading the final-pass
//! transcript before outcomes and summary are written, so unnamed speakers
//! (or low-confidence live auto-names) get resolved with full-meeting context
//! and a confidence score (`0..=100`).

use std::collections::{HashMap, HashSet};

use attune_core::meeting::SavedMeeting;
use attune_core::transcript::SpeakerId;
use serde_json::{Value, json};

use super::outcomes::TRANSCRIPT_PASS;
use crate::client::ChatRequest;

/// Minimum confidence (0..=100) required to auto-apply a post-meeting name.
pub const MIN_CONFIDENCE: u8 = 75;
/// Maximum transcript bytes included in the identification prompt.
const MAX_CHARS: usize = 12_000;
/// Maximum length of a returned personal name.
const MAX_NAME: usize = 32;
/// Maximum length of the evidence note justifying a speaker name.
const MAX_EVIDENCE: usize = 160;

const TASK_INSTRUCTIONS: &str = "TASK: identify the real names of the speakers in ELIGIBLE SPEAKERS from the transcript above. \
Reply with one JSON object only: {\"speakers\": [{\"evidence\": \"...\", \"label\": \"Speaker 1\", \"name\": \"...\", \"confidence\": 92}]}.

Attribution rules:
- Self-introduction (\"I'm X\", \"jeg hedder X\"): names the speaker of THAT line.
- Thanks (\"Thanks, X\", \"Tak, X\"): usually names the PREVIOUS speaker, NOT the speaker saying thanks.
- Direct address, question, or handoff (\"X, ...\", \"Over to X\", \"videre til X\"): usually names the NEXT speaker who replies, NOT the speaker talking.
- Addressing \"You\" (e.g. \"Hey X\" or \"Thanks, X\" after \"You\" spoke): names \"You\", NEVER an eligible speaker.
- Third parties only talked about (not speaking): NEVER assign their name.
- For each speaker you name, first write a short \"evidence\" note quoting the clue and who it refers to, then \"label\", \"name\", and \"confidence\" (95+ self-intro, 80-94 clear address/thanks/handoff, below 75 if ambiguous).
- Each name belongs to at most one speaker. Omit uncertain speakers; wrong names are worse than missing ones. Never return generic labels like \"Speaker 1\", \"Host\", \"You\", or \"Unknown\".";

/// Speakers in `meeting` that are eligible for post-meeting automatic naming:
/// every speaking voice except `You` and voices manually named by the user.
pub fn eligible_speakers(meeting: &SavedMeeting) -> Vec<(SpeakerId, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for turn in &meeting.turns {
        let Some(speaker) = turn.speaker else {
            continue;
        };
        if speaker == SpeakerId::YOU {
            continue;
        }
        let manually_named = meeting.speaker_names.contains_key(&speaker)
            && !meeting.speaker_name_confidence.contains_key(&speaker);
        if manually_named {
            continue;
        }
        if seen.insert(speaker) {
            out.push((speaker, speaker.to_string()));
        }
    }
    out.sort_by_key(|(s, _)| s.0);
    out
}

/// Builds the post-meeting speaker identification request, or `None` if there
/// are no eligible speakers or no passages to read.
pub fn request(meeting: &SavedMeeting, eligible: &[(SpeakerId, String)]) -> Option<ChatRequest> {
    if eligible.is_empty() {
        return None;
    }
    let passages = meeting.passages();
    if passages.is_empty() {
        return None;
    }

    let eligible_set: HashSet<SpeakerId> = eligible.iter().map(|(s, _)| *s).collect();
    let lines: Vec<(String, String)> = passages
        .iter()
        .filter_map(|p| {
            let speaker = p.speaker?;
            let text = p.text();
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return None;
            }
            // Show eligible speakers by their canonical "Speaker N" label so
            // the model returns unambiguous labels; manually named speakers
            // keep their real names as helpful context.
            let label = if eligible_set.contains(&speaker) {
                speaker.to_string()
            } else {
                meeting
                    .speaker_names
                    .get(&speaker)
                    .cloned()
                    .unwrap_or_else(|| speaker.to_string())
            };
            Some((format!("{label}: {trimmed}"), trimmed.to_string()))
        })
        .collect();
    if lines.is_empty() {
        return None;
    }

    let transcript = bounded_transcript(&lines);
    let eligible_list: Vec<&str> = eligible.iter().map(|(_, label)| label.as_str()).collect();
    let user = format!(
        "TRANSCRIPT:\n{transcript}\n\nELIGIBLE SPEAKERS: {}\n\n{TASK_INSTRUCTIONS}",
        eligible_list.join(", "),
    );

    let mut req = ChatRequest::new(TRANSCRIPT_PASS, user).with_schema(json!({
        "type": "object",
        "properties": {
            "speakers": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "evidence": { "type": "string", "maxLength": MAX_EVIDENCE },
                        "label": { "type": "string" },
                        "name": { "type": "string", "maxLength": MAX_NAME },
                        "confidence": { "type": "integer", "minimum": 0, "maximum": 100 }
                    },
                    "required": ["evidence", "label", "name", "confidence"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["speakers"],
        "additionalProperties": false
    }));
    req.max_tokens = 512;
    Some(req)
}

/// Keeps the full transcript when it fits within [`MAX_CHARS`]; otherwise keeps
/// passages containing candidate names in their spoken text (plus 1 turn
/// before/after), prioritizing the first and last mention of every distinct
/// candidate name along with opening and closing turns so late introductions
/// are not starved by earlier mentions.
fn bounded_transcript(lines: &[(String, String)]) -> String {
    let total: usize = lines.iter().map(|(l, _)| l.len() + 1).sum();
    if total <= MAX_CHARS {
        return lines
            .iter()
            .map(|(l, _)| l.as_str())
            .collect::<Vec<_>>()
            .join("\n");
    }

    // Scan spoken text only (never the speaker label prefix) so manually named
    // speakers do not match their own label on every turn.
    let mut name_occurrences: HashMap<String, Vec<usize>> = HashMap::new();
    let mut all_cue_indices: Vec<usize> = Vec::new();
    for (i, (_, spoken)) in lines.iter().enumerate() {
        let names = crate::speaker_names::extract_candidate_names(spoken);
        if !names.is_empty() {
            all_cue_indices.push(i);
            for name in names {
                name_occurrences
                    .entry(name.to_lowercase())
                    .or_default()
                    .push(i);
            }
        }
    }

    let mut keep = vec![false; lines.len()];
    let mut budget = 0usize;
    let try_add = |idx: usize, keep: &mut [bool], budget: &mut usize| -> bool {
        if keep[idx] {
            return true;
        }
        // Account for line + newline + possible "...\n" ellipsis separator.
        let cost = lines[idx].0.len() + 5;
        if *budget + cost > MAX_CHARS {
            return false;
        }
        keep[idx] = true;
        *budget += cost;
        true
    };
    let add_window = |center: usize, keep: &mut [bool], budget: &mut usize| {
        let lo = center.saturating_sub(1);
        let hi = (center + 1).min(lines.len() - 1);
        // Add the cue turn itself first, then its neighbors for thanks/handoff context.
        try_add(center, keep, budget);
        if lo < center {
            try_add(lo, keep, budget);
        }
        if hi > center {
            try_add(hi, keep, budget);
        }
    };

    // Priority 1: first and last occurrence of every distinct candidate name
    // (sorted deterministically by first occurrence index).
    let mut distinct: Vec<(usize, usize)> = name_occurrences
        .into_values()
        .filter_map(|occ| Some((*occ.first()?, *occ.last()?)))
        .collect();
    distinct.sort_unstable();
    for (first, last) in distinct {
        add_window(first, &mut keep, &mut budget);
        if last != first {
            add_window(last, &mut keep, &mut budget);
        }
    }

    // Priority 2: opening and closing turns (introductions and sign-offs).
    for i in 0..6.min(lines.len()) {
        try_add(i, &mut keep, &mut budget);
    }
    for i in lines.len().saturating_sub(6)..lines.len() {
        try_add(i, &mut keep, &mut budget);
    }

    // Priority 3: any remaining candidate-name turns while budget permits.
    for i in all_cue_indices {
        add_window(i, &mut keep, &mut budget);
    }

    let mut out = String::new();
    let mut last_kept = None;
    for (i, (line, _)) in lines.iter().enumerate() {
        if !keep[i] {
            continue;
        }
        if let Some(prev) = last_kept
            && i > prev + 1
        {
            out.push_str("...\n");
        }
        out.push_str(line);
        out.push('\n');
        last_kept = Some(i);
    }
    out
}

/// Decodes and validates the JSON reply into `(SpeakerId, name, confidence)`
/// tuples meeting [`MIN_CONFIDENCE`], enforcing 1-to-1 name uniqueness across
/// speakers. Returns `None` if the reply is not valid JSON with a `"speakers"`
/// array; returns `Some(vec![])` for a valid reply with no qualifying speakers.
pub(crate) fn decode_checked(
    reply: &str,
    eligible: &[(SpeakerId, String)],
) -> Option<Vec<(SpeakerId, String, u8)>> {
    let value = serde_json::from_str::<Value>(reply.trim()).ok()?;
    let items = value.get("speakers")?.as_array()?;
    let mut excluded_names: HashSet<String> = HashSet::new();
    // If the model still emits a "You" entry, exclude its name from eligible speakers.
    for item in items {
        let Some(label) = item.get("label").and_then(Value::as_str) else {
            continue;
        };
        if label.trim().eq_ignore_ascii_case("you")
            && let Some(raw_name) = item.get("name").and_then(Value::as_str)
            && let Some(name) = clean_name(raw_name)
            && item
                .get("confidence")
                .and_then(Value::as_u64)
                .is_some_and(|c| c >= u64::from(MIN_CONFIDENCE))
        {
            excluded_names.insert(name.to_lowercase());
        }
    }
    let label_map: HashMap<String, SpeakerId> = eligible
        .iter()
        .map(|(id, label)| (label.to_lowercase(), *id))
        .collect();

    let mut best: HashMap<SpeakerId, (String, u8)> = HashMap::new();
    for item in items {
        let Some(label) = item.get("label").and_then(Value::as_str) else {
            continue;
        };
        let Some(&speaker) = label_map.get(&label.trim().to_lowercase()) else {
            continue;
        };
        let Some(raw_name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = clean_name(raw_name) else {
            continue;
        };
        if excluded_names.contains(&name.to_lowercase()) {
            continue;
        }
        let Some(conf) = item.get("confidence").and_then(Value::as_u64) else {
            continue;
        };
        let confidence = conf.min(100) as u8;
        if confidence < MIN_CONFIDENCE {
            continue;
        }
        match best.get(&speaker) {
            Some((_, prev)) if *prev >= confidence => {}
            _ => {
                best.insert(speaker, (name, confidence));
            }
        }
    }

    // Enforce 1-to-1 name uniqueness: if two speakers claim the same name
    // (case-insensitively), keep only a uniquely highest-confidence winner;
    // drop all claimants on a tie since a wrong name is worse than a missing one.
    let mut by_name: HashMap<String, Vec<(SpeakerId, String, u8)>> = HashMap::new();
    for (speaker, (name, confidence)) in best {
        by_name
            .entry(name.to_lowercase())
            .or_default()
            .push((speaker, name, confidence));
    }
    let mut out = Vec::new();
    for mut claimants in by_name.into_values() {
        if claimants.len() == 1 {
            out.push(claimants.remove(0));
            continue;
        }
        claimants.sort_by_key(|a| std::cmp::Reverse(a.2));
        if claimants[0].2 > claimants[1].2 {
            out.push(claimants.remove(0));
        }
    }
    out.sort_by_key(|(s, _, _)| s.0);
    Some(out)
}

/// Decodes and validates the JSON reply into `(SpeakerId, name, confidence)`
/// tuples meeting [`MIN_CONFIDENCE`].
pub fn decode(reply: &str, eligible: &[(SpeakerId, String)]) -> Vec<(SpeakerId, String, u8)> {
    decode_checked(reply, eligible).unwrap_or_default()
}

fn clean_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches(|c| matches!(c, '"' | '\'' | '.'));
    if trimmed.len() < 2 || trimmed.chars().count() > MAX_NAME {
        return None;
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.is_empty() || words.len() > 2 {
        return None;
    }
    if !words.iter().all(|w| {
        w.chars()
            .all(|c| c.is_alphabetic() || c == '-' || c == '\'')
            && w.chars().next().is_some_and(char::is_uppercase)
    }) {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if lower.starts_with("speaker")
        || matches!(
            lower.as_str(),
            "unknown" | "host" | "guest" | "you" | "participant" | "interviewer" | "moderator"
        )
    {
        return None;
    }
    Some(words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_filters_low_confidence_unknown_labels_and_generic_names() {
        let eligible = vec![
            (SpeakerId(1), "Speaker 1".into()),
            (SpeakerId(2), "Speaker 2".into()),
        ];
        let reply = r#"{
            "speakers": [
                {"label": "Speaker 1", "name": "Marcus", "confidence": 94},
                {"label": "Speaker 2", "name": "Sarah", "confidence": 60},
                {"label": "Speaker 3", "name": "Elena", "confidence": 98},
                {"label": "Speaker 2", "name": "Host", "confidence": 95}
            ]
        }"#;
        assert_eq!(
            decode(reply, &eligible),
            vec![(SpeakerId(1), "Marcus".into(), 94)]
        );
    }

    #[test]
    fn decode_accepts_first_and_last_name_and_danish_letters() {
        let eligible = vec![(SpeakerId(1), "Speaker 1".into())];
        let reply =
            r#"{"speakers": [{"label": "Speaker 1", "name": "Søren Møller", "confidence": 91}]}"#;
        assert_eq!(
            decode(reply, &eligible),
            vec![(SpeakerId(1), "Søren Møller".into(), 91)]
        );
    }

    #[test]
    fn decode_enforces_one_to_one_name_uniqueness() {
        let eligible = vec![
            (SpeakerId(0), "Speaker 1".into()),
            (SpeakerId(1), "Speaker 2".into()),
            (SpeakerId(2), "Speaker 3".into()),
            (SpeakerId(3), "Speaker 4".into()),
        ];
        // Speaker 1 vs Speaker 2 claim "Marcus" with different confidences: keep higher.
        // Speaker 3 vs Speaker 4 claim "Sarah"/"sarah" with tied confidence: drop both.
        let reply = r#"{
            "speakers": [
                {"evidence": "self-intro", "label": "Speaker 1", "name": "Marcus", "confidence": 95},
                {"evidence": "ambiguous", "label": "Speaker 2", "name": "Marcus", "confidence": 80},
                {"evidence": "unclear", "label": "Speaker 3", "name": "Sarah", "confidence": 85},
                {"evidence": "unclear", "label": "Speaker 4", "name": "Sarah", "confidence": 85}
            ]
        }"#;
        assert_eq!(
            decode(reply, &eligible),
            vec![(SpeakerId(0), "Marcus".into(), 95)]
        );
    }

    #[test]
    fn decode_excludes_name_attributed_to_you_from_eligible_speakers() {
        let eligible = vec![
            (SpeakerId(0), "Speaker 1".into()),
            (SpeakerId(1), "Speaker 2".into()),
        ];
        let reply = r#"{
            "speakers": [
                {"evidence": "Speaker 1 said Hey Alex to You", "label": "You", "name": "Alex", "confidence": 90},
                {"evidence": "misattributed", "label": "Speaker 1", "name": "Alex", "confidence": 85},
                {"evidence": "You said Will do, Claire", "label": "Speaker 2", "name": "Claire", "confidence": 92}
            ]
        }"#;
        assert_eq!(
            decode(reply, &eligible),
            vec![(SpeakerId(1), "Claire".into(), 92)]
        );
    }

    #[test]
    fn decode_checked_distinguishes_invalid_json_from_empty_speakers() {
        let eligible = vec![(SpeakerId(0), "Speaker 1".into())];
        assert_eq!(decode_checked("not json", &eligible), None);
        assert_eq!(decode_checked(r#"{"other": []}"#, &eligible), None);
        assert_eq!(
            decode_checked(r#"{"speakers": []}"#, &eligible),
            Some(vec![])
        );
    }

    #[test]
    fn bounded_transcript_ignores_speaker_label_prefix_and_keeps_late_names() {
        let mut lines: Vec<(String, String)> = vec![
            ("You: Welcome everyone.".into(), "Welcome everyone.".into()),
            (
                "Marcus: Let's review the services.".into(),
                "Let's review the services.".into(),
            ),
        ];
        // Push past MAX_CHARS with manually-named "Marcus" speaking every turn;
        // spoken text has no names.
        for i in 0..60 {
            let spoken = format!(
                "Section {i}: throughput and latency metrics remained steady across all nodes without retries or queue buildup."
            );
            lines.push((format!("Marcus: {spoken}"), spoken));
            let s2 = format!(
                "Agreed on section {i}, memory usage stayed flat across the full replay window."
            );
            lines.push((format!("Speaker 2: {s2}"), s2));
        }
        let late_nadia = "Before we wrap up, I'm Nadia for anyone who joined late.".to_string();
        lines.push((format!("Speaker 2: {late_nadia}"), late_nadia));
        let late_tobias = "Thanks, Nadia. Tobias, can you send the audit?".to_string();
        lines.push((format!("Marcus: {late_tobias}"), late_tobias));
        let late_reply = "Will do, Marcus.".to_string();
        lines.push((format!("Speaker 3: {late_reply}"), late_reply));

        let out = bounded_transcript(&lines);
        assert!(out.len() <= MAX_CHARS + 32, "len={}", out.len());
        assert!(out.contains("I'm Nadia"), "late intro must be kept:\n{out}");
        assert!(
            out.contains("Tobias, can you send the audit?"),
            "late handoff must be kept:\n{out}"
        );
        assert!(
            out.contains("Speaker 3: Will do, Marcus."),
            "neighbor turn after handoff must be kept:\n{out}"
        );
    }

    #[test]
    fn bounded_transcript_keeps_late_unique_name_despite_many_early_mentions() {
        let mut lines: Vec<(String, String)> = Vec::new();
        // Repeat "Sarah" 80 times in early spoken text to exceed MAX_CHARS.
        for i in 0..80 {
            let spoken = format!(
                "Thanks, Sarah, item {i} on the quarterly roadmap looks ready for the staging rollout and monitoring dashboard."
            );
            lines.push((format!("Speaker 1: {spoken}"), spoken));
            let reply = format!(
                "Sounds good on item {i}, we will verify the alerts before enabling traffic."
            );
            lines.push((format!("Speaker 2: {reply}"), reply));
        }
        let late =
            "By the way, I'm Nadia from security and I'll handle the final review.".to_string();
        lines.push((format!("Speaker 3: {late}"), late));

        let out = bounded_transcript(&lines);
        assert!(out.len() <= MAX_CHARS + 32, "len={}", out.len());
        assert!(
            out.contains("I'm Nadia"),
            "late unique candidate name must not be starved by earlier repeats"
        );
    }
}
