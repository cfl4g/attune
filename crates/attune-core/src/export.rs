//! A saved meeting as a file to take elsewhere: plain text, Markdown or
//! JSON. One block per passage, the rows the transcript shows. Each
//! carries the person's notes before the transcript, oldest first, each at
//! its time or marked as added after the meeting.
//! Markdown also carries the meeting's summary and outcomes, once written,
//! before the notes. The outcomes alone, as Markdown and HTML,
//! are what the Outcomes tab's Copy puts on the clipboard
//! ([`outcomes_markdown`], [`outcomes_html`]); the Summary tab's Copy puts
//! a summary version ([`summary_markdown`], [`summary_html`]) or a recap of
//! it ([`recap_markdown`], [`recap_html`]) there; as CSV, what Export outcomes
//! as CSV… saves ([`outcomes_csv`]); and an action item as a reminder is
//! [`reminder`]. Text and Markdown read without fillers and
//! repeated words ([`crate::cleanup`]); JSON keeps every word.

use std::str::FromStr;

use serde::Serialize;

use crate::cleanup::readable;
use crate::date::Day;
use crate::meeting::{Origin, SavedMeeting, Status};
use crate::notes::Note;
use crate::outcomes::{Due, Outcome, OutcomeKind, Progress, SectionBody, SummaryVersion, Written};
use crate::speakers::with_names;
use crate::time::StreamTime;

/// What every export says first.
pub const MACHINE_GENERATED: &str = "Machine-generated transcript (Attune speech recognition)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text,
    Markdown,
    Json,
}

impl FromStr for Format {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "txt" | "text" => Ok(Format::Text),
            "md" | "markdown" => Ok(Format::Markdown),
            "json" => Ok(Format::Json),
            other => Err(format!("{other:?} is not a format: use txt, md or json")),
        }
    }
}

