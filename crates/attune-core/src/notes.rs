//! A meeting's notes: what the person typed, while it recorded or after,
//! kept with it. The window shows them in the side panel's Notes tab, on
//! the live meeting and the saved one, where each can be rewritten or
//! deleted; the outcomes and summary read them as the person's own
//! remarks, search finds them and every export carries them.
//!
//! The package keeps them in `notes.json`
//! ([`crate::store::MeetingStore::add_note`],
//! [`crate::store::MeetingStore::edit_note`]), written by the library's
//! thread. A note typed while the meeting records is kept by stream time,
//! as an alert is ([`crate::alerts`]): where the transcript had got to when
//! it was typed, which the final pass leaves true. One added to the saved
//! meeting belongs to no moment: it has no time, and shows as written
//! after the meeting.
//!
//! A note's kind (decision, action item, question) and a link to a passage
//! beyond its time are left out (ADR 0007, "Deferred with notes").

use serde::{Deserialize, Serialize};

use crate::time::StreamTime;

/// One note.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    /// Where the transcript had got to when it was typed: the end of the
    /// latest words. `None` for a note added after the meeting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<StreamTime>,
    /// As typed, trimmed.
    pub text: String,
}

impl Note {
    /// A note of `text` at `at`; `None` when `text` is only whitespace.
    pub fn new(at: Option<StreamTime>, text: &str) -> Option<Note> {
        let text = text.trim();
        (!text.is_empty()).then(|| Note {
            at,
            text: text.to_string(),
        })
    }
}

/// What the person does to a note from its row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteEdit {
    /// New words, trimmed; the note keeps its time. Only whitespace
    /// changes nothing.
    Rewrite(String),
    Delete,
}

/// Applies `edit` to the first of `notes` equal to `seen`, the note as the
/// window showed it. False when none is: it was changed or deleted since,
/// and nothing is done. A note is found by what it is rather than its
/// place, so two edits sent before the first is saved each find theirs.
pub fn edit(notes: &mut Vec<Note>, seen: &Note, edit: &NoteEdit) -> bool {
    let Some(index) = notes.iter().position(|note| note == seen) else {
        return false;
    };
    match edit {
        NoteEdit::Rewrite(text) => {
            if let Some(rewritten) = Note::new(seen.at, text) {
                notes[index] = rewritten;
            }
        }
        NoteEdit::Delete => {
            notes.remove(index);
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: f64) -> Option<StreamTime> {
        Some(StreamTime::from_secs_f64(seconds))
    }

    #[test]
    fn a_note_is_trimmed_and_an_empty_one_is_none() {
        assert_eq!(
            Note::new(at(3.0), "  ask about pricing \n"),
            Some(Note {
                at: at(3.0),
                text: "ask about pricing".into()
            })
        );
        assert_eq!(Note::new(at(3.0), " \n\t"), None);
    }

    #[test]
    fn edit_rewrites_or_deletes_the_note_shown_and_keeps_its_time() {
        let first = Note::new(at(3.0), "ask about pricing").unwrap();
        let second = Note::new(None, "send the deck").unwrap();
        let mut notes = vec![first.clone(), second.clone()];

        assert!(edit(
            &mut notes,
            &second,
            &NoteEdit::Rewrite(" send the deck by Friday ".into())
        ));
        let rewritten = Note::new(None, "send the deck by Friday").unwrap();
        assert_eq!(notes, [first.clone(), rewritten.clone()]);

        // Blank words leave it as it was.
        assert!(edit(&mut notes, &first, &NoteEdit::Rewrite("  ".into())));
        assert_eq!(notes, [first.clone(), rewritten.clone()]);

        assert!(edit(&mut notes, &first, &NoteEdit::Delete));
        assert_eq!(notes, std::slice::from_ref(&rewritten));

        // Gone, or changed since it was shown: nothing is done.
        assert!(!edit(&mut notes, &first, &NoteEdit::Delete));
        assert!(!edit(&mut notes, &second, &NoteEdit::Delete));
        assert_eq!(notes, [rewritten]);
    }
}
