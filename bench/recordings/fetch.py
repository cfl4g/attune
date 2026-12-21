#!/usr/bin/env python3
"""Fetches and checks the real recordings that speaker work is judged on.

    fetch.py [--out target/recordings] [--fetch] [--only name,name]

Without --fetch it only checks: every recording's meeting.wav and
reference.tsv, and the beside workload's two tracks, must be on disk with
the SHA-256 that manifest.json pins. With --fetch it first downloads what is
missing from the pinned public sources (each source checked against its
pin before it is kept) and makes the files derived from them. A derived
file is made the same way every time, so its pin holds on any machine.

What it writes, under --out:

    <recording>/meeting.wav      16 kHz mono, what bench/diar plays
    <recording>/microphone.wav   a link to meeting.wav, what the quality check plays
    <recording>/reference.tsv    who spoke when (and, for NOTSOFAR, what they said)
    <recording>/source.*         the downloaded sources the reference is made from
    beside/microphone.wav        the beside workload's microphone track
    beside/system.wav            a link to notsofar-32100's meeting.wav

AISHELL-4's audio comes as eight-channel FLAC; making its meeting.wav needs
the soundfile package (`uv run --no-project --with soundfile python -I ...`).
Everything else is the standard library. Recordings and references keep their
licences (ATTRIBUTION.md); none of it is committed.

The manifest pins each file by SHA-256 with where it came from, as Hex pins
its test clips (`tests/fixtures/vocabulary/manifest.json`, anomalyco/hex@e117dbe).
"""
import argparse
import csv
import hashlib
import http.client
import io
import json
import os
import sys
import time
import urllib.error
import urllib.request
import wave
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
CHUNK = 1 << 20


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        while block := f.read(CHUNK):
            digest.update(block)
    return digest.hexdigest()


def check(path, pinned):
    actual = sha256(path)
    if actual != pinned:
        raise SystemExit(f"{path}: SHA-256 {actual}, the manifest pins {pinned}")


def keep(path, write, pinned):
    """Writes `path` through a partial file, checks it, then moves it in place."""
    partial = path + ".partial"
    write(partial)
    check(partial, pinned)
    os.replace(partial, path)


def download(url, path):
    with urllib.request.urlopen(url, timeout=120) as source, open(path, "wb") as out:
        while block := source.read(CHUNK):
            out.write(block)


class RemoteFile(io.RawIOBase):
    """A file on a web server read by HTTP byte ranges, so `zipfile` can take
    a few members out of VoxConverse's 6 GB archive without downloading it."""

    def __init__(self, url):
        self.url = url
        self.pos = 0
        with urllib.request.urlopen(self._request("bytes=-65536"), timeout=30) as r:
            if r.status != 206:
                raise SystemExit(f"{url}: the server does not serve byte ranges")
            self.size = int(r.headers["Content-Range"].split("/")[-1])
            self.tail = r.read()

    def _request(self, ranges):
        return urllib.request.Request(self.url, headers={"Range": ranges})

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, offset, whence=0):
        self.pos = {0: offset, 1: self.pos + offset, 2: self.size + offset}[whence]
        return self.pos

    def read(self, n=-1):
        n = self.size - self.pos if n < 0 else min(n, self.size - self.pos)
        if n <= 0:
            return b""
        tail_start = self.size - len(self.tail)
        if self.pos >= tail_start:
            data = self.tail[self.pos - tail_start:self.pos - tail_start + n]
        else:
            data = self._fetch(self.pos, n)
        self.pos += len(data)
        return data

    def _fetch(self, start, n):
        # 4 MB a request, three tries each: the mirror drops long transfers.
        parts, done, failures = [], 0, 0
        while done < n:
            end = min(start + n, start + done + 4 * CHUNK) - 1
            try:
                with urllib.request.urlopen(self._request(f"bytes={start + done}-{end}"), timeout=60) as r:
                    try:
                        chunk = r.read()
                    except http.client.IncompleteRead as cut:
                        chunk = cut.partial
                if not chunk:
                    raise OSError("empty range")
                parts.append(chunk)
                done += len(chunk)
                failures = 0
            except (OSError, urllib.error.URLError):
                failures += 1
                if failures == 3:
                    raise
                time.sleep(2)
        return b"".join(parts)


archives = {}


def from_archive(url, member, path):
    if url not in archives:
        archives[url] = zipfile.ZipFile(RemoteFile(url))
    with open(path, "wb") as out:
        out.write(archives[url].read(member))


def first_channel(flac, path):
    """Channel 0 of an eight-channel 16 kHz FLAC as 16-bit mono WAV."""
    import soundfile  # only AISHELL-4 needs it

    with soundfile.SoundFile(flac) as source, soundfile.SoundFile(
        path, mode="w", samplerate=source.samplerate, channels=1, subtype="PCM_16", format="WAV"
    ) as out:
        if source.samplerate != 16000 or source.channels != 8:
            raise SystemExit(f"{flac}: expected 8 channels at 16 kHz")
        for block in source.blocks(blocksize=160000, dtype="int16", always_2d=True):
            out.write(block[:, 0])


HEADER = ["utterance", "speaker", "start", "end", "kind", "text"]


