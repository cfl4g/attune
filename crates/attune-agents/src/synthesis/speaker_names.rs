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
/// speakers. When `passages` is `Some`, each item's `"evidence"` quote must
/// match a passage in the transcript and its speaker-vs-addressee direction
/// must support the labelled speaker. Returns `None` if the reply is not valid
/// JSON with a `"speakers"` array; returns `Some(vec![])` for a valid reply
/// with no qualifying speakers.
fn decode_inner(
    reply: &str,
    eligible: &[(SpeakerId, String)],
    passages: Option<&[(Option<SpeakerId>, String)]>,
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
        if let Some(passages) = passages {
            let Some(evidence) = item.get("evidence").and_then(Value::as_str) else {
                continue;
            };
            if !evidence_supports(passages, evidence, speaker, &name) {
                continue;
            }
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

#[cfg(test)]
pub(crate) fn decode_checked(
    reply: &str,
    eligible: &[(SpeakerId, String)],
) -> Option<Vec<(SpeakerId, String, u8)>> {
    decode_inner(reply, eligible, None)
}

/// Decodes, validates, and checks each item's quoted `"evidence"` against
/// `meeting`'s passages before accepting a name. Returns `None` if `reply` is
/// not valid JSON with a `"speakers"` array.
pub(crate) fn decode_checked_verified(
    reply: &str,
    meeting: &SavedMeeting,
    eligible: &[(SpeakerId, String)],
) -> Option<Vec<(SpeakerId, String, u8)>> {
    let passages: Vec<(Option<SpeakerId>, String)> = meeting
        .passages()
        .into_iter()
        .filter_map(|p| {
            let text = p.text();
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| (p.speaker, trimmed.to_string()))
        })
        .collect();
    decode_inner(reply, eligible, Some(&passages))
}

/// Decodes and validates the JSON reply into `(SpeakerId, name, confidence)`
/// tuples meeting [`MIN_CONFIDENCE`], checking each item's `"evidence"` quote
/// against `meeting`'s transcript and speaker-vs-addressee direction.
pub fn decode_verified(
    reply: &str,
    meeting: &SavedMeeting,
    eligible: &[(SpeakerId, String)],
) -> Vec<(SpeakerId, String, u8)> {
    decode_checked_verified(reply, meeting, eligible).unwrap_or_default()
}

/// Decodes and validates the JSON reply into `(SpeakerId, name, confidence)`
/// tuples meeting [`MIN_CONFIDENCE`].
pub fn decode(reply: &str, eligible: &[(SpeakerId, String)]) -> Vec<(SpeakerId, String, u8)> {
    decode_inner(reply, eligible, None).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CueDirection {
    Prev,
    Next,
    PrevOrNext,
    Unclear,
}

const STRICT_SELF_INTRO_CUES: &[&str] = &["i'm", "i am", "my name is", "jeg hedder", "mit navn er"];

const CLAUSE_START_SELF_INTRO_CUES: &[&str] = &["this is", "det er"];

const PREV_CUES: &[&str] = &[
    "thanks",
    "thank you",
    "appreciate",
    "good catch",
    "good point",
    "nice work",
    "will do",
    "tak",
    "velkommen til",
];

const NEXT_CUES: &[&str] = &[
    "over to",
    "passing it to",
    "go ahead",
    "videre til",
    "over til",
    "ordet til",
    "værsgo",
];

const GREETING_CUES: &[&str] = &[
    "hey",
    "hi",
    "hej",
    "good morning",
    "godmorgen",
    "back to you",
];

/// Verifies that `evidence` quotes a passage in `passages` whose speaker and
/// attribution direction support naming `target` as `name`.
fn evidence_supports(
    passages: &[(Option<SpeakerId>, String)],
    evidence: &str,
    target: SpeakerId,
    name: &str,
) -> bool {
    let Some(quote) = normalize_quote(evidence) else {
        return false;
    };
    let Some(first_name) = name.split_whitespace().next() else {
        return false;
    };
    let first_lower = first_name.to_lowercase();

    for (idx, (speaker, text)) in passages.iter().enumerate() {
        let norm_text = collapse_ws(text).to_lowercase();
        if !norm_text.contains(&quote) {
            continue;
        }
        if passage_supports_target(passages, idx, *speaker, &norm_text, target, &first_lower) {
            return true;
        }
    }
    false
}

fn passage_supports_target(
    passages: &[(Option<SpeakerId>, String)],
    idx: usize,
    quote_speaker: Option<SpeakerId>,
    norm_text: &str,
    target: SpeakerId,
    first_lower: &str,
) -> bool {
    let prev_speaker = idx.checked_sub(1).and_then(|i| passages[i].0);
    let next_speaker = passages.get(idx + 1).and_then(|p| p.0);

    if contains_word(norm_text, first_lower) {
        if quote_speaker == Some(target) {
            // Never give a speaker a name they said themselves outside a self-introduction.
            return is_self_intro(norm_text, first_lower);
        }
        return match cue_direction(norm_text, first_lower) {
            CueDirection::Prev => prev_speaker == Some(target),
            CueDirection::Next => next_speaker == Some(target),
            CueDirection::PrevOrNext => {
                // If an adjacent turn is `You`, do not attribute the greeting/vocative
                // to an eligible speaker.
                if prev_speaker == Some(SpeakerId::YOU) || next_speaker == Some(SpeakerId::YOU) {
                    return false;
                }
                prev_speaker == Some(target) || next_speaker == Some(target)
            }
            CueDirection::Unclear => false,
        };
    }

    // The quote does not contain `name` itself: only accept when the model
    // quoted `target`'s own turn and the immediately adjacent turn has a
    // directional cue pointing to `target`.
    if quote_speaker != Some(target) {
        return false;
    }
    if let Some(prev_idx) = idx.checked_sub(1) {
        let (prev_spk, prev_text) = &passages[prev_idx];
        if *prev_spk != Some(target) {
            let prev_norm = collapse_ws(prev_text).to_lowercase();
            if contains_word(&prev_norm, first_lower)
                && matches!(
                    cue_direction(&prev_norm, first_lower),
                    CueDirection::Next | CueDirection::PrevOrNext
                )
            {
                return true;
            }
        }
    }
    if let Some((next_spk, next_text)) = passages.get(idx + 1)
        && *next_spk != Some(target)
    {
        let next_norm = collapse_ws(next_text).to_lowercase();
        if contains_word(&next_norm, first_lower)
            && matches!(
                cue_direction(&next_norm, first_lower),
                CueDirection::Prev | CueDirection::PrevOrNext
            )
        {
            return true;
        }
    }
    false
}

/// Strips surrounding quotes/ellipses and optional leading `"Speaker N: "` label;
/// requires at least 6 chars and 2 words so free-form summaries or single words
/// do not falsely match.
fn normalize_quote(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    loop {
        let trimmed = s.trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '“' | '”' | '…' | '.')
        });
        if trimmed.len() == s.len() {
            break;
        }
        s = trimmed;
    }
    if let Some((prefix, rest)) = s.split_once(':') {
        let p = prefix.trim();
        let looks_like_label = p.eq_ignore_ascii_case("you")
            || p.to_lowercase().starts_with("speaker ")
            || (p.split_whitespace().count() == 1
                && p.chars().next().is_some_and(char::is_uppercase));
        if looks_like_label && !rest.trim().is_empty() {
            s = rest.trim().trim_matches(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | '“' | '”' | '…' | '.')
            });
        }
    }
    let collapsed = collapse_ws(s).to_lowercase();
    if collapsed.chars().count() < 6 || collapsed.split_whitespace().count() < 2 {
        return None;
    }
    Some(collapsed)
}

