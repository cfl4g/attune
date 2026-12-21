//! The agenda in a calendar invite's notes, for From Calendar on the
//! new-meeting screen: [`agenda`] reads the notes as text (HTML notes,
//! which some calendars keep, as their text), drops what a meeting service
//! adds (the Teams, Zoom and Google Meet join blocks, dial-in numbers,
//! links) and the greeting and sign-off around a message, and takes one
//! topic per item of the structure the person wrote:
//!
//! - After a line that names the agenda ("Agenda", "Dagsorden:"), only
//!   what follows it counts, and only its first block: the list under it,
//!   the headings under it, or its run of plain lines up to a blank line.
//! - Without one, two or more headings are the topics (a heading per item
//!   with its text under it); else the outermost items of the lists; else
//!   every plain line, one topic each.
//!
//! A topic loses its list marker, a time in front ("10:00–10:15",
//! "kl. 9.30") and a duration after it ("(15 min)"), as the agenda field
//! needs only what is discussed. Nested items are details of the one above
//! and are left out. [`AgendaItem::agenda`] then numbers the topics, cut
//! to its limits. Everything here is local: the notes are read, never
//! kept or sent (ADR 0004).

use crate::meeting::AgendaItem;

const MAX_NOTES_BYTES: usize = 64 * 1024;
const MAX_LIST_DEPTH: usize = 16;

/// The agenda the invite's `notes` hold, numbered; empty when they hold
/// none.
pub fn agenda(notes: &str) -> Vec<AgendaItem> {
    let notes = &notes[..notes.floor_char_boundary(notes.len().min(MAX_NOTES_BYTES))];
    let text = if looks_like_html(notes) {
        html_text(notes)
    } else {
        notes.to_string()
    };
    let drafts: Vec<(String, &str)> = topics(&lines(&text))
        .into_iter()
        .map(|topic| (topic, ""))
        .collect();
    AgendaItem::agenda(&drafts)
}

/// A line of the notes, as the agenda reads it.
#[derive(Debug)]
enum Line {
    /// Empty, a separator, or a meeting service's line.
    Blank,
    /// Names the agenda: what follows is it.
    Label,
    Heading(String),
    /// A list item, indented this many columns.
    Item(usize, String),
    /// Plain text, indented this many columns.
    Plain(usize, String),
    /// "Best regards", "Med venlig hilsen": the message ends.
    SignOff,
}

