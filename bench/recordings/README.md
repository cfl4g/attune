# Real recordings

The meetings speaker work is judged on: 36 public recordings of real people (33 meetings,
7.6 hours, two to ten people), each pinned by SHA-256 in `manifest.json` with its source,
licence, speaker count, conditions and whether each speaker model trained on it. The
synthetic meetings (`bench/diar/make_meetings.py`, `bench/quality/make_meetings.py`) stay
for quick checks of the harness, not for deciding anything about speakers.

Nothing here is committed but the manifest, the attribution and the fetcher; the audio
keeps its licence (`ATTRIBUTION.md`).

## Fetch

```sh
uv run --no-project --with soundfile python -I bench/recordings/fetch.py --fetch
python3 -I bench/recordings/fetch.py          # check only: every pin, no network
```

It writes `target/recordings/<name>/` (`--out` for elsewhere): `meeting.wav` (16 kHz
mono, what `bench/diar` plays), `microphone.wav` (a link to it, what the quality check
plays), `reference.tsv` and the downloaded sources, and `target/recordings/beside/`, the
beside workload. About 1.7 GB on disk, 1.5 GB of it downloaded (19 minutes here); a file already there and
matching its pin is kept, so an interrupted fetch continues. `--only notsofar-32020,beside`
fetches a few. `soundfile` is only needed for AISHELL-4's FLAC; everything else is the
standard library.

## Which recordings are a fair test of which engine

A score on a recording a model trained on says what it remembers, not how it does on a
new meeting. Judge an engine on the recordings it has not seen; use the rest to see how
many voices it can keep apart.

| Corpus | Recordings | People | Conditions | Nemotron 3 (Mac) | Sortformer v2.1 |
| --- | --- | --- | --- | --- | --- |
| NOTSOFAR-1 eval | 15: three at each count | 3, 4, 5, 6, 7 | English meetings, one distant microphone, about 6 to 8 min | **fair**: trained on train and dev | **fair**: reports eval apart |
| AMI test | 6: ES2004a, IS1009a, TS3003a, each headset mix and distant array | 4 | English, 14 to 25 min | **fair**: trained on train and dev | **fair**: reports test apart |
| AISHELL-4 test | 3 | 5, 6, 7 | Mandarin, one distant array channel, 37 min | **fair**: trained on train | splits not disclosed: a check, not a verdict |
| VoxConverse test | 12: three at each count | 2, 8, 9, 10 | broadcast and web video, edited, 5 to 20 min | **not fair: trained on these** | splits not disclosed: a check, not a verdict |

- The fair core is NOTSOFAR, AMI and AISHELL-4: 3 to 7 people. Nothing fair covers 8 to
  10 people yet; VoxConverse there shows only whether an engine keeps that many voices
  apart.
- NOTSOFAR's three meetings at 3, 6 and 7 people each share their people and room; they
  are three meetings of one group, not three groups. AMI's two conditions are the same
  meeting heard twice: keep them paired.
- Every reference gives who spoke when; only NOTSOFAR's has the words. The quality
  check's speaker measures (right speaker for words, first label, relabelled) come from
  times and hold for every English recording; word error rate and speaker-attributed
  word error rate are NOTSOFAR's only. AISHELL-4 is Mandarin, which the English
  recognizer does not hear as words: judge its labels with `bench/diar`.
- Not covered: unseen meetings of 8 to 10 people, Danish, audio through a call's codec.
  AliMeeting's test set (Mandarin, 2 to 4 people, CC BY-SA 4.0) is the next fair
  addition.

## What uses it

- **Speaker accuracy**: `bench/diar` over the whole set
  (`--fixtures target/recordings`; its README).
- **Words and names through the ledger**: the quality check over the set at burst pace
  (`ATTUNE_QUALITY_MEETINGS=target/recordings ATTUNE_QUALITY_PACE=burst`;
  `bench/quality/README.md`).
- **Keeping up beside the recognizers**: `bench/quality/beside.py` plays the `beside`
  pair as a call: AMI ES2004a's first headset as the microphone, cut to the length of
  NOTSOFAR MTG_32100 (seven people) as the system audio. Two independent recordings: a
  load, not a conversation.
- **A name that changed**: `bench/quality/name_trace.sh` on one recording.

## Adding a recording

Pick it before running any engine on it, read its licence, find out whether each speaker
model trained on it, then add it to `manifest.json` with every file's URL (at a fixed
revision) and SHA-256, and to `ATTRIBUTION.md`. A derived file (a reference, a channel)
is made in `fetch.py` and pinned too, so every machine makes the same bytes.
