# Quality check fixtures

Synthetic material only; never a real meeting.

| File | What | Source |
| --- | --- | --- |
| `two-voices/reference.tsv` | Who says what, when, in the first 17.2 s of the synthetic meeting (`attune-app/tests/fixtures/synthetic-meeting.wav`): four sentences, two invented speakers. | `scripts/synthetic-meeting.py --minutes 2 --seed 7`, its `manifest.tsv` (the WAV it writes matches the committed fixture byte for byte). |
| `two-voices/sortformer.jsonl` | Speaker events for that audio as transcribe.cpp's Sortformer v2.1 (low latency, Metal) labels it live. | The speaker bake-off's `tcpp-diar sortformer-low` on the WAV, then `bench/quality/speakers.py sortformer`. |
