# /// script
# requires-python = ">=3.11"
# dependencies = ["pyarrow==21.0.0", "fsspec[http]==2025.9.0", "aiohttp==3.12.15", "requests==2.32.5"]
# ///
"""Build one long multi-speaker Danish clip from FT Speech (Danish parliament).

FT Speech (https://ftspeech.github.io/, mirrored at
https://huggingface.co/datasets/alexandrainst/ftspeech) cuts public
Folketinget debates into utterances. Utterance ids look like
S018_20101_M024_P00031-4: speaker, session, meeting, paragraph-segment.

Steps:
  scan  OUT_DIR             read only the utterance_id/speaker_id columns of
                            every test shard (HTTP range reads) and write
                            OUT_DIR/index.jsonl; print the meetings with the
                            most speakers and audio.
  build OUT_DIR MEETING [MAX_MINUTES]
                            fetch only the row groups holding MEETING
                            (e.g. 20101_M024), order its utterances by
                            paragraph and segment, join them with 0.4 s of
                            silence into OUT_DIR/MEETING.wav (16 kHz mono
                            s16), and write OUT_DIR/MEETING.jsonl, a
                            one-row manifest whose text is the references
                            joined in the same order.

The clip is public parliamentary speech; nothing from a private meeting.
"""

import io
import json
import re
import sys
import wave
from collections import defaultdict
from pathlib import Path

import fsspec
import pyarrow.parquet as pq
import requests

REPO = "alexandrainst/ftspeech"
API = f"https://huggingface.co/api/datasets/{REPO}/tree/main/data"
BASE = f"https://huggingface.co/datasets/{REPO}/resolve/main/"
ID = re.compile(r"^(S\d+)_(\d+)_(M\d+)_P(\d+)-(\d+)$")
GAP_S = 0.4


def shards() -> list[str]:
    files = requests.get(API, timeout=60).json()
    return sorted(f["path"] for f in files if "/test_" in f["path"] and f["path"].endswith(".parquet"))


def open_parquet(path: str) -> pq.ParquetFile:
    fs = fsspec.filesystem("http", block_size=2**20)
    return pq.ParquetFile(fs.open(BASE + path, "rb"))


def scan(out: Path) -> None:
    rows = []
    for path in shards():
        pf = open_parquet(path)
        for rg in range(pf.num_row_groups):
            table = pf.read_row_group(rg, columns=["utterance_id", "speaker_id"])
            for uid, spk in zip(table["utterance_id"].to_pylist(), table["speaker_id"].to_pylist()):
                rows.append({"shard": path, "row_group": rg, "id": uid, "speaker": spk})
        print(path, pf.num_row_groups, "row groups", file=sys.stderr)
    with open(out / "index.jsonl", "w") as f:
        for row in rows:
            f.write(json.dumps(row) + "\n")
    meetings = defaultdict(lambda: {"speakers": set(), "n": 0, "groups": set()})
    for row in rows:
        m = ID.match(row["id"])
        if not m:
            continue
        key = f"{m.group(2)}_{m.group(3)}"
        meetings[key]["speakers"].add(m.group(1))
        meetings[key]["n"] += 1
        meetings[key]["groups"].add((row["shard"], row["row_group"]))
    ranked = sorted(meetings.items(), key=lambda kv: (len(kv[1]["speakers"]), kv[1]["n"]), reverse=True)
    for key, v in ranked[:15]:
        print(key, "speakers", len(v["speakers"]), "utterances", v["n"], "row groups", len(v["groups"]))


def build(out: Path, meeting: str, max_minutes: float) -> None:
    index = [json.loads(line) for line in open(out / "index.jsonl")]
    wanted = [r for r in index if f"_{meeting}_" in r["id"]]
    groups = sorted({(r["shard"], r["row_group"]) for r in wanted})
    utterances = []
    for shard, rg in groups:
        table = open_parquet(shard).read_row_group(rg, columns=["utterance_id", "speaker_id", "sentence", "audio"])
        for uid, spk, text, audio in zip(*(table[c].to_pylist() for c in ["utterance_id", "speaker_id", "sentence", "audio"])):
            m = ID.match(uid)
            if m and f"{m.group(2)}_{m.group(3)}" == meeting:
                utterances.append((int(m.group(4)), int(m.group(5)), uid, spk, text, audio["bytes"]))
    utterances.sort()

    frames, texts, speakers, turns = [], [], [], 0
    total = 0.0
    gap = b"\x00\x00" * int(16000 * GAP_S)
    for _, _, uid, spk, text, data in utterances:
        with wave.open(io.BytesIO(data)) as w:
            assert w.getframerate() == 16000 and w.getnchannels() == 1 and w.getsampwidth() == 2, uid
            pcm = w.readframes(w.getnframes())
            seconds = w.getnframes() / 16000
        if total + seconds > max_minutes * 60:
            break
        if not speakers or speakers[-1] != spk:
            turns += 1
        frames += [pcm, gap]
        texts.append(text)
        speakers.append(spk)
        total += seconds + GAP_S

    wav_path = out / f"{meeting}.wav"
    with wave.open(str(wav_path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(16000)
        w.writeframes(b"".join(frames))
    row = {"id": meeting, "wav": str(wav_path.resolve()), "text": " ".join(texts), "seconds": round(total, 3)}
    (out / f"{meeting}.jsonl").write_text(json.dumps(row, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"{meeting}: {len(texts)} utterances, {len(set(speakers))} speakers, {turns} turns, {total / 60:.1f} min")


def main() -> None:
    out = Path(sys.argv[2])
    out.mkdir(parents=True, exist_ok=True)
    if sys.argv[1] == "scan":
        scan(out)
    else:
        build(out, sys.argv[3], float(sys.argv[4]) if len(sys.argv) > 4 else 20.0)


if __name__ == "__main__":
    main()
