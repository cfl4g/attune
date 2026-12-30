#!/usr/bin/env python3
"""LoRA fine-tuning for H2O-Lightning-4B on Attune's /v1/systemone tasks.

Key design choices (matching llama-server's exact inference math):
  1. Single-position candidate-logit loss: instead of a 248k-vocab LM loss over
     the whole prompt, we run one forward pass up to `Answer:` and slice only
     the logits of the candidate label tokens (`" A"`, `" B"`, ...), divided by
     `qwen35.decision.temperature.{choice,noul}` (0.75 / 0.80).
  2. Hybrid CE + KL loss: combines cross-entropy on the gold option with KL
     divergence to `teacher_probs` (when present) and optional label smoothing,
     preserving probability calibration for Attune's thresholds (0.5/0.7/0.75/0.9).
  3. Calibration-aware evaluation: logs per-kind accuracy, Brier score, ECE,
     and alert precision/recall at 0.50 / 0.75 / 0.90 every epoch.
"""
from __future__ import annotations

import argparse
import json
import math
import random
from collections import defaultdict
from pathlib import Path
from typing import Any

import torch
import torch.nn.functional as F
from peft import LoraConfig, get_peft_model
from torch.utils.data import DataLoader, Dataset
from transformers import AutoModelForCausalLM, AutoTokenizer, get_cosine_schedule_with_warmup

from prompt import DEFAULT_TEMPERATURES, LABEL_TEXTS


class DecisionDataset(Dataset):
    def __init__(
        self,
        records: list[dict[str, Any]],
        tokenizer: Any,
        label_token_ids: list[int],
        max_length: int = 3072,
    ) -> None:
        self.items: list[dict[str, Any]] = []
        skipped = 0
        truncated = 0
        max_seen = 0
        for rec in records:
            enc = tokenizer(rec["prompt"], add_special_tokens=False)
            input_ids = enc["input_ids"]
            max_seen = max(max_seen, len(input_ids))
            if len(input_ids) > max_length:
                # Truncate from the left (oldest transcript context) while keeping
                # the question + options + `Answer:` suffix intact.
                input_ids = input_ids[-max_length:]
                truncated += 1
            n_opts = len(rec["option_keys"])
            cand_ids = label_token_ids[:n_opts]
            target_idx = int(rec["target_index"])
            if not (0 <= target_idx < n_opts):
                skipped += 1
                continue
            teacher_probs = rec.get("teacher_probs")
            if teacher_probs is not None and len(teacher_probs) != n_opts:
                teacher_probs = None
            self.items.append(
                {
                    "input_ids": input_ids,
                    "cand_ids": cand_ids,
                    "target_idx": target_idx,
                    "target_key": rec.get("target_key", rec["option_keys"][target_idx]),
                    "teacher_probs": teacher_probs,
                    "temperature": float(DEFAULT_TEMPERATURES.get(rec["qtype"], 0.75)),
                    "kind": rec.get("question_kind", rec.get("question_key", "unknown")),
                    "language": rec.get("language", "en"),
                    "qtype": rec["qtype"],
                }
            )
        print(
            f"[DecisionDataset] loaded={len(self.items)} truncated={truncated} skipped={skipped} "
            f"max_seen_tokens={max_seen} (max_length={max_length})",
            flush=True,
        )

    def __len__(self) -> int:
        return len(self.items)

    def __getitem__(self, idx: int) -> dict[str, Any]:
        return self.items[idx]


