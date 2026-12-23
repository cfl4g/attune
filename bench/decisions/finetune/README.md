# Track A: Fine-tuning `H2O-Lightning-4B` for Attune (`/v1/systemone`)

CLI-driven pipeline + annotated Google Colab notebook for training a LoRA fine-tune of `h2oai/h2o-lightning-4b` on Attune's Live Map and live alerts (English + Danish), exporting a `/v1/systemone`-compatible GGUF, and gating it with `bench/decisions/run.py`.

## Files

| File | Role |
| --- | --- |
| `prompt.py` | Exact replica of `llama.cpp` `b12823`'s `render_h2o` + `systemone` template (`" A"`, `" B"`, ... with leading spaces and `choice=0.75` / `noul=0.80` temperatures). |
| `build_dataset.py` | CLI with `flatten` (captured suites → meeting-split JSONL + Rust-exported alert windows), `synth-meetings` (EN+DA synthetic meetings using Rust `export-prompts`), and `teacher-label` (calibrated `teacher_probs`). |
| `topic_prose.py` | Distills and evaluates live topic-prose prompts exported from Rust (`export-prompts`). |
| `train_lora.py` | BF16 LoRA trainer computing temperature-scaled candidate-logit CE + KL loss only at `Answer:`, tracking Brier score, ECE, and alert P/R at `0.50 / 0.75 / 0.90`. |
| `export_gguf.py` | Converts merged HF weights → F16 GGUF, copies `qwen35.decision.*` and `tokenizer.chat_template.systemone` metadata from the base GGUF, computes an imatrix, and quantizes (`Q4_K_M`, `Q5_K_M`). |
| `colab_track_a.ipynb` | Annotated Colab notebook (RTX PRO 6000) that runs every step via CLI calls and explains what happens at each stage. |

## Quick start

1. **Optional (local Mac):** capture any extra keyed meetings (AMI, Danish Folketinget) into `target/decision-suite/`:
   ```sh
   bench/decisions/capture.sh --out-dir target/decision-suite \
     crates/attune-agents/tests/fixtures/sales-call.json \
     /path/to/ami-is1009a.json \
     /path/to/da-ft-l39.json
   ```
2. **Colab (RTX PRO 6000):** open `bench/decisions/finetune/colab_track_a.ipynb` in Google Colab, select an RTX PRO 6000 runtime, and run cells 1–8.
3. **Local Mac latency & queue gate** (never trust Colab CUDA timings for Metal):
   ```sh
   python3 -I bench/decisions/run.py \
     --server target/llama-server/build-b12823-*/bin/llama-server \
     --model /path/to/attune-lightning-4b-Q4_K_M.gguf \
     --out target/decision-runs/attune-lightning-4b.json \
     bench/decisions/suite/en-sales-call.json

   python3 -I bench/decisions/queue_sim.py \
     --run target/decision-runs/attune-lightning-4b.json \
     bench/decisions/suite/en-sales-call.json
   ```
