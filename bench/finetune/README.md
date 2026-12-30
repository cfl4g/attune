# Attune Fine-Tuning & Distillation Hub

Reusable CLI-driven infrastructure for fine-tuning and distilling Attune's local models on Colab (A100 / H100 / G4 RTX PRO 6000) as our meeting corpus and tasks grow.

## Layout

```text
bench/finetune/
  pack.sh                 # Builds target/finetune.zip (includes prompt_manifest.json + patches + optional pre-exported prompts)
  eval_suite.py           # Simple EN+DA eval suite (all live + post-meeting tasks; supports --tasks & --pre-exported)
  eval/                   # Held-out EN+DA fixtures & eval_holdout.json leak registry
  dev/                    # Hand-checked EN+DA dev fixtures (live_map, speaker names, alerts, coach)
  data/                   # Hand-checked supplemental training fixtures (e.g. v32_coach_supplement.json)
  cache.py                # Prompt-hashed teacher cache (status, check-leaks, fill-chat, fill-decision, scan, pull, push)
  check_overlap.py        # N-gram & substring leak/overlap checker against held-out fixtures
  build_corpus_v3.py      # Synthetic EN+DA meeting generator (incl. no-self-intro, addressing-You, third-party & no-name traps)
  filter_cache_v3.py      # Hygiene filter for Phase B teacher caches (near-copy recall filter, language fix)
  score_teacher_dev.py    # Scores teacher outputs against hand-checked EN+DA dev fixtures
  rerender_v2_rows.py     # Re-renders legacy v2 training rows through current Rust prompt builders
  stage_b_dataset.py      # Stateful Stage B meeting generator, Rust export, and dual-teacher agreement filter
  build_role_base_anchor.py # Frozen base-model soft-label anchor builder for KL-regularized tasks
  build_v31b_dataset.py   # Assembles Stage B v3.1b train/val splits with balanced rare-positive downsampling
  build_v32_dataset.py    # Applies targeted v3.2 asked_you supplement with overlap verification
  sweep_coach_cutoffs.py  # Threshold sweep and multi-model coach comparison (with/without user_name)
  vm_parity_check.py      # 10-row merged-HF vs GGUF parity check via llama-server /v1/systemone
  colab_phase_a.sh        # Colab GPU Phase A: build patched llama.cpp, download Apache-2.0 teacher, generate synthetic corpus
  colab_phase_b_label.sh  # Colab GPU Phase B: fill teacher cache, scan for secrets/leaks, tarball for spot-check
  colab_phase_c_train.sh  # Colab GPU Phase C: push clean dataset to HF, train Lightning + Gemma E4B v3, export imatrix GGUFs
  colab_phase_c_archive.py # Resumable streaming download, log sanitization, manifest verification, and Phase C orchestration
  colab_stage_a_lightning.py # Settings-only Lightning v3.1a Colab runner
  colab_stage_b_label.py  # Detached Stage B 31B labelling Colab runner with periodic off-VM sync
  colab_stage_b_train.py  # Stage B Lightning v3.1b training and archiving runner
  colab_control_v2_repro.py # Trainer parity control runner (reproduces v2 on original v2 rows)
  colab_v32_train.py      # Hardened Lightning v3.2 A100-80GB runner (per-epoch sync, download-before-parity, detached VM parity)
  common/
    llm_client.py         # Shared OpenAI-compatible client (thinking-off + json_schema)
    meetings.py           # Canonical EN + DA meeting corpus builder (fixtures + synthetic)
    rust_prompts.py       # Reads Rust-exported prompts & crates/attune-agents/prompt_manifest.json
    split.py              # Meeting-level train/val splitter (no passage leakage)
    gguf_export.py        # Shared HF -> BF16/F16 GGUF -> imatrix -> quantize exporter
  gemma_e4b/
    distill_dataset.py    # Teacher -> validated chat-SFT JSONL (prompts from Rust export-prompts)
    train_sft_lora.py     # Assistant-only BF16 LoRA SFT on google/gemma-4-E4B-it
    eval_e4b.py           # Deterministic scorer (schema, {P1} refs, summary_points, title_terms)
    colab_gemma_e4b.ipynb # End-to-end Colab notebook
```

The live decision model (`/v1/systemone`) pipeline lives beside its benchmark harness in `bench/decisions/finetune/`.

## Adding a new corpus or task

1. **Grow the corpus:** convert any new public or synthetic meeting into canonical `meetings.jsonl` (see `common/meetings.py`) and append it — both `gemma_e4b` and future tasks consume the same format.
2. **Add or edit a prompt:** edit the production builder in `crates/attune-agents/src/` (never copy prompt strings into Python), register any new task in `crates/attune-agents/src/prompt_export.rs`, and refresh the prompt manifest checked by `scripts/check`:
   ```sh
   cargo run --locked -p attune-agents --example export-prompts -- --write-manifest
   ```
   Python scripts load exact prompts and `prompt_sha256` hashes through `bench/finetune/common/rust_prompts.py` (requires a repo checkout with `cargo`, or `ATTUNE_EXPORT_PROMPTS_BIN` pointing to a matching `export-prompts` binary).
3. **Upload to Colab:** run `bench/finetune/pack.sh` to refresh `target/finetune.zip`.

## Colab session safety

The in-VM overtime watchdog (`build_overtime_watchdog_shell`) is warn-only and **never** releases the VM automatically: it emits repeated warnings naming the session, elapsed time, and `colab stop -s <session>` command. Only the orchestrator that launched the work (or `--monitor-only` when the session's `run_id` is unchanged from before download to immediately before release) stops the session after local SHA-256 verification succeeds. **An unattended session keeps using compute credit until the operator stops it manually.**
