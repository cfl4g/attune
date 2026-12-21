# Synthetic Swift Attune packages

Made by hand in the shape the Swift Attune's `JSONEncoder` writes
`session.json` (`MeetingSessionRecord`, schema 3: pretty-printed, sorted keys,
ISO 8601 dates, upper-case UUIDs). The people, words and IDs are invented; no
real meeting is in this folder.

- `Launch sync 21.10.2026 09.00`: four turns stored out of order, one without
  an ID (as older transcripts had), a correction that changes a turn's text
  and its participant, and a voice with no participant ("Speaker 3").
- `Pricing call 04.11.2026 14.00`: what the Swift app wrote about a meeting:
  the Live Map's topics, loops (open, parked, closed), a theme and the
  agenda's progress, outcomes (one cites
  a live turn the final pass replaced, through `evidenceReplacements`; one was
  removed by the person; one cites a turn that is gone), two summaries (the
  latest with a layout and a section the model added), a built-in meeting type
  (Sales call), an agenda, a Project, Participant References (a merged one, and
  one for a participant who never spoke), and fillers and a repeated word in
  the transcript.