/// `HH:MM:SS`, rounded down.
pub fn clock(time: StreamTime) -> String {
    let seconds = time.as_micros() / 1_000_000;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub fn export(meeting: &SavedMeeting, format: Format) -> String {
    match format {
        Format::Text => text(meeting),
        Format::Markdown => markdown(meeting),
        Format::Json => json(meeting),
    }
}

/// Where a note is: `HH:MM:SS`, or "after the meeting".
fn note_time(note: &Note) -> String {
    note.at
        .map_or_else(|| "after the meeting".to_string(), clock)
}

/// `[HH:MM:SS] Speaker: text` per passage, after the notice and the
/// notes.
fn text(meeting: &SavedMeeting) -> String {
    let mut out = format!("{MACHINE_GENERATED}\n\n");
    if !meeting.notes.is_empty() {
        out.push_str("Notes:\n");
        for note in &meeting.notes {
            out.push_str(&format!("[{}] {}\n", note_time(note), note.text));
        }
        out.push_str("\nTranscript:\n");
    }
    for passage in meeting.passages() {
        out.push_str(&format!(
            "[{}] {}: {}\n",
            clock(passage.start),
            meeting.speaker_name(passage.speaker),
            readable(&passage.text())
        ));
    }
    out
}

fn markdown(meeting: &SavedMeeting) -> String {
    let title = if meeting.title.is_empty() {
        "Transcript"
    } else {
        &meeting.title
    };
    let mut out = format!(
        "# {title}\n\n- Recorded: {}\n- Duration: {}\n- Transcript: {}\n",
        meeting.created_at.short(),
        clock(meeting.duration()),
        meeting.status.label(),
    );
    if meeting.origin == Origin::Swift {
        out.push_str("- Saved by: the Swift Attune\n");
    }
    out.push_str(&format!("- Generated: {MACHINE_GENERATED}\n"));
    if let Some(Progress::Written(written)) = meeting.progress.as_ref() {
        out.push_str(&written_markdown(meeting, written));
    }
    if !meeting.notes.is_empty() {
        out.push_str("\n## Notes\n\n");
        for note in &meeting.notes {
            out.push_str(&match note.at {
                Some(at) => format!("- {} [{}]\n", note.text, clock(at)),
                None => format!("- {} (after the meeting)\n", note.text),
            });
        }
    }
    out.push_str("\n## Transcript\n");
    for passage in meeting.passages() {
        out.push_str(&format!(
            "\n**{}** · {}\n\n{}\n",
            meeting.speaker_name(passage.speaker),
            clock(passage.start),
            readable(&passage.text())
        ));
    }
    out
}

/// What is missing from a long meeting's outcomes, if anything, as a
/// quote; then the summary's written sections, then every outcome by kind.
/// The sections the summary fills from the outcomes are left to the
/// outcomes, so nothing is listed twice.
fn written_markdown(meeting: &SavedMeeting, written: &Written) -> String {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let mut out = String::new();
    if let Some(missing) = &written.missing {
        out.push_str(&format!("\n> {missing}\n"));
    }
    // The current summary: the last the model wrote, edited or restored.
    let sections: Vec<(&str, &str)> = meeting
        .summary()
        .map_or(&[][..], |s| &s.sections[..])
        .iter()
        .filter_map(|section| match &section.body {
            SectionBody::Written(text) => Some((section.title.as_str(), text.as_str())),
            SectionBody::Outcomes(_) => None,
        })
        .collect();
    if !sections.is_empty() {
        out.push_str("\n## Summary\n");
        for (title, text) in sections {
            out.push_str(&format!("\n### {title}\n\n{}\n", named(text.trim())));
        }
    }
    let groups = written.groups();
    if !groups.is_empty() {
        out.push_str("\n## Outcomes\n");
        for (kind, outcomes) in groups {
            out.push_str(&format!("\n### {}\n\n", kind.group_title()));
            for outcome in outcomes {
                out.push_str(&format!("{}\n", outcome_line(outcome, &named)));
            }
        }
    }
    out
}

/// `- [ ] Send the contract — Ada (by Friday)` for an action item (`[x]`
/// once done); `- The pilot
/// starts in May [00:01:05]` for the others, which point back to the
/// transcript.
pub fn outcome_line(outcome: &Outcome, named: &dyn Fn(&str) -> String) -> String {
    match outcome_parts(outcome, named) {
        (Some(done), text) => format!("- [{}] {text}", if done { "x" } else { " " }),
        (None, text) => format!("- {text}"),
    }
}

/// An outcome's line without its list mark: whether an action item is
/// done, and the title with who, by when or where it was said.
fn outcome_parts(outcome: &Outcome, named: &dyn Fn(&str) -> String) -> (Option<bool>, String) {
    let title = named(&outcome.title);
    if outcome.kind == OutcomeKind::ActionItem {
        let who = outcome
            .owner
            .as_deref()
            .map(|owner| format!(" — {}", named(owner)))
            .unwrap_or_default();
        let when = match &outcome.due {
            Some(Due::Said(words)) => format!(" ({words})"),
            Some(Due::On(day)) => format!(" (due {day})"),
            None => String::new(),
        };
        return (Some(outcome.done), format!("{title}{who}{when}"));
    }
    let text = match outcome.evidence.first() {
        Some(start) => format!("{title} [{}]", clock(*start)),
        None => title,
    };
    (None, text)
}

/// The outcomes as Copy puts them on the clipboard: the meeting's title
/// and `day`, then each
/// kind's title and its outcomes, the removed left out.
pub fn outcomes_markdown(meeting: &SavedMeeting, written: &Written, day: &str) -> String {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let mut blocks = vec![format!("**{} — {day}**", meeting.display_title())];
    for (kind, outcomes) in written.groups() {
        let mut block = kind.group_title().to_string();
        for outcome in outcomes {
            block.push('\n');
            block.push_str(&outcome_line(outcome, &named));
        }
        blocks.push(block);
    }
    blocks.join("\n\n") + "\n"
}

/// The same as HTML, for apps that paste formatted text: a done action
/// item ☑, an open one ☐.
pub fn outcomes_html(meeting: &SavedMeeting, written: &Written, day: &str) -> String {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let bold = |text: &str| format!("<p><b>{}</b></p>", escape_html(text));
    let mut out = bold(&format!("{} — {day}", meeting.display_title()));
    for (kind, outcomes) in written.groups() {
        out.push_str(&bold(kind.group_title()));
        out.push_str(&outcomes_list_html(outcomes.into_iter(), &named));
    }
    out
}

/// A summary version as Copy puts it on the clipboard: the meeting's title
/// and `day`, then each section of `version` under its title. A section
/// listing outcomes shows the live outcomes of its kind in `written` (none
/// when the outcomes are not written); an empty section is left out.
pub fn summary_markdown(
    meeting: &SavedMeeting,
    version: &SummaryVersion,
    written: Option<&Written>,
    day: &str,
) -> String {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let mut blocks = vec![format!("# {} — {day}", meeting.display_title())];
    for section in &version.sections {
        let body = match &section.body {
            SectionBody::Written(text) => named(text.trim()),
            SectionBody::Outcomes(kind) => written
                .into_iter()
                .flat_map(|w| w.of_kind(kind))
                .map(|o| outcome_line(o, &named))
                .collect::<Vec<_>>()
                .join("\n"),
        };
        if body.is_empty() {
            continue;
        }
        blocks.push(match section.title.is_empty() {
            true => body,
            false => format!("## {}\n\n{body}", section.title),
        });
    }
    blocks.join("\n\n") + "\n"
}

/// The same as HTML: the title and day as a heading, each section's title
/// a heading, the model's Markdown as paragraphs, lists and bold, a done
/// action item ☑, an open one ☐.
pub fn summary_html(
    meeting: &SavedMeeting,
    version: &SummaryVersion,
    written: Option<&Written>,
    day: &str,
) -> String {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let mut out = format!(
        "<h2>{}</h2>",
        escape_html(&format!("{} — {day}", meeting.display_title()))
    );
    for section in &version.sections {
        let body = match &section.body {
            SectionBody::Written(text) => markdown_html(&named(text.trim())),
            SectionBody::Outcomes(kind) => {
                outcomes_list_html(written.into_iter().flat_map(|w| w.of_kind(kind)), &named)
            }
        };
        if body.is_empty() {
            continue;
        }
        if !section.title.is_empty() {
            out.push_str(&format!("<h3>{}</h3>", escape_html(&section.title)));
        }
        out.push_str(&body);
    }
    out
}

/// How much of the summary a recap keeps: this many sentences or bullets
/// of its first written section.
const RECAP_ITEMS: usize = 3;

/// A short recap as Copy puts it on the clipboard: the meeting's title and
/// `day`, the first written section of `version` cut to
/// [`RECAP_ITEMS`] sentences or bullets, then every outcome group with its
/// owners and due dates, as [`outcomes_markdown`] lists them.
pub fn recap_markdown(
    meeting: &SavedMeeting,
    version: &SummaryVersion,
    written: Option<&Written>,
    day: &str,
) -> String {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let mut blocks = vec![format!("# {} — {day}", meeting.display_title())];
    let short = recap_summary(version);
    if !short.is_empty() {
        blocks.push(format!("## Summary\n\n{}", named(&short)));
    }
    for (kind, outcomes) in written.map(Written::groups).unwrap_or_default() {
        let lines: Vec<String> = outcomes
            .into_iter()
            .map(|o| outcome_line(o, &named))
            .collect();
        blocks.push(format!("## {}\n\n{}", kind.group_title(), lines.join("\n")));
    }
    blocks.join("\n\n") + "\n"
}

/// The same as HTML.
pub fn recap_html(
    meeting: &SavedMeeting,
    version: &SummaryVersion,
    written: Option<&Written>,
    day: &str,
) -> String {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let mut out = format!(
        "<h2>{}</h2>",
        escape_html(&format!("{} — {day}", meeting.display_title()))
    );
    let short = recap_summary(version);
    if !short.is_empty() {
        out.push_str(&format!(
            "<h3>Summary</h3>{}",
            markdown_html(&named(&short))
        ));
    }
    for (kind, outcomes) in written.map(Written::groups).unwrap_or_default() {
        out.push_str(&format!("<h3>{}</h3>", escape_html(kind.group_title())));
        out.push_str(&outcomes_list_html(outcomes.into_iter(), &named));
    }
    out
}

/// The first written section of `version` with text, cut to
/// [`RECAP_ITEMS`] bullets when it is a list, else to that many sentences.
fn recap_summary(version: &SummaryVersion) -> String {
    let Some(text) = version.sections.iter().find_map(|s| match &s.body {
        SectionBody::Written(text) if !text.trim().is_empty() => Some(text.trim()),
        _ => None,
    }) else {
        return String::new();
    };
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && heading(l).is_none())
        .collect();
    if lines.first().is_some_and(|l| bullet(l).is_some()) {
        return lines
            .iter()
            .filter(|l| bullet(l).is_some())
            .take(RECAP_ITEMS)
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
    }
    let prose = lines.join(" ");
    let mut end = prose.len();
    let mut seen = 0;
    let chars: Vec<(usize, char)> = prose.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        if matches!(chars[i].1, '.' | '!' | '?') {
            let mut j = i + 1;
            while j < chars.len() && matches!(chars[j].1, '"' | '\'' | ')' | ']' | '\u{201D}' | '*')
            {
                j += 1;
            }
            if j == chars.len() || chars[j].1 == ' ' {
                seen += 1;
                if seen == RECAP_ITEMS {
                    end = if j < chars.len() {
                        chars[j].0
                    } else {
                        prose.len()
                    };
                    break;
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    prose[..end].to_string()
}

/// The text after a Markdown heading mark (`#` to `######` and a space),
/// or `None`.
fn heading(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    (1..=6)
        .contains(&hashes)
        .then(|| line[hashes..].strip_prefix(' '))
        .flatten()
        .map(str::trim)
}

/// The text after a list mark (`-`, `*` or `•` and a space), or `None`.
fn bullet(line: &str) -> Option<&str> {
    ['-', '*', '•']
        .iter()
        .find_map(|mark| line.strip_prefix(*mark))
        .and_then(|rest| rest.strip_prefix(' '))
        .map(str::trim)
}

/// A list of outcomes as `<ul>`, empty when there are none.
fn outcomes_list_html<'a>(
    outcomes: impl Iterator<Item = &'a Outcome>,
    named: &dyn Fn(&str) -> String,
) -> String {
    let items: String = outcomes
        .map(|outcome| {
            let (done, text) = outcome_parts(outcome, named);
            let mark = match done {
                Some(true) => "☑ ",
                Some(false) => "☐ ",
                None => "",
            };
            format!("<li>{mark}{}</li>", escape_html(&text))
        })
        .collect();
    match items.is_empty() {
        true => items,
        false => format!("<ul>{items}</ul>"),
    }
}

/// The model's Markdown as HTML: paragraphs, `-`, `*` and `•` lists, `#`
/// headings (`<h4>`) and `**bold**`; everything else is text, escaped.
fn markdown_html(markdown: &str) -> String {
    let mut out = String::new();
    let mut in_list = false;
    let mut paragraph: Vec<&str> = Vec::new();
    let flush = |out: &mut String, paragraph: &mut Vec<&str>| {
        if !paragraph.is_empty() {
            out.push_str(&format!("<p>{}</p>", inline_html(&paragraph.join(" "))));
            paragraph.clear();
        }
    };
    for line in markdown.lines().map(str::trim) {
        let item = bullet(line);
        if item.is_none() && in_list {
            out.push_str("</ul>");
            in_list = false;
        }
        if line.is_empty() {
            flush(&mut out, &mut paragraph);
        } else if let Some(item) = item {
            flush(&mut out, &mut paragraph);
            if !in_list {
                out.push_str("<ul>");
                in_list = true;
            }
            out.push_str(&format!("<li>{}</li>", inline_html(item)));
        } else if let Some(title) = heading(line) {
            flush(&mut out, &mut paragraph);
            if !title.is_empty() {
                out.push_str(&format!(
                    "<h4>{}</h4>",
                    escape_html(&title.replace("**", ""))
                ));
            }
        } else {
            paragraph.push(line);
        }
    }
    flush(&mut out, &mut paragraph);
    if in_list {
        out.push_str("</ul>");
    }
    out
}

/// A line's text escaped, with each `**…**` pair bold; an unpaired `**`
/// stays as written.
fn inline_html(text: &str) -> String {
    let parts: Vec<&str> = text.split("**").collect();
    if parts.len().is_multiple_of(2) {
        return escape_html(text);
    }
    parts
        .iter()
        .enumerate()
        .map(|(i, part)| match i % 2 {
            1 => format!("<b>{}</b>", escape_html(part)),
            _ => escape_html(part),
        })
        .collect()
}

/// The outcomes as a spreadsheet reads them: a header, then a row per
/// outcome shown, grouped as the tab shows them, with its kind, title,
/// owner, due date (`2026-11-14`, counted from `meeting_day` when said as
/// a day, else the words as said), whether an action item is done, and
/// the time of its first evidence (empty for a note added after the
/// meeting). RFC 4180, every cell quoted, rows ending CRLF; a byte order
/// mark first, so Excel reads it as UTF-8; and a cell that would start
/// with `=`, `+`, `-`, `@`, a tab or a carriage return starts with `'`
/// instead, so a spreadsheet shows it as text rather than running it as a
/// formula (OWASP's CSV injection advice).
pub fn outcomes_csv(meeting: &SavedMeeting, written: &Written, meeting_day: Day) -> String {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let mut rows = vec![["Kind", "Title", "Owner", "Due", "Done", "Said at"].map(String::from)];
    for outcome in written.groups().into_iter().flat_map(|(_, items)| items) {
        let action = outcome.kind == OutcomeKind::ActionItem;
        let due = match (&outcome.due, outcome.due_day(meeting_day)) {
            (_, Some(day)) => day.to_string(),
            (Some(due), None) => due.to_string(),
            (None, None) => String::new(),
        };
        rows.push([
            outcome.kind.label().to_string(),
            named(&outcome.title),
            outcome.owner.as_deref().map(named).unwrap_or_default(),
            due,
            match (action, outcome.done) {
                (false, _) => String::new(),
                (true, true) => "yes".into(),
                (true, false) => "no".into(),
            },
            outcome
                .evidence
                .first()
                .map(|at| clock(*at))
                .unwrap_or_default(),
        ]);
    }
    let mut out = String::from("\u{FEFF}");
    for row in rows {
        let cells: Vec<String> = row.iter().map(|cell| csv_cell(cell)).collect();
        out.push_str(&cells.join(","));
        out.push_str("\r\n");
    }
    out
}

/// One CSV cell: quoted, its quotes doubled, and a leading formula
/// character made text with `'`.
fn csv_cell(text: &str) -> String {
    let guarded = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{text}")
    } else {
        text.to_string()
    };
    format!("\"{}\"", guarded.replace('"', "\"\""))
}

/// An action item as a reminder in Reminders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reminder {
    /// The action item's title, speakers by name.
    pub title: String,
    /// Who took it on, the due date as said when it names no one date, and
    /// the meeting it came from.
    pub notes: String,
    /// The date it is due, counted from `meeting_day` when said.
    pub due: Option<Day>,
}

