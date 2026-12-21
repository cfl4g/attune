//! The scorer through its public interface: hand-made references and
//! recorded event files with known answers.

#![allow(
    clippy::unwrap_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::collections::BTreeMap;

use attune_core::engine::parse_events;
use attune_quality::reference::Reference;
use attune_quality::score::{CallAudio, Track, one_speaker, score};
use attune_quality::wer::{cp_word_errors, hungarian, word_errors};

fn words(text: &str) -> Vec<String> {
    attune_quality::text::words(text)
}

#[test]
fn word_errors_count_substitutions_deletions_and_insertions() {
    let counts = |reference: &str, hypothesis: &str| {
        let e = word_errors(&words(reference), &words(hypothesis));
        (e.substitutions, e.deletions, e.insertions, e.reference)
    };
    assert_eq!(counts("a b c d", "a x c d"), (1, 0, 0, 4));
    assert_eq!(counts("a b c d", "a c d"), (0, 1, 0, 4));
    assert_eq!(counts("a b c d", "a b c d e f"), (0, 0, 2, 4));
    assert_eq!(counts("a b c d", ""), (0, 4, 0, 4));
    let errors = word_errors(&words("a b c d"), &words("a x c"));
    assert!((errors.rate() - 0.5).abs() < 1e-9);
}

#[test]
fn text_compares_lower_case_words_without_punctuation() {
    assert_eq!(
        words("Off-site, it's 10%!"),
        ["offsite", "its", "10", "percent"]
    );
}

#[test]
fn cp_word_errors_match_labels_to_speakers_whatever_their_names() {
    let reference = BTreeMap::from([
        ("Anna".to_string(), words("one two three")),
        ("Ben".to_string(), words("four five")),
    ]);
    // Swapped names cost nothing.
    let swapped = BTreeMap::from([
        ("x".to_string(), words("four five")),
        ("y".to_string(), words("one two three")),
    ]);
    let result = cp_word_errors(&reference, &swapped);
    assert_eq!(result.errors.total(), 0);
    assert_eq!(result.matched["Anna"], Some("y".to_string()));
    // Both voices under one label: Ben's words are deleted from Ben and
    // inserted into the label matched with Anna.
    let merged = BTreeMap::from([("x".to_string(), words("one two three four five"))]);
    let result = cp_word_errors(&reference, &merged);
    assert_eq!(
        (result.errors.deletions, result.errors.insertions),
        (2, 2),
        "{result:?}"
    );
    assert_eq!(result.matched["Ben"], None);
}

#[test]
fn hungarian_finds_the_cheapest_assignment() {
    let cost = vec![vec![4, 1, 3], vec![2, 0, 5], vec![3, 2, 2]];
    let assignment = hungarian(&cost);
    let total: i64 = assignment
        .iter()
        .enumerate()
        .map(|(r, c)| cost[r][*c])
        .sum();
    assert_eq!(total, 5, "{assignment:?}");
}

/// Two people: Anna 1-3 s ("alpha bravo"), Ben 4-6 s ("charlie delta").
fn two_people() -> Reference {
    Reference::parse(
        "utterance\tspeaker\ttrack\tstart\tend\tkind\ttext\n\
         0\tAnna\tmicrophone\t1.0\t3.0\tsentence\tAlpha bravo.\n\
         1\tBen\tmicrophone\t4.0\t6.0\tsentence\tCharlie delta.\n",
    )
    .unwrap()
}

const SPEECH: &str = r#"
{"at": 2.5, "speech": {"final": [{"text": "Alpha", "start": 1.0, "end": 2.0}, {"text": "bravo.", "start": 2.0, "end": 3.0}]}}
{"at": 5.5, "speech": {"final": [{"text": "Charlie", "start": 4.0, "end": 5.0}, {"text": "delta.", "start": 5.0, "end": 6.0}]}}
"#;

