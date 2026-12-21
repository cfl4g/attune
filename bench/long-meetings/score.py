#!/usr/bin/env python3
"""Scores a run of `examples/outcomes` on the long AMI meeting against its
key: how many key items it found, and for each whether the outcome's first
evidence (the place its card opens) and any of its evidence lie within 2
minutes of a transcript line the AMI annotators linked to the item.

    score.py <key.json> <run output> <match.json>

`match.json` maps key items to the titles of the outcomes that state them,
matched by reading both: {"1": ["Industrial Designer to ..."], ...}. The key
is cut to TS3007a-d and TS3006a-c (the first 39 items, the meeting cut at
261 minutes); AMI's item 6 names two actions, so it counts as 6a and 6b.
"""
import json, re, sys
key = json.load(open(sys.argv[1]))
run = open(sys.argv[2]).read()
match = json.load(open(sys.argv[3]))
def secs(h): a, b, c = map(int, h.split(":")); return a*3600 + b*60 + c
outs = {}
for m in re.finditer(r"^- \[([^\]]+)\] (.+?)(?: \(owner [^)]*\))? @ ([\d:, ]+)$", run, re.M):
    outs[m.group(2)] = sorted(secs(t) for t in m.group(3).split(", "))
# Key items 1..39 (TS3007a-d, TS3006a-c), item 6 split in two.
items = []
for i, k in enumerate(key[:39], 1):
    if i == 6:
        items += [("6a", k), ("6b", k)]
    else:
        items.append((str(i), k))
found = first_ok = any_ok = 0
for name, k in items:
    titles = match.get(name, [])
    if not titles:
        continue
    for t in titles:
        assert t in outs, t
    found += 1
    near = lambda s: any(abs(s - l) <= 120 for l in k["times"])
    f = any(near(outs[t][0]) for t in titles)
    a = any(near(s) for t in titles for s in outs[t])
    first_ok += f; any_ok += a
    print(f"{name:>3} first {'ok ' if f else 'off'} any {'ok ' if a else 'off'}  {k['text'][:60]}")
print(f"found {found} of {len(items)}; first evidence within 2 min of a linked line {first_ok}, any evidence {any_ok}; outcomes {len(outs)}")
