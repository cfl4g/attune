# Attune Fine-Tuning & Distillation Hub

Reusable CLI-driven infrastructure for fine-tuning and distilling Attune's local models on Colab (A100 / H100 / G4 RTX PRO 6000) as our meeting corpus and tasks grow.

## Layout

```text
bench/finetune/
  pack.sh                 # Builds target/finetune.zip for 1-drag Colab upload
  common/
    llm_client.py         # Shared OpenAI-compatible client (thinking-off + json_schema)
    meetings.py           # Canonical EN + DA meeting corpus builder (fixtures + synthetic)
    split.py              # Meeting-level train/val splitter (no passage leakage)
    gguf_export.py        # Shared HF -> BF16/F16 GGUF -> imatrix -> quantize exporter
  gemma_e4b/
    prompts.py            # Exact Attune outcomes, summary (Standard/Brief/Detailed), title prompts
    distill_dataset.py    # Gemma 4 26B-A4B teacher -> validated chat-SFT JSONL
    train_sft_lora.py     # Assistant-only BF16 LoRA SFT on google/gemma-4-E4B-it
    eval_e4b.py           # Deterministic scorer (schema, {P1} refs, summary_points, title_terms)
    colab_gemma_e4b.ipynb # End-to-end Colab notebook
```

The live decision model (`/v1/systemone`) pipeline lives beside its benchmark harness in `bench/decisions/finetune/`.

## Adding a new corpus or task

1. **Grow the corpus:** convert any new public or synthetic meeting into canonical `meetings.jsonl` (see `common/meetings.py`) and append it — both `gemma_e4b` and future tasks consume the same format.
2. **Add a new task:** create `bench/finetune/<task>/` with `prompts.py`, a dataset builder that reads `meetings.jsonl`, a trainer (or reuse `gemma_e4b/train_sft_lora.py` for any chat SFT task), and an evaluator. Reuse `common/split.py` and `common/gguf_export.py` directly.
3. **Upload to Colab:** run `bench/finetune/pack.sh` to refresh `target/finetune.zip`.