fn collapse_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn find_word_positions(text: &str, word: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut offset = 0;
    while let Some(pos) = text[offset..].find(word) {
        let start = offset + pos;
        let end = start + word.len();
        offset = end;
        let left_ok = start == 0
            || text[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphabetic());
        let right_ok = end == text.len()
            || text[end..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphabetic());
        if left_ok && right_ok {
            out.push(start);
        }
    }
    out
}

fn contains_word(text: &str, word: &str) -> bool {
    !find_word_positions(text, word).is_empty()
}

fn is_self_intro(norm_text: &str, first_lower: &str) -> bool {
    for pos in find_word_positions(norm_text, first_lower) {
        let end = pos + first_lower.len();
        let before = norm_text[..pos].trim_end_matches(|c: char| c.is_whitespace() || c == ',');
        for cue in STRICT_SELF_INTRO_CUES {
            if let Some(prefix) = before.strip_suffix(cue)
                && prefix
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_alphanumeric())
            {
                return true;
            }
        }
        // "this is" / "det er" only count at the start of a clause, and never
        // when followed by a possessive, relative pronoun, or third-person pronoun.
        let clause_start = norm_text[..pos]
            .rfind(['.', '!', '?', '\n', '—', ';'])
            .map_or(0, |i| {
                i + norm_text[i..].chars().next().map_or(1, char::len_utf8)
            });
        let clause_end = norm_text[end..]
            .find(['.', '!', '?', '\n', ';'])
            .map_or(norm_text.len(), |i| end + i + 1);
        let before_in_clause = norm_text[clause_start..pos].trim();
        if CLAUSE_START_SELF_INTRO_CUES.contains(&before_in_clause) {
            let after_raw = &norm_text[end..clause_end];
            if after_raw.starts_with(['\'', '’']) {
                continue;
            }
            let next_word = after_raw
                .trim_start_matches(|c: char| c.is_whitespace() || c == ',')
                .split_whitespace()
                .next()
                .map(|w| w.trim_matches(|c: char| !c.is_alphabetic() && c != '\'' && c != '’'))
                .unwrap_or("");
            if matches!(
                next_word,
                "der" | "som" | "who" | "he" | "she" | "han" | "hun" | "he's" | "she's"
            ) {
                continue;
            }
            return true;
        }
    }
    false
}

