#!/usr/bin/env python3
"""Assistant-only BF16 LoRA SFT trainer for Gemma 4 E4B (or any HF chat LM).

Trains strictly on the assistant response tokens (system + user + assistant
header tokens are masked to -100), so E4B learns Gemma 4 26B-A4B's exact
extraction, formatting, `{P1}` reference discipline, and Danish/English style
without wasting capacity memorizing meeting transcripts.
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
from peft import LoraConfig, PeftModel, get_peft_model
from torch.utils.data import DataLoader, Dataset
from transformers import AutoModelForCausalLM, AutoTokenizer, get_cosine_schedule_with_warmup


def _apply_template(tokenizer: Any, messages: list[dict[str, str]], add_generation_prompt: bool) -> list[int]:
    try:
        text = tokenizer.apply_chat_template(
            messages,
            tokenize=False,
            add_generation_prompt=add_generation_prompt,
            enable_thinking=False,
        )
    except TypeError:
        text = tokenizer.apply_chat_template(
            messages,
            tokenize=False,
            add_generation_prompt=add_generation_prompt,
        )
    return list(tokenizer.encode(text, add_special_tokens=False))


class ChatSftDataset(Dataset):
    def __init__(self, records: list[dict[str, Any]], tokenizer: Any, max_length: int = 4096) -> None:
        self.items: list[dict[str, Any]] = []
        skipped = 0
        truncated = 0
        max_seen = 0
        for rec in records:
            msgs = rec["messages"]
            if len(msgs) < 2 or msgs[-1]["role"] != "assistant":
                skipped += 1
                continue
            prompt_ids = _apply_template(tokenizer, msgs[:-1], add_generation_prompt=True)
            full_ids = _apply_template(tokenizer, msgs, add_generation_prompt=False)
            max_seen = max(max_seen, len(full_ids))
            if len(full_ids) <= len(prompt_ids):
                skipped += 1
                continue

            labels = [-100] * len(prompt_ids) + full_ids[len(prompt_ids) :]
            if len(full_ids) > max_length:
                overflow = len(full_ids) - max_length
                if overflow >= len(prompt_ids) - 64:
                    skipped += 1
                    continue
                full_ids = full_ids[overflow:]
                labels = labels[overflow:]
                truncated += 1

            self.items.append(
                {
                    "input_ids": full_ids,
                    "labels": labels,
                    "task": rec.get("task", "unknown"),
                    "language": rec.get("language", "en"),
                }
            )
        print(
            f"[ChatSftDataset] loaded={len(self.items)} truncated={truncated} skipped={skipped} "
            f"max_seen_tokens={max_seen} (max_length={max_length})",
            flush=True,
        )

    def __len__(self) -> int:
        return len(self.items)

    def __getitem__(self, idx: int) -> dict[str, Any]:
        return self.items[idx]


def make_collate(pad_id: int, pad_multiple: int = 64):
    def collate(batch: list[dict[str, Any]]) -> dict[str, Any]:
        raw_max = max(len(x["input_ids"]) for x in batch)
        max_len = ((raw_max + pad_multiple - 1) // pad_multiple) * pad_multiple if pad_multiple > 1 else raw_max
        input_ids = torch.full((len(batch), max_len), pad_id, dtype=torch.long)
        attention_mask = torch.zeros((len(batch), max_len), dtype=torch.long)
        labels = torch.full((len(batch), max_len), -100, dtype=torch.long)
        for i, item in enumerate(batch):
            L = len(item["input_ids"])
            input_ids[i, :L] = torch.tensor(item["input_ids"], dtype=torch.long)
            attention_mask[i, :L] = 1
            labels[i, :L] = torch.tensor(item["labels"], dtype=torch.long)
        return {
            "input_ids": input_ids,
            "attention_mask": attention_mask,
            "labels": labels,
            "task": [x["task"] for x in batch],
            "language": [x["language"] for x in batch],
        }

    return collate


@torch.no_grad()
def evaluate(model: Any, loader: DataLoader) -> dict[str, Any]:
    model.eval()
    total_loss = 0.0
    n_batches = 0
    by_task: dict[str, list[float]] = defaultdict(list)
    for batch in loader:
        out = model(
            input_ids=batch["input_ids"].to(model.device),
            attention_mask=batch["attention_mask"].to(model.device),
            labels=batch["labels"].to(model.device),
            use_cache=False,
        )
        val = float(out.loss.item())
        total_loss += val
        n_batches += 1
        if len(batch["task"]) == 1:
            by_task[batch["task"][0]].append(val)
    model.train()
    mean_loss = total_loss / max(1, n_batches)
    return {
        "val_loss": round(mean_loss, 4),
        "ppl": round(math.exp(min(20.0, mean_loss)), 3),
        "by_task": {k: round(sum(v) / len(v), 4) for k, v in sorted(by_task.items())},
    }


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    with open(path, encoding="utf-8") as f:
        return [json.loads(l) for l in f if l.strip()]


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--base-model", default="google/gemma-4-E4B-it", help="HF repo or local path")
    ap.add_argument("--train", required=True)
    ap.add_argument("--val", required=True)
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--epochs", type=int, default=3)
    ap.add_argument("--batch-size", type=int, default=2)
    ap.add_argument("--grad-accum", type=int, default=8)
    ap.add_argument("--lr", type=float, default=1.5e-4)
    ap.add_argument("--lora-r", type=int, default=16)
    ap.add_argument("--lora-alpha", type=int, default=32)
    ap.add_argument("--lora-dropout", type=float, default=0.05)
    ap.add_argument("--max-length", type=int, default=4096)
    ap.add_argument("--log-every", type=int, default=50)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--merge", action="store_true")
    args = ap.parse_args()

    random.seed(args.seed)
    torch.manual_seed(args.seed)
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    print(f"Loading tokenizer & base model: {args.base_model}", flush=True)
    tokenizer = AutoTokenizer.from_pretrained(args.base_model, trust_remote_code=True)
    if tokenizer.pad_token_id is None:
        tokenizer.pad_token = tokenizer.eos_token

    train_ds = ChatSftDataset(load_jsonl(Path(args.train)), tokenizer, args.max_length)
    val_ds = ChatSftDataset(load_jsonl(Path(args.val)), tokenizer, args.max_length)
    print(f"Dataset ready: train={len(train_ds)}, val={len(val_ds)}", flush=True)

    train_loader = DataLoader(
        train_ds, batch_size=args.batch_size, shuffle=True, collate_fn=make_collate(tokenizer.pad_token_id)
    )
    val_loader = DataLoader(
        val_ds, batch_size=1, shuffle=False, collate_fn=make_collate(tokenizer.pad_token_id)
    )

    model = AutoModelForCausalLM.from_pretrained(
        args.base_model,
        dtype=torch.bfloat16,
        device_map="auto",
        trust_remote_code=True,
    )
    model.config.use_cache = False
    model.gradient_checkpointing_enable()

    target_suffixes = ("q_proj", "k_proj", "v_proj", "o_proj", "gate_proj", "up_proj", "down_proj")
    target_modules = [
        name
        for name, mod in model.named_modules()
        if isinstance(mod, torch.nn.Linear)
        and any(name.endswith(f".{s}") or name == s for s in target_suffixes)
        and "vision" not in name
        and "audio" not in name
    ]
    if not target_modules:
        raise RuntimeError("No matching nn.Linear target modules found for LoRA")
    print(f"Targeting {len(target_modules)} text nn.Linear modules for LoRA", flush=True)

    lora_cfg = LoraConfig(
        r=args.lora_r,
        lora_alpha=args.lora_alpha,
        lora_dropout=args.lora_dropout,
        bias="none",
        task_type="CAUSAL_LM",
        target_modules=target_modules,
    )
    model = get_peft_model(model, lora_cfg)
    model.print_trainable_parameters()

    base_metrics = evaluate(model, val_loader)
    print(f"[epoch 0 / baseline] {json.dumps(base_metrics)}", flush=True)

    optimizer = torch.optim.AdamW(model.parameters(), lr=args.lr, weight_decay=0.01)
    total_steps = max(1, math.ceil(len(train_loader) / args.grad_accum) * args.epochs)
    scheduler = get_cosine_schedule_with_warmup(
        optimizer, num_warmup_steps=max(1, int(0.06 * total_steps)), num_training_steps=total_steps
    )

    best_loss = float("inf")
    best_dir = out_dir / "best_lora"
    history = [{"epoch": 0, **base_metrics}]

    for epoch in range(1, args.epochs + 1):
        model.train()
        optimizer.zero_grad(set_to_none=True)
        running = 0.0
        for step, batch in enumerate(train_loader, 1):
            out = model(
                input_ids=batch["input_ids"].to(model.device),
                attention_mask=batch["attention_mask"].to(model.device),
                labels=batch["labels"].to(model.device),
                use_cache=False,
            )
            (out.loss / args.grad_accum).backward()
            running += float(out.loss.item())
            if step % args.grad_accum == 0 or step == len(train_loader):
                torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
                optimizer.step()
                scheduler.step()
                optimizer.zero_grad(set_to_none=True)
            if args.log_every > 0 and step % args.log_every == 0:
                print(
                    f"  [epoch {epoch}/{args.epochs} step {step}/{len(train_loader)}] loss={running / step:.4f}",
                    flush=True,
                )

        val_metrics = evaluate(model, val_loader)
        train_loss = round(running / max(1, len(train_loader)), 4)
        print(f"[epoch {epoch}/{args.epochs}] train_loss={train_loss} {json.dumps(val_metrics)}", flush=True)
        history.append({"epoch": epoch, "train_loss": train_loss, **val_metrics})

        if val_metrics["val_loss"] < best_loss:
            best_loss = val_metrics["val_loss"]
            model.save_pretrained(best_dir)
            tokenizer.save_pretrained(best_dir)
            print(f"  -> saved new best adapter to {best_dir} (val_loss={best_loss:.4f})", flush=True)

    (out_dir / "history.json").write_text(json.dumps(history, indent=2) + "\n", encoding="utf-8")

    if args.merge:
        print("Merging best LoRA adapter into base BF16 weights...", flush=True)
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
        print(f"Saved merged HF model to {merged_dir}", flush=True)


if __name__ == "__main__":
    main()
