"""Count non-Danish spellings in hypothesis files, a sign of drift into
Swedish, Norwegian or German. Markers: the letters ä, ö, ü and ß (not Danish), the
Swedish/Norwegian-only words och, inte, är, ikkje, kva, eg, hvorleis, and the
German-only words und, ist, nicht, die, das, wird.
Usage: python3 drift.py MANIFEST HYP.jsonl...
Prints, per file: utterances with a marker in the hypothesis but none in the reference."""
import json, re, sys
MARK = re.compile(r"[äöüß]|\b(och|inte|är|ikkje|kva|eg|hvorleis|und|ist|nicht|die|das|wird)\b", re.I)
refs = {json.loads(l)["id"]: json.loads(l)["text"] for l in open(sys.argv[1])}
for path in sys.argv[2:]:
    rows = [json.loads(l) for l in open(path)]
    hits = [r for r in rows if MARK.search(r["text"]) and not MARK.search(refs.get(r["id"], ""))]
    print(f"{path.split('/')[-1]}: {len(hits)} of {len(rows)}", "|", "; ".join(r["text"][:60] for r in hits[:3]))