/// Classifies the attribution direction of `first_lower` inside `norm_text`
/// using the clause surrounding each occurrence.
fn cue_direction(norm_text: &str, first_lower: &str) -> CueDirection {
    let mut best = CueDirection::Unclear;
    for pos in find_word_positions(norm_text, first_lower) {
        let end = pos + first_lower.len();
        // Extract the sentence/clause containing this occurrence.
        let clause_start = norm_text[..pos]
            .rfind(['.', '!', '?', '\n', '—', ';'])
            .map_or(0, |i| {
                i + norm_text[i..].chars().next().map_or(1, char::len_utf8)
            });
        let clause_end = norm_text[end..]
            .find(['.', '!', '?', '\n', ';'])
            .map_or(norm_text.len(), |i| end + i + 1);
        let clause = norm_text[clause_start..clause_end].trim();
        let before = norm_text[clause_start..pos].trim();
        let after = norm_text[end..clause_end].trim();

        let dir = if has_cue(before, PREV_CUES, true) {
            CueDirection::Prev
        } else if has_cue(before, NEXT_CUES, true) {
            CueDirection::Next
        } else if clause.ends_with('?') && (after.starts_with(',') || before.ends_with(',')) {
            // Vocative inside a question ("Priya, did...?", "..., Louise?").
            CueDirection::Next
        } else if has_cue(before, GREETING_CUES, false) {
            CueDirection::PrevOrNext
        } else if before.is_empty() && after.starts_with(',') {
            // Sentence-initial vocative ("Hannah, quick question...").
            CueDirection::Next
        } else if before.ends_with(',') && (after.is_empty() || after == "." || after == "!") {
            // Sentence-final vocative ("Good news, Nora." / "Dem sender jeg..., Camilla.").
            CueDirection::Prev
        } else {
            CueDirection::Unclear
        };

        // Prefer an unambiguous directional cue over PrevOrNext/Unclear.
        match (best, dir) {
            (CueDirection::Unclear, d) => best = d,
            (CueDirection::PrevOrNext, CueDirection::Prev | CueDirection::Next) => best = dir,
            _ => {}
        }
    }
    best
}