fn track(speech: &str, speakers: &str) -> Track {
    let mut events = parse_events(speech).unwrap();
    events.extend(parse_events(speakers).unwrap());
    Track {
        name: "mixed".into(),
        events,
    }
}

#[test]
fn score_with_labels_before_words_shows_each_label_once_and_right() {
    // Each person's segment is decided before their words show.
    let speakers = r#"
{"at": 2.0, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 1.0, "end": 3.0}]}}}
{"at": 5.0, "speaker": {"segments": {"closed": [{"speaker": 1, "start": 4.0, "end": 6.0}]}}}
"#;
    let scored = score(&two_people(), &[track(SPEECH, speakers)], None);
    assert_eq!(scored.wer, 0.0);
    assert_eq!(scored.cpwer, 0.0);
    assert_eq!(scored.relabelled, 0.0);
    assert_eq!(scored.label_accuracy, 1.0);
    assert_eq!(scored.words_right_speaker, 1.0);
    assert_eq!(scored.cpwer, 0.0, "each word under its speaker");
    // Anna's words show at 2.5 s, 1.5 s after she starts; Ben's at 5.5 s.
    assert_eq!(scored.first_words.median, Some(1.5));
    assert_eq!(scored.utterances_missed, 0);
}

#[test]
fn score_shows_words_before_their_speaker_without_a_label_until_it_comes() {
    // Ben's words show at 5.5 s, before his segment arrives at 7 s: the
    // ledger holds their label until then, so it never changes.
    let speakers = r#"
{"at": 2.0, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 1.0, "end": 3.0}]}}}
{"at": 7.0, "speaker": {"segments": {"closed": [{"speaker": 1, "start": 4.0, "end": 6.0}]}}}
"#;
    let scored = score(&two_people(), &[track(SPEECH, speakers)], None);
    assert_eq!(scored.wer, 0.0);
    assert_eq!(scored.cpwer, 0.0);
    assert_eq!(scored.relabelled, 0.0);
    assert_eq!(scored.first_label_accuracy, 1.0);
    assert_eq!(
        scored.first_words.median,
        Some(1.5),
        "the words still show at once"
    );
    // Ben's label shows at 7 s: 1 to 3 s after his speech.
    let p90 = scored.first_label.p90.unwrap();
    assert!((2.5..=3.0).contains(&p90), "{p90}");
}

#[test]
fn score_follows_a_history_that_decides_the_earlier_speakers_again() {
    // Online labels say one voice; a re-run at 8 s finds Ben.
    let speakers = r#"
{"at": 2.0, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 1.0, "end": 3.0}]}}}
{"at": 5.0, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 4.0, "end": 6.0}]}}}
{"at": 8.0, "speaker": {"history": {"until": 6.0, "segments": [{"speaker": 0, "start": 1.0, "end": 3.0}, {"speaker": 1, "start": 4.0, "end": 6.0}]}}}
"#;
    let scored = score(&two_people(), &[track(SPEECH, speakers)], None);
    assert_eq!(scored.cpwer, 0.0);
    assert!(
        (scored.relabelled - 0.5).abs() < 0.02,
        "{}",
        scored.relabelled
    );
    assert_eq!(scored.label_accuracy, 1.0);
}

#[test]
fn score_counts_the_words_shown_under_the_wrong_person() {
    // The diarizer hears Anna until 5 s: Ben's first word is hers.
    let speakers = r#"
{"at": 2.0, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 1.0, "end": 3.0}]}}}
{"at": 6.5, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 4.0, "end": 5.0}, {"speaker": 1, "start": 5.0, "end": 6.0}]}}}
"#;
    let scored = score(&two_people(), &[track(SPEECH, speakers)], None);
    assert_eq!(scored.wer, 0.0);
    assert_eq!(scored.words_right_speaker, 0.75, "three of four words");
    // The turn split at the speaker change: "charlie" under Anna.
    assert_eq!(scored.cpwer, 0.5);
}

