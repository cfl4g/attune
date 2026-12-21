# /// script
# requires-python = ">=3.11"
# dependencies = ["jiwer==3.1.0"]
# ///
"""Score hypothesis JSONL files against a reference manifest.

One normalization for every system and dataset (applied to both sides):

1. Unicode NFKC, then lowercase.
2. Every character that is not a letter, digit or whitespace becomes a
   space (punctuation, hyphens, quotes; æ, ø and å are letters and stay).
3. Whitespace collapses to single spaces.

Numbers are not rewritten: "2006" and "to tusind og seks" differ. FLEURS
references write digits; FTSpeech references spell numbers out.

WER and CER are corpus-level: total edits over total reference words
(or characters, spaces excluded) across all utterances in the manifest.
An utterance missing from a hypothesis file counts as an empty hypothesis.

Usage: uv run score.py MANIFEST.jsonl HYP.jsonl [HYP.jsonl ...]
Prints one JSON object per hypothesis file.
"""

import json
import re
import sys
import unicodedata

import jiwer

_NOT_WORD = re.compile(r"[^\w\s]|_")


def normalize(text: str) -> str:
    text = unicodedata.normalize("NFKC", text).lower()
    text = _NOT_WORD.sub(" ", text)
    return " ".join(text.split())


def load_jsonl(path: str) -> list[dict]:
    with open(path, encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


def score(manifest: list[dict], hyps: dict[str, str]) -> dict:
    refs, outs = [], []
    empty_refs = 0
    for row in manifest:
        ref = normalize(row["text"])
        if not ref:
            empty_refs += 1
            continue
        refs.append(ref)
        outs.append(normalize(hyps.get(row["id"], "")))
    words = jiwer.process_words(refs, outs)
    chars = jiwer.process_characters(
        [r.replace(" ", "") for r in refs], [o.replace(" ", "") for o in outs]
    )
    n_words = sum(len(r.split()) for r in refs)
    return {
        "utterances": len(refs),
        "missing": sum(1 for row in manifest if row["id"] not in hyps),
        "empty_hyp": sum(1 for o in outs if not o),
        "ref_words": n_words,
        "wer": round(100 * words.wer, 2),
        "sub": words.substitutions,
        "del": words.deletions,
        "ins": words.insertions,
        "cer": round(100 * chars.cer, 2),
        "skipped_empty_refs": empty_refs,
    }


def main() -> None:
    manifest = load_jsonl(sys.argv[1])
    for path in sys.argv[2:]:
        hyps = {row["id"]: row["text"] for row in load_jsonl(path)}
        print(json.dumps({"hyp": path, **score(manifest, hyps)}, ensure_ascii=False))


if __name__ == "__main__":
    main()