/// Returns true when a cue in `cues` immediately precedes the name (allowing
/// whitespace or a comma in between), or—when `allow_comma_vocative` is true—
/// when `cue` appears earlier in the same clause and the name is set off by a
/// comma immediately before it (e.g. "thanks for the update, Elena").
fn has_cue(before: &str, cues: &[&str], allow_comma_vocative: bool) -> bool {
    let direct = before.trim_end_matches(|c: char| c.is_whitespace() || c == ',');
    for cue in cues {
        if let Some(prefix) = direct.strip_suffix(cue)
            && prefix
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric())
        {
            return true;
        }
    }
    if !allow_comma_vocative || !before.ends_with(',') {
        return false;
    }
    for cue in cues {
        let Some(pos) = direct.rfind(cue) else {
            continue;
        };
        let left_ok = pos == 0
            || direct[..pos]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = direct[pos + cue.len()..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
    }
    false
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

    #[test]
    fn evidence_supports_checks_self_intro_direction_you_and_missing_quotes() {
        let s0 = SpeakerId::YOU;
        let s1 = SpeakerId(0);
        let s2 = SpeakerId(1);
        let s3 = SpeakerId(2);
        let passages = vec![
            (Some(s0), "Morning everyone, let's start.".to_string()),
            (
                Some(s1),
                "Hey Alex, thanks for setting this up. I'm Elena from platform.".to_string(),
            ),
            (
                Some(s2),
                "Thanks, Elena. Kevin sent an email yesterday. Over to Priya for QA.".to_string(),
            ),
            (
                Some(s3),
                "Hej alle, jeg hedder Priya. Tak for det.".to_string(),
            ),
        ];

        // Self-introduction (EN & DA): accepted for the speaker who said it, rejected for others.
        assert!(evidence_supports(
            &passages,
            "\"I'm Elena from platform.\"",
            s1,
            "Elena"
        ));
        assert!(!evidence_supports(
            &passages,
            "\"I'm Elena from platform.\"",
            s2,
            "Elena"
        ));
        assert!(evidence_supports(
            &passages,
            "Hej alle, jeg hedder Priya.",
            s3,
            "Priya"
        ));

        // Thanks points to previous speaker (s1), never to the speaker saying thanks (s2).
        assert!(evidence_supports(&passages, "Thanks, Elena.", s1, "Elena"));
        assert!(!evidence_supports(&passages, "Thanks, Elena.", s2, "Elena"));

        // Handoff points to next speaker (s3), never to the speaker handing off (s2).
        assert!(evidence_supports(
            &passages,
            "Over to Priya for QA.",
            s3,
            "Priya"
        ));
        assert!(!evidence_supports(
            &passages,
            "Over to Priya for QA.",
            s2,
            "Priya"
        ));

        // Addressing You ("Hey Alex" right after You spoke): never given to any eligible speaker.
        assert!(!evidence_supports(
            &passages,
            "Hey Alex, thanks for setting this up.",
            s1,
            "Alex"
        ));
        assert!(!evidence_supports(
            &passages,
            "Hey Alex, thanks for setting this up.",
            s2,
            "Alex"
        ));

        // Third-party mention ("Kevin sent an email"): never given to any speaker.
        assert!(!evidence_supports(
            &passages,
            "Kevin sent an email yesterday.",
            s2,
            "Kevin"
        ));
        assert!(!evidence_supports(
            &passages,
            "Kevin sent an email yesterday.",
            s1,
            "Kevin"
        ));

        // Non-matching / fabricated quote: rejected.
        assert!(!evidence_supports(
            &passages,
            "Elena mentioned in context of platform",
            s1,
            "Elena"
        ));
    }

    #[test]
    fn cue_rules_reject_third_party_thanks_and_non_intro_this_is_det_er() {
        let s1 = SpeakerId(0);
        let s2 = SpeakerId(1);
        let s3 = SpeakerId(2);

        // Rejected third-party thanks / non-vocative phrases (expected: no name).
        for (line, name) in [
            ("Thanks to Kevin for the report.", "Kevin"),
            ("Thanks for the report Kevin sent.", "Kevin"),
            ("Tak til Kasper for slides.", "Kasper"),
        ] {
            let passages = vec![
                (Some(s1), "Here is the summary.".to_string()),
                (Some(s2), line.to_string()),
                (Some(s3), "Sounds good.".to_string()),
            ];
            assert!(
                !evidence_supports(&passages, line, s1, name),
                "must reject prev attribution for {line:?}"
            );
            assert!(
                !evidence_supports(&passages, line, s3, name),
                "must reject next attribution for {line:?}"
            );
        }

        // Accepted direct and comma-vocative PREV and NEXT cues.
        for (line, target, name) in [
            ("Thanks, Elena.", s1, "Elena"),
            ("Thanks for the update, Elena.", s1, "Elena"),
            ("Over to Priya.", s3, "Priya"),
            ("Go ahead, Priya.", s3, "Priya"),
        ] {
            let passages = vec![
                (Some(s1), "Here is the update.".to_string()),
                (Some(s2), line.to_string()),
                (Some(s3), "Starting now.".to_string()),
            ];
            assert!(
                evidence_supports(&passages, line, target, name),
                "must accept {line:?} for {target:?} = {name}"
            );
        }

        // Rejected "this is" / "det er" non-self-introductions (expected: no name).
        for (line, name) in [
            ("Det er Anders, der har lavet den.", "Anders"),
            ("This is Maria's report.", "Maria"),
            ("This is Maria, she runs sales.", "Maria"),
            ("I think this is Maria.", "Maria"),
        ] {
            let passages = vec![(Some(s1), line.to_string())];
            assert!(
                !evidence_supports(&passages, line, s1, name),
                "must reject self-intro for {line:?}"
            );
        }

        // Accepted clause-start "this is" / "det er" self-introductions.
        for (line, name) in [
            ("This is Maria from product.", "Maria"),
            ("Det er Anders fra backend.", "Anders"),
        ] {
            let passages = vec![(Some(s1), line.to_string())];
            assert!(
                evidence_supports(&passages, line, s1, name),
                "must accept self-intro for {line:?}"
            );
        }
    }
}
