# /// script
# requires-python = ">=3.11"
# dependencies = ["pyarrow==21.0.0"]
# ///
"""Build a manifest from the Alvenir Danish ASR eval set (CC-BY-4.0).

https://huggingface.co/datasets/Alvenir/alvenir_asr_da_eval, one config's
test parquet (e.g. wiki/test-00000-of-00001.parquet). It is out of domain
for the Danish Whisper fine-tune, whose training data lists CoRal, Common
Voice, FLEURS, FTSpeech and NST but not Alvenir.

Takes every STRIDE-th row (sorted by file name) so the subset spans the
speakers, converts each clip to 16 kHz mono s16 WAV with ffmpeg, and writes
OUT_DIR/manifest.jsonl rows {"id", "wav", "text", "seconds"}.

Usage: uv run prep_alvenir.py PARQUET OUT_DIR [STRIDE]
"""

import json
import subprocess
import sys
import wave
from pathlib import Path

import pyarrow.parquet as pq


def main() -> None:
    parquet, out = Path(sys.argv[1]), Path(sys.argv[2])
    stride = int(sys.argv[3]) if len(sys.argv) > 3 else 1
    wav_dir = out / "wav"
    wav_dir.mkdir(parents=True, exist_ok=True)
    table = pq.read_table(parquet, columns=["audio", "sentence", "file_name", "id_speaker"]).to_pylist()
    table.sort(key=lambda r: r["file_name"])
    rows, speakers = [], set()
    for row in table[::stride]:
        uid = Path(row["file_name"]).stem
        path = wav_dir / f"{uid}.wav"
        subprocess.run(
            ["ffmpeg", "-loglevel", "error", "-y", "-i", "pipe:0", "-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le", str(path)],
            input=row["audio"]["bytes"],
            check=True,
        )
        with wave.open(str(path)) as w:
            seconds = w.getnframes() / w.getframerate()
        speakers.add(row["id_speaker"])
        rows.append({"id": uid, "wav": str(path.resolve()), "text": row["sentence"], "seconds": round(seconds, 3)})
    with open(out / "manifest.jsonl", "w", encoding="utf-8") as f:
        for row in rows:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")
    total = sum(r["seconds"] for r in rows)
    print(f"{len(rows)} of {len(table)} utterances, {len(speakers)} speakers, {total / 3600:.2f} h")


if __name__ == "__main__":
    main()
