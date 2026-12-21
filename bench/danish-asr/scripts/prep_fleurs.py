# /// script
# requires-python = ">=3.11"
# ///
"""Build the FLEURS Danish test manifest.

Inputs (from https://huggingface.co/datasets/google/fleurs, data/da_dk/):
  test.tsv       columns: id, file, raw transcription, normalized, ...
  test.tar.gz    the 16 kHz mono WAV files

Writes OUT_DIR/wav/*.wav (16 kHz mono s16, resampled with ffmpeg only if
needed) and OUT_DIR/manifest.jsonl with one row per utterance:
  {"id", "wav", "text", "seconds"}
"text" is the raw transcription (cased, punctuated, digits as written).

Usage: uv run prep_fleurs.py TEST_TSV TEST_TAR_GZ OUT_DIR
"""

import json
import subprocess
import sys
import tarfile
import wave
from pathlib import Path


def main() -> None:
    tsv, tar_path, out = Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3])
    wav_dir = out / "wav"
    wav_dir.mkdir(parents=True, exist_ok=True)

    with tarfile.open(tar_path) as tar:
        for member in tar.getmembers():
            name = Path(member.name).name
            if not member.isfile() or not name.endswith(".wav"):
                continue
            data = tar.extractfile(member).read()
            (wav_dir / name).write_bytes(data)

    rows = []
    for line in tsv.read_text(encoding="utf-8").splitlines():
        cols = line.split("\t")
        file, text = cols[1], cols[2]
        path = wav_dir / file
        # FLEURS ships 32-bit float WAV; every runner reads the same 16-bit PCM copy.
        try:
            with wave.open(str(path)) as w:
                ok = w.getframerate() == 16000 and w.getnchannels() == 1 and w.getsampwidth() == 2
        except wave.Error:
            ok = False
        if not ok:
            tmp = path.with_suffix(".tmp.wav")
            subprocess.run(
                ["ffmpeg", "-loglevel", "error", "-y", "-i", str(path), "-ar", "16000", "-ac", "1",
                 "-c:a", "pcm_s16le", str(tmp)],
                check=True,
            )
            tmp.replace(path)
        with wave.open(str(path)) as w:
            seconds = w.getnframes() / w.getframerate()
        rows.append({"id": Path(file).stem, "wav": str(path.resolve()), "text": text, "seconds": round(seconds, 3)})

    with open(out / "manifest.jsonl", "w", encoding="utf-8") as f:
        for row in rows:
            f.write(json.dumps(row, ensure_ascii=False) + "\n")
    total = sum(r["seconds"] for r in rows)
    print(f"{len(rows)} utterances, {total / 3600:.2f} h, ids unique: {len({r['id'] for r in rows}) == len(rows)}")


if __name__ == "__main__":
    main()
