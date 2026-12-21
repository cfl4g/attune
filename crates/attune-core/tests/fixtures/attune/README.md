# Synthetic Attune packages

Meeting packages in format version 1 (`meeting.json`, `store::document`),
written by hand with invented words. They are checked in so that every later
version of Attune must still read version 1: the library and CLI tests
read them, and the CLI's golden outputs come from them. Version 2 added the
meeting's language; a version 1 document reads as English
(`tests/store.rs`).

- `0c5e7a1b-…`: "Planning", final transcript, two speakers, the outcomes
  and summary written after its final pass (`outcomes.json`, version 1), and
  two notes typed while it recorded (`notes.json`, version 1, every note at
  its time).
- `7d4b2a90-…`: untitled, live transcript (its final pass not yet run).
