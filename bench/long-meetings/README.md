# Long meetings

How the outcomes and summary of a meeting too long for one request are checked, on public
material: AMI meetings (CC BY 4.0) joined into one meeting of five hours. ADR 0007, "Long
meetings are back", has the decision this informed.

| File | What it is |
| --- | --- |
| `ami_meeting.py` | Joins AMI meetings into an Attune JSON transcript (what Load Transcript… reads) and writes their answer key. |
| `score.py` | Scores a run of `examples/outcomes` against the key. |

## The meeting

```sh
# ami_public_manual_1.6.2.zip from groups.inf.ed.ac.uk/ami, unpacked into ami/
python3 bench/long-meetings/ami_meeting.py ami meeting.json key.json \
    TS3007a TS3007b TS3007c TS3007d TS3006a TS3006b TS3006c TS3006d
# 6531 turns, 310.3 min, 44602 words; key: 45 items, 44 located
```

One design team's four meetings, then a second team's, from the manual transcripts:
3,236 passages in the first 261 minutes, 144 words and 13 passages a minute. The script's
header says how the transcript is made to read as one microphone's would.

## The key

Not written by hand: each AMI scenario meeting has an abstract written by the corpus's
annotators, whose `actions` and `decisions` list what the meeting came to, and an
extractive summary that links each of those sentences to the transcript lines that state
it. `ami_meeting.py` writes each item with the start times of its linked lines, on the
joined meeting's clock. The run below is cut at 261 minutes, the end of TS3006c: 39
items, and item 6 names two actions, so 40.

## Running it

```sh
ATTUNE_LLAMA_SERVER=/path/to/llama-server cargo run --locked --release -p attune-agents \
    --example outcomes -- meeting.json gemma4-26B --minutes 261 > run.txt
python3 bench/long-meetings/score.py key.json run.txt match.json
```

`--live-map` maps the meeting first, as an import with the Live Map on is. The example
prints how far the parts have got, how much of the server's context each request took,
every outcome with its evidence times and the passage it opens, the summary and anything
missing. `match.json` names, for each key item, the outcomes that state it, by reading both.
A run takes the 26B: take the shared lock first (`mkdir /tmp/attune-26b.lock`).

## Results, 2026-11-12

Gemma 4 26B, llama-server b11823, one run, load average 15 to 26. The meeting was read
in 4 parts; 6 requests (the parts, the merge, the summary) took 403 s, the parts 23,697 to
28,559 prompt tokens each. 40 outcomes; 20 of the 40 key items found; for 13 of them the
earliest evidence, where the card opens, is within 2 minutes of a line the annotators
linked, for 16 any of it is. The run predates ordering a merged outcome's evidence by time;
`score.py` takes the earliest, as the app now opens it.

The match used, key item → outcome:

| Key | Outcome |
| --- | --- |
| 1 | Industrial Designer to look at the working design |
| 2 | User Interface Designer to look at technical functions |
| 4 | Participants to receive specific instructions via email |
| 5 | Participants to complete questionnaire after lunch |
| 6a | Industrial development and UI teams to work on prototype |
| 7 | Combine battery and kinetic energy charging |
| 8, 38 | Case material: rubber; Case shape: doubly curved |
| 9 | Prototype design: single touch-screen with primary buttons visible |
| 10 | Include built-in games; Include parental control as a menu option |
| 12 | Prepare the end report |
| 13 | Standard model features flashy fruity colors; Wood style covers as an extra/luxury option |
| 14 | Redesign: switch to single-curved casing and regular chip |
| 28 | Basic functions will be on the device, advanced on screen |
| 30 | Teletext will be excluded from the new product |
| 33 | Screen placement will be on the top of the remote |
| 35 | Design user interface on smartboard; Create outline sketches of the basic shape |
| 36 | Develop evaluation procedure for the product |
| 37 | Selection of energy source: kinetic energy |
| 39 | Chip type: advanced chip |

Not found: 3, 6b, 11, 15, 16 to 27 (the second team's first meeting, with the brief its
project manager reads out: price, sales target, cost limit; and its second meeting's
assignments), 29, 31, 32 and 34. Item 11 (no speech recognition) came out as a risk
("Voice recognition might be too expensive or intrusive") and is not counted.

For comparison, one request over a head-and-tail excerpt of the same meeting at the same
size (932 of the 3,236 passages) found 3 (items 1, 2 and 34), 1 opening within 2 minutes,
in 2 requests and 168 s.

With `--live-map` (one run, load average 17 to 24 at the start and 5 at the end): 270
mapping requests in 83 minutes, the largest 10,047 tokens of context, none refused; then
5 parts (19,894 to 26,483 tokens), the merge and the summary in 8 minutes. 140 outcomes,
101 of them open questions from the loops the map left open; not scored.
