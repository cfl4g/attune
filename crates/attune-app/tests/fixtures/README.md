# App test fixtures

Synthetic or public-dataset material only; never a real meeting.

| File | What | Source |
| --- | --- | --- |
| `alpha-bravo.jsonl` | A recorded event file for the replay tests. | Written by hand. |
| `refine-danish.jsonl` | A recorded event file for the replay tests: a Danish draft, then live refinement's replace. | Written by hand. |
| `synthetic-live.jsonl` | A recorded event file for the replay tests: the live speech and speaker engines' decisions (Parakeet Unified, Nemotron 3 Diarization with the stable labels) over the first 37 s of the 2-minute synthetic meeting, at real-time pace, each stamped with the stream time it was made at. | `scripts/synthetic-meeting.py --minutes 2 --seed 7` as the meeting's `microphone.wav`, then `attune-quality listen <meeting> --capture mixed --speakers nemotron:stable --pace real-time`; its two event files merged by time and cut before 37 s. |
| `synthetic-meeting.wav` | 17.2 s, 16 kHz mono 16-bit: the first four sentences of the synthetic meeting, two invented speakers ("If I remember correctly, we still need a decision on the offsite agenda." … "We decided last time to keep the scope small."). For the live end-to-end test (`tests/live.rs`). | `scripts/synthetic-meeting.py --minutes 2 --seed 7` (macOS `say` voices Rishi and Karen, macOS 27.2), cut at 17.2 s, between sentences 3 and 4. The text is made up by the script. |
