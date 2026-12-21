# Architecture decision records

These records say why Attune is built the way it is: what was decided, what was
measured, and what we gave up. They hold the research behind the project so that the
evidence lives with the code.

Records explain past decisions; they do not bind new ones. Do not read them as part of
normal work: open only the one record for an area, and only when your change would alter a
decision recorded there. A Proposed record decides nothing, and the user's current
instructions override any record. If evidence contradicts a record, say so in the PR and
update the record in the same PR, or add a new record that supersedes it.

[`docs/architecture.md`](../architecture.md) says how the code works today; these records say why. The rules for
working in the repository are in [`AGENTS.md`](../../AGENTS.md).

| No. | Decision | Status |
| --- | --- | --- |
| [0001](0001-rust-and-rune.md) | Attune in Rust with Rune, rather than Swift and SwiftUI | Accepted |
| [0002](0002-hex-by-default.md) | Hex by default | Accepted |
| [0003](0003-smooth-motion.md) | How Hex gets smooth motion, and the UI rules we adopt | Accepted |
| [0004](0004-local-models-only.md) | Local language models only, on a built-in llama.cpp server | Accepted |
| [0005](0005-danish-models.md) | Danish: Nemotron live, stock Whisper turbo for refinement and the final pass | Accepted |
| [0006](0006-speaker-detection.md) | Speaker detection | Proposed |
| [0007](0007-scope-cuts.md) | The features Attune does not have, and how to bring each back | Accepted |

## The shape of a record

Each record starts with a short summary in plain English, then:

- **Status:** Proposed, Accepted, or Superseded by another record, with the date.
- **Context:** the problem and the forces on it.
- **Decision:** what we do.
- **Evidence:** the key numbers and how they were measured.
- **Consequences:** what we gave up, and the open risks.
- **Revisit when:** the events that should reopen the decision.

Keep a record to one or two screens. Cite research by title and date, and code by
repository, file and commit (for example Hex's `src/transcription/engine.rs` at
anomalyco/hex@e8cbeb9). Use only synthetic or public-dataset audio in evidence, never a real
meeting.

## Numbering

Records are numbered in order and never renumbered. To change a decision, set the old
record's status to "Superseded by NNNN" and write the new record; do not rewrite history in
place. Small corrections and new evidence for the same decision may be edited in, with the
date.

## Sources

The records summarise these research notes, written outside the repository:

- *Rune as Attune's frontend, and a Rust core*: two independent research runs, each with
  a working prototype, and a cross-check in which each run judged and reran the other's
  findings (2026-11-08); notes from the closing conversation with the user (2026-11-09).
- *attune-rs plan*, with the decisions taken on 2026-11-08 and 2026-11-09.
- *attune-rs: speaker-detection bake-off* (2026-11-08).
- *Danish speech-to-text for attune-rs* (2026-11-09).

The bake-off's fixtures, scorer and prefix probe are in the repository as `bench/diar`;
the bake-off's own harness is `bench/diar-bakeoff`, and the Danish benchmark's is `bench/danish-asr`.
Merged pull requests that measured something are cited by number.
