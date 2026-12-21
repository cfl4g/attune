#!/usr/bin/env python3
"""Exports a merged H2O-Lightning-4B HF model to a /v1/systemone-ready GGUF.

Steps:
  1. Converts merged HF weights -> F16 GGUF via llama.cpp's convert_hf_to_gguf.py.
  2. Copies the required `/v1/systemone` metadata keys from the reference
     `h2o-lightning-4b-Q4_K_M.gguf` (`qwen35.decision.*`,
     `tokenizer.chat_template.systemone`, `tokenizer.chat_templates`) into the
     F16 GGUF so `llama-server` recognizes it as `h2o-lightning`.
  3. Optionally generates an importance matrix (`llama-imatrix`) from meeting
     states and quantizes to `Q4_K_M` (and any extra quants requested).
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

REQUIRED_DECISION_KEYS = (
    "qwen35.decision.type",
    "qwen35.decision.labels",
    "qwen35.decision.temperature.choice",
    "qwen35.decision.temperature.noul",
    "qwen35.decision.temperature.score",
    "qwen35.decision.temperature.image",
    "tokenizer.chat_template.systemone",
    "tokenizer.chat_templates",
)


def copy_decision_metadata(llama_cpp_dir: Path, ref_gguf: Path, target_gguf: Path) -> None:
    """Copies `/v1/systemone` KV metadata from ref_gguf into target_gguf using gguf-py."""
    sys.path.insert(0, str(llama_cpp_dir / "gguf-py"))
    import gguf  # type: ignore

    ref = gguf.GGUFReader(str(ref_gguf))
    tgt = gguf.GGUFReader(str(target_gguf))

    arch = str(tgt.fields["general.architecture"].contents())
    patched = target_gguf.with_suffix(".patched.gguf")
    writer = gguf.GGUFWriter(str(patched), arch=arch)

    copied = set()
    # 1. Copy all existing target KV fields (except keys we will overwrite from ref).
    for key, field in tgt.fields.items():
        if key in ("GGUF.version", "GGUF.tensor_count", "GGUF.kv_count"):
            continue
        if key in REQUIRED_DECISION_KEYS:
            continue
        _write_field(writer, gguf, key, field)

    # 2. Inject the exact decision metadata from the reference H2O-Lightning GGUF.
    for key in REQUIRED_DECISION_KEYS:
        if key in ref.fields:
            _write_field(writer, gguf, key, ref.fields[key])
            copied.add(key)

    missing = {"qwen35.decision.type", "qwen35.decision.labels", "tokenizer.chat_template.systemone"} - copied
    if missing:
        raise RuntimeError(f"Reference GGUF {ref_gguf} is missing required keys: {sorted(missing)}")

    # 3. Stream all tensors unchanged.
    for tensor in tgt.tensors:
        writer.add_tensor(tensor.name, tensor.data, raw_dtype=tensor.tensor_type)

    writer.write_header_to_file()
    writer.write_kv_data_to_file()
    writer.write_tensors_to_file()
    writer.close()

    patched.replace(target_gguf)
    print(f"Injected {len(copied)} /v1/systemone metadata keys into {target_gguf}")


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


def build_calibration_text(jsonl_path: Path, out_txt: Path, max_records: int = 200) -> Path:
    seen_states: set[str] = set()
    chunks: list[str] = []
    with open(jsonl_path, encoding="utf-8") as f:
        for line in f:
            rec = json.loads(line)
            if rec["state"] in seen_states:
                continue
            seen_states.add(rec["state"])
            chunks.append(rec["prompt"])
            if len(chunks) >= max_records:
                break
    out_txt.write_text("\n\n".join(chunks), encoding="utf-8")
    return out_txt


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--merged-hf", required=True, help="Merged HF model directory from train_lora.py --merge")
    ap.add_argument("--ref-gguf", required=True, help="Reference h2o-lightning-4b-Q4_K_M.gguf for metadata copy")
    ap.add_argument("--llama-cpp", required=True, help="Path to llama.cpp source checkout (b12823)")
    ap.add_argument("--llama-bin", required=True, help="Path to built llama.cpp bin dir (llama-quantize, llama-imatrix)")
    ap.add_argument("--out-dir", required=True, help="Output directory for GGUF artifacts")
    ap.add_argument("--quants", nargs="+", default=["Q4_K_M", "Q5_K_M"], help="Quantization types to emit")
    ap.add_argument("--calib-jsonl", help="Optional JSONL to build an importance matrix (recommended for Q4_K_M)")
    ap.add_argument("--name", default="attune-lightning-4b", help="Base filename for output GGUFs")
    args = ap.parse_args()

    llama_cpp = Path(args.llama_cpp)
    llama_bin = Path(args.llama_bin)
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    f16_gguf = out_dir / f"{args.name}-f16.gguf"
    print(f"[1/3] Converting {args.merged_hf} -> {f16_gguf}")
    subprocess.run(
        [
            sys.executable,
            str(llama_cpp / "convert_hf_to_gguf.py"),
            args.merged_hf,
            "--outfile",
            str(f16_gguf),
            "--outtype",
            "f16",
        ],
        check=True,
    )

    print("[2/3] Copying /v1/systemone metadata from reference GGUF")
    copy_decision_metadata(llama_cpp, Path(args.ref_gguf), f16_gguf)

    imatrix_path: Path | None = None
    if args.calib_jsonl:
        calib_txt = build_calibration_text(Path(args.calib_jsonl), out_dir / "calib.txt")
        imatrix_path = out_dir / "imatrix.dat"
        print(f"[2.5/3] Computing importance matrix -> {imatrix_path}")
        subprocess.run(
            [
                str(llama_bin / "llama-imatrix"),
                "-m",
                str(f16_gguf),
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
        print(f"[3/3] Quantizing -> {q_gguf}")
        cmd = [str(llama_bin / "llama-quantize")]
        if imatrix_path is not None:
            cmd += ["--imatrix", str(imatrix_path)]
        cmd += [str(f16_gguf), str(q_gguf), q]
        subprocess.run(cmd, check=True)
        print(f"Ready: {q_gguf}")


if __name__ == "__main__":
    main()