def notsofar_reference(transcription, path):
    """Each person's words, annotation tags left out, joined into one line
    while the gap to the next word is at most 0.3 s; lines by start."""
    spans = []
    for turn in json.load(open(transcription)):
        group = []
        for word in (w for w in turn["word_timing"] if not w[0].startswith("<")):
            if group and word[1] - group[-1][2] > 0.3:
                spans.append((turn["speaker_id"], group))
                group = []
            group.append(word)
        if group:
            spans.append((turn["speaker_id"], group))
    spans.sort(key=lambda span: span[1][0][1])
    with open(path, "w") as out:
        out.write("\t".join(HEADER) + "\n")
        for i, (who, words) in enumerate(spans):
            text = " ".join(w[0] for w in words)
            out.write(f"{i}\t{who}\t{words[0][1]:.3f}\t{words[-1][2]:.3f}\tnotsofar-word-groups\t{text}\n")


def rttm_reference(rttm, path, corpus):
    """Who spoke when from an RTTM, with no text. The forms differ by corpus
    because the pinned references were first written that way: VoxConverse's
    times to the millisecond, AMI's and AISHELL-4's as Python prints them,
    through `csv` with its CRLF line ends."""
    lines = [line.split() for line in open(rttm).read().splitlines()]
    with open(path, "w", newline="") as out:
        if corpus == "VoxConverse":
            out.write("\t".join(HEADER) + "\n")
            for i, x in enumerate(lines):
                start, length = float(x[3]), float(x[4])
                out.write(f"{i}\t{x[7]}\t{start:.3f}\t{start + length:.3f}\tvoxconverse\t\n")
            return
        kind = {"AMI": "ami-only-words", "AISHELL4": "aishell4-test"}[corpus]
        writer = csv.writer(out, delimiter="\t")
        writer.writerow(HEADER)
        for i, x in enumerate(lines):
            writer.writerow([i, x[7], x[3], float(x[3]) + float(x[4]), kind, ""])


def link(target, path):
    if not os.path.lexists(path):
        os.symlink(target, path)


def recording(row, out, fetch):
    folder = os.path.join(out, row["name"])
    files = row["files"]
    path = lambda name: os.path.join(folder, name)
    if fetch:
        os.makedirs(folder, exist_ok=True)
        for name, info in files.items():
            if "url" not in info or os.path.exists(path(name)):
                continue
            if "zipMember" in info:
                keep(path(name), lambda p: from_archive(info["url"], info["zipMember"], p), info["sha256"])
            else:
                keep(path(name), lambda p: download(info["url"], p), info["sha256"])
        if not os.path.exists(path("meeting.wav")):  # AISHELL-4: made from the FLAC
            keep(path("meeting.wav"), lambda p: first_channel(path("source.flac"), p), files["meeting.wav"]["sha256"])
        if not os.path.exists(path("reference.tsv")):
            if row["corpus"] == "NOTSOFAR":
                make = lambda p: notsofar_reference(path("transcription.json"), p)
            else:
                make = lambda p: rttm_reference(path("source.rttm"), p, row["corpus"])
            keep(path("reference.tsv"), make, files["reference.tsv"]["sha256"])
        link("meeting.wav", path("microphone.wav"))
    for name in ("meeting.wav", "reference.tsv"):
        if not os.path.exists(path(name)):
            raise SystemExit(f"{path(name)} is missing; fetch it with --fetch")
        check(path(name), files[name]["sha256"])


def beside(spec, out, fetch):
    """The beside workload: a public headset recording as the microphone, cut
    to the length of an independent public meeting that plays as the system
    audio, so both tracks end together as the quality check needs."""
    folder = os.path.join(out, "beside")
    mic = spec["microphone"]
    microphone = os.path.join(folder, "microphone.wav")
    if fetch and not os.path.exists(microphone):
        os.makedirs(folder, exist_ok=True)
        source = os.path.join(folder, "source.wav")
        if not os.path.exists(source):
            keep(source, lambda p: download(mic["url"], p), mic["sourceSha256"])

        def cut(p):
            with wave.open(source) as src, wave.open(p, "wb") as dst:
                dst.setparams(src.getparams())
                dst.writeframes(src.readframes(mic["frames"]))

        keep(microphone, cut, mic["sha256"])
    if fetch:
        link(os.path.join("..", spec["system"], "meeting.wav"), os.path.join(folder, "system.wav"))
    if not os.path.exists(microphone):
        raise SystemExit(f"{microphone} is missing; fetch it with --fetch")
    check(microphone, mic["sha256"])


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--out", default=os.path.join(HERE, "..", "..", "target", "recordings"))
    p.add_argument("--fetch", action="store_true", help="download and make what is missing")
    p.add_argument("--only", help="comma-separated recording names (and 'beside')")
    a = p.parse_args()
    manifest = json.load(open(os.path.join(HERE, "manifest.json")))
    only = set(a.only.split(",")) if a.only else None
    names = {row["name"] for row in manifest["recordings"]} | {"beside"}
    if only and not only <= names:
        raise SystemExit(f"no recording {', '.join(sorted(only - names))} in the manifest")
    rows = [r for r in manifest["recordings"] if only is None or r["name"] in only]
    if only is None or "beside" in only:
        # The beside workload's system track is a recording of the set.
        system = manifest["beside"]["system"]
        rows += [r for r in manifest["recordings"] if r["name"] == system and r not in rows]
    for row in rows:
        recording(row, a.out, a.fetch)
        print("checked", row["name"], flush=True)
    if only is None or "beside" in only:
        beside(manifest["beside"], a.out, a.fetch)
        print("checked beside", flush=True)
    for archive in archives.values():
        archive.close()
    print(f"all {len(rows) + (only is None or 'beside' in only)} match the manifest in {os.path.abspath(a.out)}")


if __name__ == "__main__":
    main()
