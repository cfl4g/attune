# 0004. Local language models only, on a built-in llama.cpp server

**In plain English.** The features that ask a language model about a meeting (the Live Map,
alerts, Map Meeting, outcomes, the summary) use only models that run on this computer. Attune
ships a patched llama.cpp server and runs H2O-Lightning-4B live and Gemma 4 after Stop.
Nothing about a meeting is sent to the cloud. Pi agent sessions, another route to a model,
are not built.

## Status

Accepted, 2026-11-08. Built in PR #7 (`crates/attune-agents`).

## Context

There were two routes to a language model:

- **Pi agent sessions**: start `pi --mode rpc` as a child process and talk JSON over
  stdio.
- **A built-in model server**: start llama.cpp's `llama-server` as a child process and
  send it chat requests.

The plan of 2026-11-08 first carried Pi over. The same day the user cut it: "we are
cutting the pi support for this one. Only local models."

The research on a Rust core had flagged one more question: whether the language model side
used an Apple-only runtime. llama.cpp is portable, so the built-in server fits
[0001](0001-rust-and-rune.md).

## Decision

- Intelligence features use only local models, through one `llama-server` child per app
  (one model resident at a time).
- Live features (Live Map during recording and at Stop, live alerts) run on
  `H2O-Lightning-4B` (`POST /v1/systemone`, Apache-2.0, pinned by revision, size and
  SHA-256). Post-meeting features (Map Meeting, Map Again, import mapping, outcomes,
  summary, title) run on Gemma 4 26B-A4B (recommended) or Gemma 4 E4B, each pinned by
  revision, size and SHA-256.
- The client talks only to loopback addresses. A server the person runs on this computer
  (LM Studio, `llama-server`, Ollama) also works.
- The app bundle carries `llama-server` on Apple silicon. Elsewhere the app uses
  `ATTUNE_LLAMA_SERVER` or a `llama-server` on the `PATH`.
- One request runs at a time. A request someone is waiting for goes before background work.

The details are in [`docs/architecture.md`](../architecture.md), "Local models", and [`AGENTS.md`](../../AGENTS.md), "The language
models".

## Evidence

This was a product decision, not a measured one. The facts that bound it:

- Memory while a meeting runs: about 4.4 GB for H2O-Lightning-4B live; after Stop, about
  16.5 GB for Gemma 4 26B-A4B or 7.3 GB for E4B. A post-meeting model fits when the computer
  has its memory plus 8 GB.
- llama.cpp commit `3ab385146cad1a374dadc40e042dcc50edceb046` (b12823) is built from source
  with `vendor/patches/llama.cpp/0001-decision-prefix-cache.patch`, pinned by source tarball
  SHA-256 for the Apple silicon bundle.
- Tests run against a scripted fake server, so CI needs neither a model nor the network.
  The real-model test runs E4B on a real server when both are present.

## Consequences

- **Gave up Pi's agent loops**, its tools, and any cloud model. Feature quality is bounded by
  what Gemma 4 can do on the person's computer.
- **Memory is the limit.** The recommended model needs about 16.5 GB beside the speech and
  speaker models. A smaller computer gets E4B, or no intelligence features.
- **Linux and Windows have no bundled server yet.** The person must install `llama-server`.
- **A killed app leaves the server running.** Attune does not yet catch SIGTERM to
  stop it.
- **Open:** which model a meeting uses, pinned per meeting, and the prompts for each
  model family
  ([`docs/architecture.md`](../architecture.md), "Not in the contracts yet").

## Revisit when

- A feature needs an agent loop or tools that a local model cannot do well enough.
- People ask for a remote model and accept that meeting text leaves the computer.
- A better local runtime or model family replaces llama.cpp or Gemma 4.