#[test]
fn score_with_one_speaker_for_two_people_costs_the_second_voice() {
    let scored = score(&two_people(), &[track(SPEECH, "")], None);
    assert_eq!(scored.labels, 0, "no diarizer: no labels");
    let mut events = parse_events(SPEECH).unwrap();
    events.extend(one_speaker());
    let scored = score(
        &two_people(),
        &[Track {
            name: "microphone".into(),
            events,
        }],
        None,
    );
    assert_eq!(scored.wer, 0.0);
    // Ben's two words are deleted from him and inserted into Anna's label.
    assert_eq!(scored.cpwer, 1.0);
    assert!((scored.label_accuracy - 0.5).abs() < 0.02);
    assert_eq!(
        scored.words_right_speaker, 0.5,
        "Ben's two words under Anna"
    );
}

#[test]
fn score_joins_two_tracks_and_names_labels_by_track() {
    // A call: Anna on the microphone ("You"), Ben on the system audio,
    // each track its own recognizer.
    let microphone = Track {
        name: "microphone".into(),
        events: parse_events(
            r#"{"at": 2.5, "speech": {"final": [{"text": "Alpha", "start": 1.0, "end": 2.0}, {"text": "bravo.", "start": 2.0, "end": 3.0}]}}"#,
        )
        .unwrap()
        .into_iter()
        .chain(one_speaker())
        .collect(),
    };
    let system = Track {
        name: "system".into(),
        events: parse_events(
            r#"{"at": 3.5, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 3.5, "end": 6.5}]}}}
{"at": 5.5, "speech": {"final": [{"text": "Charlie", "start": 4.0, "end": 5.0}, {"text": "delta.", "start": 5.0, "end": 6.0}]}}"#,
        )
        .unwrap(),
    };
    let scored = score(&two_people(), &[microphone, system], None);
    assert_eq!(scored.cpwer, 0.0);
    assert_eq!(
        scored.cp_errors.matched["Anna"],
        Some("microphone:You".to_string())
    );
    assert_eq!(
        scored.cp_errors.matched["Ben"],
        Some("system:Speaker 1".to_string())
    );
}

#[test]
fn score_counts_no_jump_where_two_tracks_words_overlap() {
    // Anna's last word on the microphone runs on into Ben's first on the
    // system audio. Both keep their labels; Ben's frames gain his word
    // beside hers, which changes no label shown.
    let reference = Reference::parse(
        "utterance\tspeaker\ttrack\tstart\tend\tkind\ttext\n\
         0\tAnna\tmicrophone\t1.0\t3.0\tsentence\tAlpha bravo.\n\
         1\tBen\tsystem\t3.0\t4.0\tsentence\tCharlie.\n",
    )
    .unwrap();
    let microphone = Track {
        name: "microphone".into(),
        events: parse_events(
            r#"{"at": 3.5, "speech": {"final": [{"text": "Alpha", "start": 1.0, "end": 2.0}, {"text": "bravo.", "start": 2.0, "end": 3.3}]}}"#,
        )
        .unwrap()
        .into_iter()
        .chain(one_speaker())
        .collect(),
    };
    let system = Track {
        name: "system".into(),
        events: parse_events(
            r#"{"at": 4.2, "speech": {"final": [{"text": "Charlie.", "start": 3.0, "end": 4.0}]}}
{"at": 4.5, "speaker": {"segments": {"closed": [{"speaker": 0, "start": 3.0, "end": 4.0}]}}}"#,
        )
        .unwrap(),
    };
    // Quiet tracks: nothing for the echo check to hold.
    let call = CallAudio {
        microphone: vec![0.0; 16_000 * 5],
        system: vec![0.0; 16_000 * 5],
    };
    let scored = score(&reference, &[microphone, system], Some(&call));
    assert_eq!(scored.wer, 0.0);
    assert_eq!(scored.relabelled, 0.0);
    assert_eq!(scored.cpwer, 0.0, "each word under its speaker");
}
