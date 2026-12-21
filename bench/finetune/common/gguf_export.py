#!/usr/bin/env python3
"""Shared HF -> F16 GGUF -> optional imatrix -> quantized GGUF exporter.

Works for both standard chat models (e.g. Gemma 4 E4B) and `/v1/systemone`
decision models (pass `--copy-decision-meta-from <ref.gguf>`).
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

DECISION_META_KEYS = (
    "qwen35.decision.type",
    "qwen35.decision.labels",
    "qwen35.decision.temperature.choice",
    "qwen35.decision.temperature.noul",
    "qwen35.decision.temperature.score",
    "qwen35.decision.temperature.image",
    "tokenizer.chat_template.systemone",
    "tokenizer.chat_templates",
)


def _write_field(writer: object, gguf_mod: object, key: str, field: object) -> None:
    val = field.contents()
    ftype = field.types[0]
    vt = gguf_mod.GGUFValueType
    if ftype == vt.STRING:
        writer.add_string(key, val)
    elif ftype == vt.UINT32:
        writer.add_uint32(key, int(val))
    elif ftype == vt.INT32:
        writer.add_int32(key, int(val))
    elif ftype == vt.FLOAT32:
        writer.add_float32(key, float(val))
    elif ftype == vt.BOOL:
        writer.add_bool(key, bool(val))
    elif ftype == vt.UINT64:
        writer.add_uint64(key, int(val))
    elif ftype == vt.INT64:
        writer.add_int64(key, int(val))
    elif ftype == vt.FLOAT64:
        writer.add_float64(key, float(val))
    elif ftype == vt.ARRAY:
        writer.add_array(key, val)
    else:
        writer.add_key_value(key, val, ftype)


def copy_decision_metadata(llama_cpp_dir: Path, ref_gguf: Path, target_gguf: Path) -> None:
    sys.path.insert(0, str(llama_cpp_dir / "gguf-py"))
    import gguf  # type: ignore

    ref = gguf.GGUFReader(str(ref_gguf))
    tgt = gguf.GGUFReader(str(target_gguf))
    arch = str(tgt.fields["general.architecture"].contents())
    patched = target_gguf.with_suffix(".patched.gguf")
    writer = gguf.GGUFWriter(str(patched), arch=arch)

    for key, field in tgt.fields.items():
        if key in ("GGUF.version", "GGUF.tensor_count", "GGUF.kv_count"):
            continue
        if key in DECISION_META_KEYS:
            continue
        _write_field(writer, gguf, key, field)

    copied = 0
    for key in DECISION_META_KEYS:
        if key in ref.fields:
            _write_field(writer, gguf, key, ref.fields[key])
            copied += 1

    for tensor in tgt.tensors:
        writer.add_tensor(tensor.name, tensor.data, raw_dtype=tensor.tensor_type)

    writer.write_header_to_file()
    writer.write_kv_data_to_file()
    writer.write_tensors_to_file()
    writer.close()
    patched.replace(target_gguf)
    print(f"Injected {copied} decision metadata keys into {target_gguf}")


def build_calibration_text(jsonl_path: Path, out_txt: Path, max_records: int = 128) -> Path:
    chunks: list[str] = []
    with open(jsonl_path, encoding="utf-8") as f:
        for line in f:
            if not line.strip():
                continue
            rec = json.loads(line)
            if "prompt" in rec:
                chunks.append(rec["prompt"])
            elif "messages" in rec:
                text = "\n\n".join(m.get("content", "") for m in rec["messages"])
                chunks.append(text)
            if len(chunks) >= max_records:
                break
    out_txt.write_text("\n\n".join(chunks), encoding="utf-8")
    return out_txt


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--merged-hf", required=True, help="Merged HF model directory")
    ap.add_argument("--llama-cpp", required=True, help="Path to llama.cpp checkout")
    ap.add_argument("--llama-bin", required=True, help="Path to built llama.cpp bin dir")
    ap.add_argument("--out-dir", required=True, help="Output directory")
    ap.add_argument("--name", required=True, help="Base filename for output GGUFs")
    ap.add_argument("--outtype", default="bf16", choices=["f16", "bf16"], help="Unquantized GGUF dtype")
    ap.add_argument("--quants", nargs="+", default=["Q4_K_M", "Q4_0"], help="Quantization types to emit")
    ap.add_argument("--calib-jsonl", help="Optional JSONL to build an importance matrix")
    ap.add_argument("--copy-decision-meta-from", help="Optional reference GGUF for /v1/systemone metadata")
    args = ap.parse_args()

    llama_cpp = Path(args.llama_cpp)
    llama_bin = Path(args.llama_bin)
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    base_gguf = out_dir / f"{args.name}-{args.outtype}.gguf"
    print(f"[1/3] Converting {args.merged_hf} -> {base_gguf}", flush=True)
    subprocess.run(
        [
            sys.executable,
            str(llama_cpp / "convert_hf_to_gguf.py"),
            args.merged_hf,
            "--outfile",
            str(base_gguf),
            "--outtype",
            args.outtype,
        ],
        check=True,
    )

    if args.copy_decision_meta_from:
        print("[1.5/3] Copying /v1/systemone metadata", flush=True)
        copy_decision_metadata(llama_cpp, Path(args.copy_decision_meta_from), base_gguf)

    imatrix_path: Path | None = None
    if args.calib_jsonl:
        calib_txt = build_calibration_text(Path(args.calib_jsonl), out_dir / f"{args.name}-calib.txt")
        imatrix_path = out_dir / f"{args.name}-imatrix.dat"
        print(f"[2/3] Computing importance matrix -> {imatrix_path}", flush=True)
        subprocess.run(
            [
                str(llama_bin / "llama-imatrix"),
                "-m",
                str(base_gguf),
                "-f",
                str(calib_txt),
                "-o",
                str(imatrix_path),
                "-ngl",
                "99",
                "--chunks",
                "64",
            ],
            check=True,
        )

    for q in args.quants:
        q_gguf = out_dir / f"{args.name}-{q}.gguf"
        print(f"[3/3] Quantizing -> {q_gguf}", flush=True)
        cmd = [str(llama_bin / "llama-quantize")]
        if imatrix_path is not None:
            cmd += ["--imatrix", str(imatrix_path)]
        cmd += [str(base_gguf), str(q_gguf), q]
        subprocess.run(cmd, check=True)
        print(f"Ready: {q_gguf}", flush=True)


if __name__ == "__main__":
    main()