/// `outcome`, an action item of `meeting` held on `meeting_day`, as a
/// reminder: its title; in the notes its owner, its due date as said when
/// that names no one date, and the meeting's title and day; its due date.
pub fn reminder(meeting: &SavedMeeting, outcome: &Outcome, meeting_day: Day) -> Reminder {
    let named = |text: &str| with_names(text, |s| meeting.speaker_name(Some(s)));
    let due = outcome.due_day(meeting_day);
    let mut notes = Vec::new();
    if let Some(owner) = &outcome.owner {
        notes.push(format!("Owner: {}", named(owner)));
    }
    if let (Some(said), None) = (&outcome.due, due) {
        notes.push(format!("Due: {said}"));
    }
    notes.push(format!(
        "From the meeting \u{201C}{}\u{201D}, {meeting_day}",
        meeting.display_title()
    ));
    Reminder {
        title: named(&outcome.title),
        notes: notes.join("\n"),
        due,
    }
}

/// Safe in element text and in quoted attributes.
fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[derive(Serialize)]
struct JsonMeeting<'a> {
    id: String,
    title: &'a str,
    created_at: String,
    duration: StreamTime,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<&'a str>,
    saved_by: &'static str,
    notice: &'static str,
    /// The person's notes, as `notes.json` keeps them; left out when none.
    #[serde(skip_serializing_if = "<[Note]>::is_empty")]
    notes: &'a [Note],
    passages: Vec<JsonPassage>,
}

