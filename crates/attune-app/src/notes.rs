//! The person's notes: typed in the side panel's Notes tab, on the meeting
//! under way or a saved one, or in the mini window's note field while a
//! meeting records; rewritten or deleted from a note's row. Every change
//! goes to the library's thread, which keeps the notes in the meeting's
//! package (`attune_core::store::MeetingStore::add_note`, `edit_note`) and
//! publishes the meeting with them; the windows show what the library
//! publishes.
//!
//! A note typed while the meeting records is kept at the latest words. One
//! added to a saved meeting belongs to no moment, so it has no time: the
//! row says "After the meeting", and the outcomes and summary read it as
//! written after it.

use attune_core::library::Library;
use attune_core::notes::Note;
use attune_core::session::SessionSnapshot;
use attune_core::time::StreamTime;
use attune_core::transcript::MeetingId;
use rune::TextEdit;

use crate::meters::Meters;

/// The field's words.
pub const PLACEHOLDER: &str = "Add a note";
/// The shortcut that focuses the field, as the field shows it.
pub const SHORTCUT: &str = "⌘N";
/// Where a note added after the meeting is, in its row.
pub const AFTER: &str = "After the meeting";

/// Whether a note can be typed now: while a meeting is under way, from
/// Record until it is saved.
pub fn open(snapshot: &SessionSnapshot) -> bool {
    snapshot.meeting.is_some() && snapshot.phase.is_active()
}

/// Where a note typed now goes: the end of the latest words, else the
/// recording's clock.
pub fn time(snapshot: &SessionSnapshot, meters: &Meters) -> StreamTime {
    snapshot.passages.last().map_or_else(
        || StreamTime::from_millis(meters.seconds() * 1_000),
        |passage| passage.end,
    )
}

/// Return in a live note field: sends what `field` holds as a note of the
/// meeting under way, at the latest words. Nothing happens when no meeting
/// is under way.
pub fn add_live(
    library: Option<&Library>,
    snapshot: &SessionSnapshot,
    meters: &Meters,
    field: &mut TextEdit,
) {
    if let Some(meeting) = snapshot.meeting.filter(|_| open(snapshot)) {
        add(library, meeting, Some(time(snapshot, meters)), field);
    }
}

/// Sends what `field` holds as a note of `meeting` at `at` to `library`,
/// and empties the field. Nothing happens when the field is blank.
pub fn add(
    library: Option<&Library>,
    meeting: MeetingId,
    at: Option<StreamTime>,
    field: &mut TextEdit,
) {
    let Some(library) = library else {
        return;
    };
    if let Some(note) = Note::new(at, &field.text) {
        library.add_note(meeting, note);
        field.clear();
    }
}