def make_collate_fn(pad_token_id: int, pad_multiple: int = 256):
    def collate(batch: list[dict[str, Any]]) -> dict[str, Any]:
        raw_max = max(len(x["input_ids"]) for x in batch)
        # Bucket sequence lengths to a multiple of `pad_multiple` so Qwen3.5's
        # `fla` Triton kernel reuses cached autotune configs instead of
        # re-benchmarking on every unique sequence length.
        if pad_multiple > 1:
            max_len = ((raw_max + pad_multiple - 1) // pad_multiple) * pad_multiple
        else:
            max_len = raw_max
        input_ids = torch.full((len(batch), max_len), pad_token_id, dtype=torch.long)
        attention_mask = torch.zeros((len(batch), max_len), dtype=torch.long)
        last_pos = torch.zeros(len(batch), dtype=torch.long)

        for i, item in enumerate(batch):
            seq = item["input_ids"]
            L = len(seq)
            input_ids[i, :L] = torch.tensor(seq, dtype=torch.long)
            attention_mask[i, :L] = 1
            last_pos[i] = L - 1

        return {
            "input_ids": input_ids,
            "attention_mask": attention_mask,
            "last_pos": last_pos,
            "cand_ids": [x["cand_ids"] for x in batch],
            "target_idx": [x["target_idx"] for x in batch],
            "target_key": [x["target_key"] for x in batch],
            "teacher_probs": [x["teacher_probs"] for x in batch],
            "temperature": [x["temperature"] for x in batch],
            "kind": [x["kind"] for x in batch],
            "language": [x["language"] for x in batch],
            "qtype": [x["qtype"] for x in batch],
        }

    return collate


def resolve_label_token_ids(tokenizer: Any) -> list[int]:
    ids: list[int] = []
    for text in LABEL_TEXTS:
        toks = tokenizer.encode(text, add_special_tokens=False)
        if len(toks) != 1:
            raise RuntimeError(
                f"Expected single token for label {text!r}, got {toks!r}. "
                "Verify you are using the h2oai/h2o-lightning-4b tokenizer."
            )
        ids.append(toks[0])
    return ids


# Upweight sparse/recall-limited binary event kinds. Restore v2's "speaker_name"
# for binary v2 rows (Stage B single-choice uses "live_speaker_names", unweighted).
# Leave asked_you, dateless_commitment, role, and live_speaker_names unweighted.
POSITIVE_WEIGHT_KINDS = {
    "loop",
    "live_map_loop",
    "alert",
    "alert_window",
    "live_alerts",
    "closes",
    "live_map_closes",
    "topic",
    "live_map_topic",
    "stance",
    "stance_window",
    "live_sentiment_stance",
    "speaker_name",
    "recall",
    "live_recall",
}


def compute_batch_loss(
    logits: torch.Tensor,
    batch: dict[str, Any],
    kl_alpha: float,
    label_smoothing: float,
    pos_weight: float = 1.0,
) -> tuple[torch.Tensor, list[dict[str, Any]]]:
    """Computes temperature-scaled candidate-logit CE + optional KL loss."""
    batch_size = logits.size(0)
    last_pos = batch["last_pos"].to(logits.device)
    row_idx = torch.arange(batch_size, device=logits.device)
    # Shape: [B, V] -> logits at the final token (`Answer:`).
    final_logits = logits[row_idx, last_pos, :].float()

    losses: list[torch.Tensor] = []
    weights: list[float] = []
    preds: list[dict[str, Any]] = []
    for i in range(batch_size):
        cand = torch.tensor(batch["cand_ids"][i], device=logits.device, dtype=torch.long)
        temp = batch["temperature"][i]
        opt_logits = final_logits[i, cand] / temp
        target = batch["target_idx"][i]
        target_key = batch["target_key"][i]
        kind = batch["kind"][i]
        log_probs = F.log_softmax(opt_logits, dim=-1)
        probs = log_probs.exp()

        # Hard cross-entropy (with optional mild label smoothing to prevent overconfidence).
        n_opts = opt_logits.size(0)
        if label_smoothing > 0.0 and n_opts > 1:
            smooth = torch.full_like(probs, label_smoothing / (n_opts - 1))
            smooth[target] = 1.0 - label_smoothing
            ce_loss = -(smooth * log_probs).sum()
        else:
            ce_loss = -log_probs[target]

        t_probs = batch["teacher_probs"][i]
        if t_probs is not None and kl_alpha > 0.0:
            t_tensor = torch.tensor(t_probs, device=logits.device, dtype=torch.float32)
            t_tensor = t_tensor.clamp(min=1e-6)
            t_tensor = t_tensor / t_tensor.sum()
            kl_loss = F.kl_div(log_probs, t_tensor, reduction="sum")
            loss_i = (1.0 - kl_alpha) * ce_loss + kl_alpha * kl_loss
        else:
            loss_i = ce_loss

        is_positive = target_key not in ("none", "false", "nobody", "neutral")
        w = pos_weight if (pos_weight != 1.0 and is_positive and kind in POSITIVE_WEIGHT_KINDS) else 1.0
        losses.append(loss_i * w)
        weights.append(w)

        p_list = probs.detach().cpu().tolist()
        preds.append(
            {
                "kind": kind,
                "language": batch["language"][i],
                "qtype": batch["qtype"][i],
                "target": target,
                "pred": int(torch.argmax(probs).item()),
                "probs": p_list,
            }
        )
    return torch.stack(losses).sum() / sum(weights), preds


def summarize_metrics(preds: list[dict[str, Any]]) -> dict[str, Any]:
    if not preds:
        return {}
    correct = sum(1 for p in preds if p["pred"] == p["target"])
    acc = correct / len(preds)

    # Multi-class Brier score (lower is better; 0.0 is perfect calibration).
    brier_sum = 0.0
    bins: list[list[tuple[float, float]]] = [[] for _ in range(10)]
    for p in preds:
        probs = p["probs"]
        t = p["target"]
        brier_sum += sum((pr - (1.0 if j == t else 0.0)) ** 2 for j, pr in enumerate(probs))
        conf = max(probs)
        hit = 1.0 if p["pred"] == t else 0.0
        b_idx = min(9, int(conf * 10))
        bins[b_idx].append((conf, hit))
    brier = brier_sum / len(preds)
    ece = sum(
        (len(b) / len(preds)) * abs(sum(c for c, _ in b) / len(b) - sum(h for _, h in b) / len(b))
        for b in bins
        if b
    )

    by_kind: dict[str, list[dict[str, Any]]] = defaultdict(list)
    by_lang: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for p in preds:
        by_kind[p["kind"]].append(p)
        by_lang[p["language"]].append(p)

    kind_acc = {
        k: round(sum(1 for x in xs if x["pred"] == x["target"]) / len(xs), 4)
        for k, xs in sorted(by_kind.items())
    }
    lang_acc = {
        k: round(sum(1 for x in xs if x["pred"] == x["target"]) / len(xs), 4)
        for k, xs in sorted(by_lang.items())
    }

    # Alert precision/recall at Attune's exact thresholds (more=0.5, normal=0.75, fewer=0.9).
    alert_preds = [p for p in preds if p["kind"] in ("alert", "alert_window", "live_alerts")]
    alert_metrics: dict[str, dict[str, float]] = {}
    if alert_preds:
        for name, thr in (("more_0.50", 0.50), ("normal_0.75", 0.75), ("fewer_0.90", 0.90)):
            tp = fp = fn = 0
            for p in alert_preds:
                # For noul, index 0 is "true".
                p_true = p["probs"][0]
                is_pos = p["target"] == 0
                fired = p_true >= thr
                if fired and is_pos:
                    tp += 1
                elif fired and not is_pos:
                    fp += 1
                elif not fired and is_pos:
                    fn += 1
            prec = tp / (tp + fp) if (tp + fp) else 1.0
            rec = tp / (tp + fn) if (tp + fn) else 1.0
            f1 = 2 * prec * rec / (prec + rec) if (prec + rec) else 0.0
            alert_metrics[name] = {
                "precision": round(prec, 4),
                "recall": round(rec, 4),
                "f1": round(f1, 4),
            }

    # Coach precision/recall at Attune's exact COACH_THRESHOLD (0.72).
    coach_metrics: dict[str, dict[str, float]] = {}
    for ckind in ("asked_you", "dateless_commitment"):
        cpreds = [p for p in preds if p["kind"] == ckind]
        if not cpreds:
            continue
        tp = fp = fn = 0
        for p in cpreds:
            p_true = p["probs"][0]
            is_pos = p["target"] == 0
            fired = p_true >= 0.72
            if fired and is_pos:
                tp += 1
            elif fired and not is_pos:
                fp += 1
            elif not fired and is_pos:
                fn += 1
        prec = tp / (tp + fp) if (tp + fp) else 1.0
        rec = tp / (tp + fn) if (tp + fn) else 0.0
        f1 = 2 * prec * rec / (prec + rec) if (prec + rec) else 0.0
        coach_metrics[ckind] = {
            "precision": round(prec, 4),
            "recall": round(rec, 4),
            "f1": round(f1, 4),
            "tp": tp,
            "fp": fp,
            "fn": fn,
        }

    out = {
        "n": len(preds),
        "accuracy": round(acc, 4),
        "brier": round(brier, 4),
        "ece": round(ece, 4),
        "by_kind": kind_acc,
        "by_lang": lang_acc,
        "alerts": alert_metrics,
    }
    if coach_metrics:
        out["coach_0.72"] = coach_metrics
    return out


@torch.no_grad()
def evaluate(model: Any, loader: DataLoader, kl_alpha: float, label_smoothing: float) -> tuple[float, dict[str, Any]]:
    model.eval()
    total_loss = 0.0
    n_batches = 0
    all_preds: list[dict[str, Any]] = []
    for batch in loader:
        input_ids = batch["input_ids"].to(model.device)
        attention_mask = batch["attention_mask"].to(model.device)
        out = model(input_ids=input_ids, attention_mask=attention_mask, use_cache=False)
        loss, preds = compute_batch_loss(out.logits, batch, kl_alpha=kl_alpha, label_smoothing=label_smoothing)
        total_loss += float(loss.item())
        n_batches += 1
        all_preds.extend(preds)
    model.train()
    return total_loss / max(1, n_batches), summarize_metrics(all_preds)


class ProseSftDataset(Dataset):
    """Assistant-only SFT dataset for live topic-prose JSON chat examples."""

    def __init__(self, records: list[dict[str, Any]], tokenizer: Any, max_length: int = 2048) -> None:
        self.items: list[dict[str, Any]] = []
        for rec in records:
            msgs = rec.get("messages") or []
            if len(msgs) < 2 or msgs[-1].get("role") != "assistant":
                continue
            prompt_text = tokenizer.apply_chat_template(
                msgs[:-1], tokenize=False, add_generation_prompt=True
            )
            full_text = tokenizer.apply_chat_template(
                msgs, tokenize=False, add_generation_prompt=False
            )
            prompt_ids = tokenizer.encode(prompt_text, add_special_tokens=False)
            full_ids = tokenizer.encode(full_text, add_special_tokens=False)
            if len(full_ids) <= len(prompt_ids) or len(full_ids) > max_length:
                continue
            labels = [-100] * len(prompt_ids) + full_ids[len(prompt_ids) :]
            self.items.append({"input_ids": full_ids, "labels": labels})

    def __len__(self) -> int:
        return len(self.items)

    def __getitem__(self, idx: int) -> dict[str, Any]:
        return self.items[idx]


def make_prose_collate_fn(pad_token_id: int, pad_multiple: int = 256):
    def collate(batch: list[dict[str, Any]]) -> dict[str, Any]:
        raw_max = max(len(x["input_ids"]) for x in batch)
        max_len = ((raw_max + pad_multiple - 1) // pad_multiple) * pad_multiple if pad_multiple > 1 else raw_max
        input_ids = torch.full((len(batch), max_len), pad_token_id, dtype=torch.long)
        attention_mask = torch.zeros((len(batch), max_len), dtype=torch.long)
        labels = torch.full((len(batch), max_len), -100, dtype=torch.long)
        for i, item in enumerate(batch):
            L = len(item["input_ids"])
            input_ids[i, :L] = torch.tensor(item["input_ids"], dtype=torch.long)
            attention_mask[i, :L] = 1
            labels[i, :L] = torch.tensor(item["labels"], dtype=torch.long)
        return {"input_ids": input_ids, "attention_mask": attention_mask, "labels": labels}

    return collate


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    with open(path, encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--base-model", default="h2oai/h2o-lightning-4b", help="HF repo or local path")
    ap.add_argument("--train", required=True, help="Path to train.jsonl")
    ap.add_argument("--val", required=True, help="Path to val.jsonl")
    ap.add_argument("--prose-train", default="", help="Optional topic_prose.jsonl SFT mix for live titles/summaries")
    ap.add_argument("--prose-weight", type=float, default=0.5, help="Loss weight for interleaved topic_prose batches")
    ap.add_argument("--out-dir", required=True, help="Output directory for adapter, logs, merged model")
    ap.add_argument("--epochs", type=int, default=3)
    ap.add_argument("--batch-size", type=int, default=2)
    ap.add_argument("--grad-accum", type=int, default=16)
    ap.add_argument("--lr", type=float, default=1e-4)
    ap.add_argument("--lora-r", type=int, default=16)
    ap.add_argument("--lora-alpha", type=int, default=32)
    ap.add_argument("--lora-dropout", type=float, default=0.05)
    ap.add_argument("--kl-alpha", type=float, default=0.35, help="Weight on teacher KL loss when teacher_probs exist")
    ap.add_argument("--label-smoothing", type=float, default=0.05, help="Mild smoothing to protect calibration")
    ap.add_argument("--pos-weight", type=float, default=2.0, help="Upweight positive loop/alert/closes examples")
    ap.add_argument("--pad-multiple", type=int, default=256, help="Bucket sequence length for Triton kernel reuse")
    ap.add_argument("--log-every", type=int, default=250, help="Print training progress every N micro-batches")
    ap.add_argument("--max-length", type=int, default=3072)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--save-all-epochs", action="store_true", help="Also save per-epoch adapters to out_dir/epoch_N")
    ap.add_argument(
        "--save-trainer-state",
        action="store_true",
        help="Save optimizer and scheduler state alongside best_lora (and final epoch if different) so a later round can resume",
    )
    ap.add_argument("--select-by", choices=["brier", "val_loss"], default="brier", help="Metric used to select best_lora")
    ap.add_argument("--merge", action="store_true", help="Also save merged BF16 HF weights for GGUF export")
    args = ap.parse_args()

    random.seed(args.seed)
    torch.manual_seed(args.seed)

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    print(f"Loading tokenizer and base model: {args.base_model}")
    tokenizer = AutoTokenizer.from_pretrained(args.base_model, trust_remote_code=True)
    if tokenizer.pad_token_id is None:
        tokenizer.pad_token = tokenizer.eos_token
    label_token_ids = resolve_label_token_ids(tokenizer)
    print(f"Verified {len(label_token_ids)} single-token labels: A={label_token_ids[0]}, B={label_token_ids[1]}")

    train_ds = DecisionDataset(load_jsonl(Path(args.train)), tokenizer, label_token_ids, args.max_length)
    val_ds = DecisionDataset(load_jsonl(Path(args.val)), tokenizer, label_token_ids, args.max_length)
    collate = make_collate_fn(tokenizer.pad_token_id, pad_multiple=args.pad_multiple)
    train_loader = DataLoader(train_ds, batch_size=args.batch_size, shuffle=True, collate_fn=collate)
    val_loader = DataLoader(val_ds, batch_size=args.batch_size, shuffle=False, collate_fn=collate)

    prose_loader = None
    if args.prose_train:
        prose_ds = ProseSftDataset(load_jsonl(Path(args.prose_train)), tokenizer, max_length=args.max_length)
        if len(prose_ds) > 0:
            prose_collate = make_prose_collate_fn(tokenizer.pad_token_id, pad_multiple=args.pad_multiple)
            prose_loader = DataLoader(prose_ds, batch_size=1, shuffle=True, collate_fn=prose_collate)
            print(f"Loaded {len(prose_ds)} live topic_prose SFT examples (weight={args.prose_weight})")

    model = AutoModelForCausalLM.from_pretrained(
        args.base_model,
        dtype=torch.bfloat16,
        device_map="auto",
        trust_remote_code=True,
    )
    model.config.use_cache = False
    model.gradient_checkpointing_enable()

    lora_cfg = LoraConfig(
        r=args.lora_r,
        lora_alpha=args.lora_alpha,
        lora_dropout=args.lora_dropout,
        bias="none",
        task_type="CAUSAL_LM",
        target_modules=["q_proj", "k_proj", "v_proj", "o_proj", "gate_proj", "up_proj", "down_proj"],
    )
    model = get_peft_model(model, lora_cfg)
    model.print_trainable_parameters()

    # Baseline eval before epoch 1 so we see the exact starting point.
    base_loss, base_metrics = evaluate(model, val_loader, args.kl_alpha, args.label_smoothing)
    print(f"[epoch 0 / baseline] val_loss={base_loss:.4f} metrics={json.dumps(base_metrics)}")

    optimizer = torch.optim.AdamW(model.parameters(), lr=args.lr, weight_decay=0.01)
    total_steps = max(1, math.ceil(len(train_loader) / args.grad_accum) * args.epochs)
    scheduler = get_cosine_schedule_with_warmup(
        optimizer, num_warmup_steps=max(1, int(0.06 * total_steps)), num_training_steps=total_steps
    )

    best_metric = float("inf")
    best_epoch = 0
    global_step = 0
    best_dir = out_dir / "best_lora"
    history: list[dict[str, Any]] = [{"epoch": 0, "val_loss": base_loss, "metrics": base_metrics}]

    for epoch in range(1, args.epochs + 1):
        model.train()
        optimizer.zero_grad(set_to_none=True)
        running_loss = 0.0
        prose_iter = iter(prose_loader) if prose_loader is not None else None
        prose_every = max(1, len(train_loader) // len(prose_loader)) if prose_loader is not None else 0
        for step, batch in enumerate(train_loader, 1):
            input_ids = batch["input_ids"].to(model.device)
            attention_mask = batch["attention_mask"].to(model.device)
            out = model(input_ids=input_ids, attention_mask=attention_mask, use_cache=False)
            loss, _ = compute_batch_loss(
                out.logits,
                batch,
                kl_alpha=args.kl_alpha,
                label_smoothing=args.label_smoothing,
                pos_weight=args.pos_weight,
            )
            (loss / args.grad_accum).backward()
            running_loss += float(loss.item())

            if prose_iter is not None and prose_every > 0 and step % prose_every == 0:
                try:
                    pbatch = next(prose_iter)
                except StopIteration:
                    prose_iter = iter(prose_loader)
                    pbatch = next(prose_iter)
                p_out = model(
                    input_ids=pbatch["input_ids"].to(model.device),
                    attention_mask=pbatch["attention_mask"].to(model.device),
                    labels=pbatch["labels"].to(model.device),
                    use_cache=False,
                )
                ((p_out.loss * args.prose_weight) / args.grad_accum).backward()

            if step % args.grad_accum == 0 or step == len(train_loader):
                torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
                optimizer.step()
                scheduler.step()
                optimizer.zero_grad(set_to_none=True)
                global_step += 1

            if args.log_every > 0 and step % args.log_every == 0:
                print(
                    f"  [epoch {epoch}/{args.epochs} step {step}/{len(train_loader)}] "
                    f"loss={running_loss / step:.4f}",
                    flush=True,
                )

        val_loss, val_metrics = evaluate(model, val_loader, args.kl_alpha, args.label_smoothing)
        train_loss = running_loss / max(1, len(train_loader))
        print(
            f"[epoch {epoch}/{args.epochs}] train_loss={train_loss:.4f} "
            f"val_loss={val_loss:.4f} metrics={json.dumps(val_metrics)}"
        )
        history.append({"epoch": epoch, "train_loss": train_loss, "val_loss": val_loss, "metrics": val_metrics})

        if args.save_all_epochs:
            ep_dir = out_dir / f"epoch_{epoch}"
            model.save_pretrained(ep_dir)
            tokenizer.save_pretrained(ep_dir)
            print(f"  -> saved epoch checkpoint to {ep_dir}", flush=True)

        cur_metric = val_loss if args.select_by == "val_loss" else val_metrics.get("brier", float("inf"))
        if cur_metric < best_metric:
            best_metric = cur_metric
            best_epoch = epoch
            model.save_pretrained(best_dir)
            tokenizer.save_pretrained(best_dir)
            print(f"  -> saved new best adapter to {best_dir} ({args.select_by}={best_metric:.4f})", flush=True)
            if args.save_trainer_state:
                state_path = best_dir / "trainer_state.pt"
                torch.save(
                    {
                        "epoch": epoch,
                        "global_step": global_step,
                        "best_metric": best_metric,
                        "select_by": args.select_by,
                        "optimizer_state_dict": optimizer.state_dict(),
                        "scheduler_state_dict": scheduler.state_dict(),
                    },
                    state_path,
                )
                mb = state_path.stat().st_size / (1024 * 1024)
                print(f"  -> saved trainer state to {state_path} ({mb:.1f} MiB)", flush=True)

    if args.save_trainer_state and best_epoch != args.epochs:
        last_state_path = out_dir / "last_trainer_state.pt"
        torch.save(
            {
                "epoch": args.epochs,
                "global_step": global_step,
                "best_epoch": best_epoch,
                "best_metric": best_metric,
                "select_by": args.select_by,
                "optimizer_state_dict": optimizer.state_dict(),
                "scheduler_state_dict": scheduler.state_dict(),
            },
            last_state_path,
        )
        mb = last_state_path.stat().st_size / (1024 * 1024)
        print(f"  -> saved final trainer state to {last_state_path} ({mb:.1f} MiB)", flush=True)

    with open(out_dir / "history.json", "w", encoding="utf-8") as f:
        json.dump(history, f, indent=2)

    if args.merge:
        from peft import PeftModel

        print("Merging best LoRA adapter into base BF16 weights...")
        base = AutoModelForCausalLM.from_pretrained(
            args.base_model,
            dtype=torch.bfloat16,
            device_map="cpu",
            trust_remote_code=True,
        )
        merged = PeftModel.from_pretrained(base, best_dir).merge_and_unload()
        merged_dir = out_dir / "merged_hf"
        merged.save_pretrained(merged_dir, safe_serialization=True)
        tokenizer.save_pretrained(merged_dir)
        print(f"Saved merged HF model to {merged_dir}")


if __name__ == "__main__":
    main()