#[derive(Serialize)]
struct JsonPassage {
    id: u64,
    speaker: String,
    start: StreamTime,
    end: StreamTime,
    text: String,
}

fn json(meeting: &SavedMeeting) -> String {
    let (status, failure) = match &meeting.status {
        Status::Recording => ("recording", None),
        Status::Interrupted => ("interrupted", None),
        Status::Live => ("live", None),
        Status::Final => ("final", None),
        Status::Failed(reason) => ("failed", Some(reason.as_str())),
    };
    let document = JsonMeeting {
        id: meeting.id.0.to_string(),
        title: &meeting.title,
        created_at: meeting.created_at.to_string(),
        duration: meeting.duration(),
        status,
        failure,
        saved_by: match meeting.origin {
            Origin::Attune => "attune",
            Origin::Swift => "swift-attune",
        },
        notice: MACHINE_GENERATED,
        notes: &meeting.notes,
        passages: meeting
            .passages()
            .into_iter()
            .map(|passage| JsonPassage {
                id: passage.id.0.0,
                speaker: meeting.speaker_name(passage.speaker),
                start: passage.start,
                end: passage.end,
                text: passage.text(),
            })
            .collect(),
    };
    // Plain data with string keys always serializes.
    let mut out = serde_json::to_string_pretty(&document).unwrap_or_default();
    out.push('\n');
    out
}
