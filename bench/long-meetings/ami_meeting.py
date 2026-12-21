#!/usr/bin/env python3
"""Joins AMI meetings (public, CC BY 4.0) into one long meeting as an Attune
JSON transcript, the kind Load Transcript… reads, and writes its answer key:
each joined meeting's actions and decisions as the AMI annotators wrote them
in its abstract, with the start times of the transcript lines they linked to
each (the extractive summary's links), on the joined meeting's clock.

    ami_meeting.py <ami_public_manual folder> <out.json> <key.json> MEETING...

The annotations are `ami_public_manual_1.6.2.zip` from the AMI corpus
(groups.inf.ed.ac.uk/ami), unpacked. The transcript is the manual word
annotation, made to read as one microphone's transcript would: a speaker's
words in time order make a turn, cut after each sentence's end; truncated
words are dropped; an interjection of at most two words inside another
speaker's talk (who goes on within 1.5 s) is dropped, as one mixed channel
loses it. Each meeting follows the last after 30 s. Speakers are named by
their role and team ("Project Manager 1"), a team per series.
"""
import sys, os, re, json, glob
import xml.etree.ElementTree as ET
NITE = "{http://nite.sourceforge.net/}"
ROLES = {"PM": "Project Manager", "ME": "Marketing Expert", "UI": "Interface Designer", "ID": "Industrial Designer"}
root, out, keyout, meetings = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4:]
meta = ET.parse(os.path.join(root, "corpusResources", "meetings.xml")).getroot()

def words_of(meeting):
    """{(agent, word id): (start, end, text, punc)} and per-agent ordered lists."""
    table = {}
    for f in sorted(glob.glob(os.path.join(root, "words", f"{meeting}.*.words.xml"))):
        agent = os.path.basename(f).split(".")[1]
        for w in ET.parse(f).getroot():
            wid = w.get(NITE + "id")
            if w.tag != "w" or w.get("starttime") is None:
                continue
            table[wid] = (agent, float(w.get("starttime")), float(w.get("endtime")), w.text or "",
                          w.get("punc") == "true", w.get("trunc") == "true")
    return table

def span_ids(href):
    # file.xml#id(a)..id(b)  or  #id(a)
    m = re.search(r"#id\(([^)]+)\)(?:\.\.id\(([^)]+)\))?", href)
    a, b = m.group(1), m.group(2) or m.group(1)
    pre, na = a.rsplit("words", 1); _, nb = b.rsplit("words", 1)
    return [f"{pre}words{i}" for i in range(int(na), int(nb) + 1)]

turns, key, offset, team = [], [], 0.0, 0
for meeting in meetings:
    series = meeting[:-1]
    m = meta.find(f".//meeting[@observation='{meeting}']")
    names = {}
    for sp in m.findall("speaker"):
        names[sp.get("nxt_agent")] = sp.get("global_name")
    table = words_of(meeting)
    # Team number by series, in order of first appearance.
    if not turns or turns[-1]["series"] != series:
        team += 1
    role = {sp.get("nxt_agent"): f"{ROLES[sp.get('role')]} {team}" for sp in m.findall("speaker")}
    words = [w for w in sorted(table.values(), key=lambda w: (w[1], w[2])) if not w[5]]
    # Runs of one speaker's words in time order, punctuation attached.
    runs = []
    for agent, start, end, text, punc, trunc in words:
        if punc:
            for r in reversed(runs):
                if r["agent"] == agent:
                    r["words"][-1][2] += text
                    break
            continue
        if runs and runs[-1]["agent"] == agent:
            runs[-1]["words"].append([start, end, text])
        else:
            runs.append({"agent": agent, "words": [[start, end, text]]})
    # An interjection of at most two words inside another speaker's talk
    # (that speaker goes on within 1.5 s) is dropped, as one mixed channel
    # loses it; the talk around it joins up again.
    changed = True
    while changed:
        changed = False
        for i in range(1, len(runs) - 1):
            a, r, b = runs[i - 1], runs[i], runs[i + 1]
            if len(r["words"]) <= 2 and a["agent"] == b["agent"] != r["agent"] and b["words"][0][0] - a["words"][-1][1] <= 1.5:
                a["words"].extend(b["words"])
                del runs[i:i + 2]
                changed = True
                break
    # Turns: each run cut after each sentence end.
    for r in runs:
        current = None
        for start, end, text in r["words"]:
            if current is None:
                current = {"speaker": role[r["agent"]], "series": series, "start": start + offset, "end": end + offset, "text": text}
            else:
                current["text"] += " " + text
                current["end"] = end + offset
            if text[-1] in ".?!":
                turns.append(current); current = None
        if current:
            turns.append(current)
    # The key: abstract actions and decisions, located by their summlinks.
    absfile = os.path.join(root, "abstractive", f"{meeting}.abssumm.xml")
    abs_root = ET.parse(absfile).getroot()
    sentences = {}
    for section in ("actions", "decisions"):
        for sec in abs_root.findall(section):
            for s in sec.findall("sentence"):
                sentences[s.get(NITE + "id")] = {"meeting": meeting, "kind": section[:-1], "text": (s.text or "").strip(), "times": []}
    da = {}
    for f in glob.glob(os.path.join(root, "dialogueActs", f"{meeting}.*.dialog-act.xml")):
        for d in ET.parse(f).getroot():
            child = d.find(NITE + "child")
            if child is not None:
                da[d.get(NITE + "id")] = span_ids(child.get("href"))
    link = os.path.join(root, "extractive", f"{meeting}.summlink.xml")
    if os.path.exists(link):
        for sl in ET.parse(link).getroot():
            ptr = {p.get("role"): p.get("href") for p in sl.findall(NITE + "pointer")}
            sid = re.search(r"#id\(([^)]+)\)", ptr.get("abstractive", "")).group(1)
            did = re.search(r"#id\(([^)]+)\)", ptr.get("extractive", "")).group(1)
            if sid in sentences and did in da:
                ws = [table[w] for w in da[did] if w in table]
                if ws:
                    sentences[sid]["times"].append(round(min(w[1] for w in ws) + offset, 1))
    for s in sentences.values():
        s["times"] = sorted(set(s["times"]))
        key.append(s)
    offset = max(t["end"] for t in turns) + 30.0
turns.sort(key=lambda t: t["start"])
for t in turns:
    t.pop("series")
    t["start"] = round(t["start"], 2); t["end"] = round(t["end"], 2)
title = "AMI " + " + ".join(meetings)
json.dump({"title": title, "language": "en", "turns": turns}, open(out, "w"), indent=0)
json.dump(key, open(keyout, "w"), indent=1)
print(f"{len(turns)} turns, {turns[-1]['end']/60:.1f} min, {sum(len(t['text'].split()) for t in turns)} words; key: {len(key)} items, {sum(1 for k in key if k['times'])} located")