/// The topics, in order, from the notes' lines.
fn topics(lines: &[Line]) -> Vec<String> {
    let label = lines.iter().position(|l| matches!(l, Line::Label));
    let start = label.map_or(0, |at| at + 1);
    let end = lines[start..]
        .iter()
        .position(|l| matches!(l, Line::SignOff))
        .map_or(lines.len(), |at| start + at);
    let section = &lines[start..end];
    if label.is_some() {
        return first_block(section);
    }
    let headings = headings(section);
    if headings.len() >= 2 {
        return headings;
    }
    let items: Vec<(usize, &String)> = section
        .iter()
        .filter_map(|l| match l {
            Line::Item(indent, text) => Some((*indent, text)),
            _ => None,
        })
        .collect();
    if !items.is_empty() {
        return outermost(&items);
    }
    section
        .iter()
        .filter_map(|l| match l {
            Line::Heading(text) | Line::Plain(_, text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The block that starts at the first line with text: a list (its
/// outermost items, up to the first line outside it), headings (every one
/// in the section), or plain lines (up to a blank line).
fn first_block(section: &[Line]) -> Vec<String> {
    let Some(first) = section.iter().position(|l| !matches!(l, Line::Blank)) else {
        return Vec::new();
    };
    match &section[first] {
        Line::Item(base, _) => {
            let mut items = Vec::new();
            for line in &section[first..] {
                match line {
                    Line::Item(indent, text) => items.push((*indent, text)),
                    // A wrapped line or note under an item.
                    Line::Plain(indent, _) if indent > base => {}
                    Line::Blank => {}
                    _ => break,
                }
            }
            outermost(&items)
        }
        Line::Heading(_) => headings(section),
        _ => section[first..]
            .iter()
            .map_while(|l| match l {
                Line::Plain(_, text) => Some(text.clone()),
                _ => None,
            })
            .collect(),
    }
}

fn headings(section: &[Line]) -> Vec<String> {
    section
        .iter()
        .filter_map(|l| match l {
            Line::Heading(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The items at the smallest indent: the others are details under them.
fn outermost(items: &[(usize, &String)]) -> Vec<String> {
    let least = items.iter().map(|(indent, _)| *indent).min().unwrap_or(0);
    items
        .iter()
        .filter(|(indent, _)| *indent == least)
        .map(|(_, text)| (*text).clone())
        .collect()
}

/// The notes' lines, each read once.
fn lines(text: &str) -> Vec<Line> {
    let mut out = Vec::new();
    // A Zoom invitation's "Topic:" and "Time:" are the event's own.
    let mut zoom = false;
    for raw in text.lines() {
        let line: String = raw
            .chars()
            .filter(|c| !is_invisible(*c))
            .map(|c| if c == '\u{a0}' { ' ' } else { c })
            .collect();
        let indent = indent_of(&line);
        let trimmed = line.trim();
        let lower = trimmed.to_lowercase();
        if lower.contains("zoom meeting") || lower.contains("zoom-møde") {
            zoom = true;
        }
        if trimmed.is_empty()
            || is_separator(trimmed)
            || is_join_line(&lower)
            || (zoom && is_zoom_detail(&lower))
        {
            out.push(Line::Blank);
            continue;
        }
        let text = without_links(trimmed);
        if text.is_empty() {
            out.push(Line::Blank);
            continue;
        }
        out.extend(read_line(indent, &text));
    }
    out
}

/// One line with text: what it is, and for an agenda label with text
/// after it ("Agenda: budget"), that text as a line of its own.
fn read_line(indent: usize, text: &str) -> Vec<Line> {
    if let Some((name, rest)) = text.split_once(':')
        && is_label(name)
    {
        let rest = rest.trim();
        if rest.is_empty() {
            return vec![Line::Label];
        }
        return vec![Line::Label, Line::Plain(indent, topic(rest))];
    }
    if is_label(text) {
        return vec![Line::Label];
    }
    if is_sign_off(text) {
        return vec![Line::SignOff];
    }
    if is_greeting(text) {
        return vec![Line::Blank];
    }
    if let Some(rest) = markdown_heading(text) {
        return vec![Line::Heading(topic(rest))];
    }
    if let Some(rest) = list_item(text) {
        let topic = topic(rest);
        return if topic.is_empty() {
            vec![Line::Blank]
        } else {
            vec![Line::Item(indent, topic)]
        };
    }
    if let Some(inner) = bold_line(text) {
        return vec![Line::Heading(topic(inner))];
    }
    if let Some(head) = text.strip_suffix(':')
        && head.split_whitespace().count() <= 6
    {
        return vec![Line::Heading(topic(head))];
    }
    let topic = topic(text);
    if topic.is_empty() {
        vec![Line::Blank]
    } else {
        vec![Line::Plain(indent, topic)]
    }
}

/// A topic as the agenda field shows it: no time in front, no duration
/// after, no emphasis marks or trailing colon, one space between words.
fn topic(text: &str) -> String {
    let text = text.trim();
    let text = text
        .strip_prefix("[ ]")
        .or_else(|| text.strip_prefix("[x]"))
        .or_else(|| text.strip_prefix("[X]"))
        .unwrap_or(text);
    let text = unwrap_emphasis(text.trim());
    let text = without_time(text);
    let text = without_duration(text);
    let text = text.trim().trim_end_matches(':').trim();
    let text = unwrap_emphasis(text);
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

const LABELS: &[&str] = &[
    "agenda",
    "agenda points",
    "agenda items",
    "proposed agenda",
    "meeting agenda",
    "dagsorden",
    "agendapunkter",
    "punkter",
    "program",
    "programme",
];

fn is_label(text: &str) -> bool {
    let name = text
        .trim()
        .trim_start_matches('#')
        .trim()
        .trim_matches(|c| c == '*' || c == '_' || c == ':')
        .trim()
        .to_lowercase();
    LABELS.contains(&name.as_str())
}

const SIGN_OFFS: &[&str] = &[
    "best",
    "best regards",
    "kind regards",
    "warm regards",
    "regards",
    "br",
    "thanks",
    "thank you",
    "many thanks",
    "cheers",
    "see you",
    "see you there",
    "talk soon",
    "mvh",
    "vh",
    "kh",
    "hilsen",
    "venlig hilsen",
    "med venlig hilsen",
    "venlige hilsner",
    "bedste hilsner",
    "de bedste hilsner",
    "tak",
    "på forhånd tak",
    "vi ses",
];

fn is_sign_off(text: &str) -> bool {
    let words = text
        .trim_end_matches(|c: char| c == ',' || c == '.' || c == '!' || c.is_whitespace())
        .to_lowercase();
    SIGN_OFFS.contains(&words.as_str())
}

const GREETINGS: &[&str] = &[
    "hi", "hello", "hey", "dear", "hej", "hejsa", "kære", "goddag", "morning",
];

/// "Hi all,", "Kære alle": a short line opening the message.
fn is_greeting(text: &str) -> bool {
    let first = text
        .split(|c: char| c.is_whitespace() || c == ',' || c == '!')
        .next()
        .unwrap_or("")
        .to_lowercase();
    let short = text.split_whitespace().count() <= 4;
    GREETINGS.contains(&first.as_str()) && (short || text.ends_with(',') || text.ends_with('!'))
}

fn markdown_heading(text: &str) -> Option<&str> {
    let rest = text.trim_start_matches('#');
    (rest.len() < text.len() && text.len() - rest.len() <= 6 && rest.starts_with(' '))
        .then(|| rest.trim())
}

/// `**Budget**` or `__Budget__` alone on its line.
fn bold_line(text: &str) -> Option<&str> {
    ["**", "__"].iter().find_map(|mark| {
        let inner = text.strip_prefix(mark)?.strip_suffix(mark)?;
        (!inner.is_empty() && !inner.contains(mark)).then_some(inner)
    })
}

fn unwrap_emphasis(text: &str) -> &str {
    bold_line(text).unwrap_or(text)
}

/// Bullets as typed and as mail and calendar apps write them.
const BULLETS: &[char] = &[
    '-', '*', '+', '•', '◦', '▪', '▫', '‣', '·', '–', '—', '○', '●', '■', '□', '➢', '►', '→', '✓',
];

/// The text after a list marker: a bullet, a number or letter with `.` or
/// `)`, `(1)`, or Outlook's `o` for a nested bullet; each followed by
/// space.
fn list_item(text: &str) -> Option<&str> {
    let mut chars = text.char_indices();
    let (_, first) = chars.next()?;
    let after = |at: usize| {
        let rest = &text[at..];
        rest.starts_with(char::is_whitespace).then(|| rest.trim())
    };
    if BULLETS.contains(&first) {
        return after(first.len_utf8());
    }
    if first == 'o' && (text.starts_with("o\t") || text.starts_with("o  ")) {
        return after(1);
    }
    let body = text.strip_prefix('(').unwrap_or(text);
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    let marker = match digits {
        1 | 2 => digits,
        0 if body.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && body[1..].starts_with(['.', ')']) =>
        {
            1
        }
        _ => return None,
    };
    let close = body[marker..].chars().next()?;
    if !(close == '.' || close == ')') {
        return None;
    }
    let offset = text.len() - body.len() + marker + 1;
    after(offset)
}

/// "10:00", "9.30", "10:00–10:15", "kl. 9", each with what separates it
/// from the topic, taken from the front; the text unchanged when no time
/// starts it or nothing follows the time.
fn without_time(text: &str) -> &str {
    let lower = text.to_lowercase();
    let mut rest = text;
    let mut said_kl = false;
    for prefix in ["kl. ", "kl "] {
        if lower.starts_with(prefix) {
            rest = &text[prefix.len()..];
            said_kl = true;
            break;
        }
    }
    let Some(after) = clock_time(rest, said_kl) else {
        return text;
    };
    let mut after = after.trim_start();
    if let Some(dash) = after.strip_prefix(['-', '–', '—'])
        && let Some(end) = clock_time(dash.trim_start(), false)
    {
        after = end;
    }
    let topic = after.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | '|' | '·')
    });
    if topic.is_empty() { text } else { topic }
}

/// The text after a clock time at its start ("9:30", "10.00"; after
/// "kl." an hour alone), if one starts it.
fn clock_time(text: &str, hour_alone: bool) -> Option<&str> {
    let hours = text.chars().take_while(char::is_ascii_digit).count();
    if !(1..=2).contains(&hours) {
        return None;
    }
    let rest = &text[hours..];
    if let Some(minutes) = rest.strip_prefix([':', '.'])
        && minutes.len() >= 2
        && minutes.as_bytes()[..2].iter().all(u8::is_ascii_digit)
        && !minutes[2..].starts_with(|c: char| c.is_ascii_digit())
    {
        return Some(&minutes[2..]);
    }
    (hour_alone && rest.starts_with(char::is_whitespace)).then_some(rest)
}

/// Units a duration after a topic is said in.
const UNITS: &[&str] = &[
    "m", "min", "mins", "minute", "minutes", "minut", "minutter", "h", "hr", "hrs", "hour",
    "hours", "t", "time", "timer",
];

/// The text without "(15 min)" or "[1 h]" at its end.
fn without_duration(text: &str) -> &str {
    let text = text.trim_end();
    let Some(close) = text.chars().last().filter(|c| *c == ')' || *c == ']') else {
        return text;
    };
    let open = if close == ')' { '(' } else { '[' };
    let Some(at) = text.rfind(open) else {
        return text;
    };
    let inside = text[at + 1..text.len() - 1].trim().to_lowercase();
    let number = inside
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',' || *c == '½')
        .count();
    let unit = inside[inside
        .char_indices()
        .nth(number)
        .map_or(inside.len(), |(i, _)| i)..]
        .trim();
    if number > 0 && UNITS.contains(&unit) {
        text[..at].trim_end()
    } else {
        text
    }
}

/// Characters that only steer how text is drawn: zero-width spaces and
/// joiners, direction marks (Google's dial-in numbers carry them), the
/// byte order mark.
fn is_invisible(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{feff}')
}

/// Leading spaces, a tab counting four.
fn indent_of(line: &str) -> usize {
    line.chars()
        .take_while(|c| c.is_whitespace())
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// A rule drawn with punctuation: `____`, `---`, `* * *`, Google's
/// `-::~:~::~-`.
fn is_separator(text: &str) -> bool {
    let marks = text.chars().filter(|c| !c.is_whitespace()).count();
    marks >= 3
        && text.chars().all(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '_' | '-' | '=' | '~' | ':' | '*' | '.' | '─' | '—' | '–' | '#'
                )
        })
}

/// Where meetings are joined: a line naming one is the service's.
const HOSTS: &[&str] = &[
    "teams.microsoft.com",
    "teams.live.com",
    "microsoft.com/microsoft-teams",
    "aka.ms/jointeamsmeeting",
    "zoom.us/",
    "zoom.com/",
    "meet.google.com",
    "tel.meet/",
    "support.google.com/a/users",
    "webex.com",
    "gotomeeting.com",
    "whereby.com",
];

/// What the meeting services write, in English and Danish, as the line
/// starts.
const JOIN_STARTS: &[&str] = &[
    "microsoft teams need help",
    "join the meeting",
    "join on your computer",
    "join on a video conferencing device",
    "join with a video conferencing device",
    "join on the web",
    "join zoom meeting",
    "join by sip",
    "join by h.323",
    "join with google meet",
    "join by phone",
    "click here to join",
    "meeting id",
    "meeting password",
    "passcode",
    "password:",
    "pin:",
    "download teams",
    "learn more about meet",
    "learn more |",
    "meeting options",
    "for organizers",
    "need help",
    "dial in",
    "dial-in",
    "dial by your location",
    "find a local number",
    "find your local number",
    "phone conference id",
    "conference id",
    "reset dial-in pin",
    "tenant key",
    "video id",
    "one tap mobile",
    "or dial",
    "more phone numbers",
    "please do not edit this section",
    "invitation from google calendar",
    "deltag på din computer",
    "deltag i mødet",
    "deltag på internettet",
    "deltag på nettet",
    "deltag med en videokonferenceenhed",
    "deltag med google meet",
    "deltag via telefon",
    "deltag i zoom-møde",
    "klik her for at deltage",
    "møde-id",
    "mødeadgangskode",
    "adgangskode",
    "pin-kode",
    "få mere at vide",
    "mødeindstillinger",
    "for arrangører",
    "brug for hjælp",
    "ring ind",
    "eller ring",
    "find et lokalt nummer",
    "find dit lokale nummer",
    "telefonkonference-id",
    "nulstil pin",
    "lejernøgle",
    "video-id",
    "flere telefonnumre",
    "få flere oplysninger om meet",
    "rediger ikke dette afsnit",
];

/// What the meeting services write as a whole line, which as the start of
/// one could be a topic ("Microsoft Teams rollout").
const JOIN_LINES: &[&str] = &[
    "microsoft teams",
    "microsoft teams meeting",
    "microsoft teams-møde",
    "learn more",
    "more info",
    "need help",
    "få mere at vide",
];

/// A line a meeting service wrote: a join link, its codes, a dial-in
/// number, or one of its phrases.
fn is_join_line(lower: &str) -> bool {
    if HOSTS.iter().any(|host| lower.contains(host)) || is_dial_in(lower) {
        return true;
    }
    let text = lower.trim_start_matches(|c: char| BULLETS.contains(&c) || c.is_whitespace());
    let whole = without_links(text);
    let whole = whole
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '.' | ':' | '!' | '?' | '|'));
    JOIN_LINES.contains(&whole)
        || JOIN_STARTS.iter().any(|start| text.starts_with(start))
        || text.contains("inviting you to a scheduled zoom meeting")
        || text.contains("inviterer dig til et planlagt zoom-møde")
}

/// Zoom's "Topic:" and "Time:" lines, in English and Danish.
fn is_zoom_detail(lower: &str) -> bool {
    ["topic:", "time:", "emne:", "tidspunkt:"]
        .iter()
        .any(|key| lower.starts_with(key))
}

/// A phone number to dial in: `+` and seven or more digits, a number
/// with `,,` (dial, wait, enter the code), or a code ending in `#`.
fn is_dial_in(lower: &str) -> bool {
    if lower.contains(",,") {
        return true;
    }
    let digits_from = |at: usize| {
        lower[at..]
            .chars()
            .take_while(|c| c.is_ascii_digit() || matches!(c, ' ' | '-' | '(' | ')' | '.'))
            .filter(char::is_ascii_digit)
            .count()
    };
    let plus = lower.match_indices('+').any(|(at, _)| {
        lower[at + 1..].starts_with(|c: char| c.is_ascii_digit()) && digits_from(at + 1) >= 7
    });
    let code =
        lower.trim_end().ends_with('#') && lower.chars().filter(char::is_ascii_digit).count() >= 6;
    plus || code
}

/// The line without links: `<https://…>` after a link's text, as mail
/// apps write it, and bare addresses.
fn without_links(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        let tail = &rest[open + 1..];
        let is_link = ["http://", "https://", "mailto:", "tel:"]
            .iter()
            .any(|scheme| {
                tail.get(..scheme.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
            });
        if is_link {
            let Some(close) = tail.find('>') else {
                break;
            };
            out.push_str(&rest[..open]);
            rest = &tail[close + 1..];
        } else {
            out.push_str(&rest[..=open]);
            rest = tail;
        }
    }
    out.push_str(rest);
    out.split(' ')
        .filter(|word| {
            let lower = word.to_lowercase();
            !["http://", "https://", "www.", "mailto:", "tel:"]
                .iter()
                .any(|scheme| lower.starts_with(scheme))
        })
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string()
}

fn looks_like_html(notes: &str) -> bool {
    let lower = notes.to_lowercase();
    [
        "<br", "<p>", "<p ", "</p>", "<div", "<li", "<ul", "<ol", "<html", "<span", "<b>", "<h1",
        "<h2", "<h3",
    ]
    .iter()
    .any(|tag| lower.contains(tag))
}

/// HTML notes as text: a line per paragraph, break and heading, a `- `
/// item per `<li>` indented by how deep its list is, tags dropped and the
/// common entities read.
fn html_text(html: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        if out.len() >= MAX_NOTES_BYTES {
            rest = "";
            break;
        }
        out.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('>') else {
            rest = &rest[open..];
            break;
        };
        let tag = rest[open + 1..open + close].trim().to_lowercase();
        rest = &rest[open + close + 1..];
        let name: String = tag
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '/')
            .collect();
        match name.as_str() {
            "ul" | "ol" => {
                depth = depth.saturating_add(1);
                out.push('\n');
            }
            "/ul" | "/ol" => {
                depth = depth.saturating_sub(1);
                out.push('\n');
            }
            "li" => {
                out.push('\n');
                out.push_str(&"  ".repeat(depth.saturating_sub(1).min(MAX_LIST_DEPTH)));
                out.push_str("- ");
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => out.push_str("\n# "),
            "br" | "br/" | "p" | "/p" | "div" | "/div" | "/li" | "tr" | "/tr" | "/h1" | "/h2"
            | "/h3" | "/h4" | "/h5" | "/h6" => out.push('\n'),
            _ => {}
        }
    }
    out.push_str(rest);
    entities(&out)
}

fn entities(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let end = tail.find(';').filter(|end| *end <= 8);
        let decoded = end.and_then(|end| {
            let name = &tail[1..end];
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" | "#39" => '\'',
                "nbsp" => ' ',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end))
        });
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agenda_bounds_deeply_nested_html_and_angle_brackets() {
        let mut html = String::new();
        for _ in 0..4000 {
            html.push_str("<ul>");
        }
        for _ in 0..4000 {
            html.push_str("<li>a");
        }
        let items = agenda(&html);
        assert!(items.len() <= 20);

        let line = "<".repeat(25_000);
        let _ = agenda(&line);
    }
}
