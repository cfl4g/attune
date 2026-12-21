# Agents test fixtures

Synthetic or public-recording material only; never a private meeting.

| File | What | Source |
| --- | --- | --- |
| `sales-call.json` | An invented 3 min 42 s sales call about invoicing software, held as the Sales call type with a four-item agenda: 30 turns by three invented speakers, with the answer key an eval suite scores the Live Map by (which agenda items end done, discussed or open; which loops end answered, open or parked). The Live Map tests turn its turns into the transcript the session publishes. | Written by hand as an eval meeting, with its answer key; unchanged since. |
| `sales-call-notes.json` | Notes for `sales-call.json`: three typed while it records (by stream time) and one added after it, with a key the live-map example scores (`--notes=FILE`): an action item that is only in a note, and a remark the summary should carry. | Written by hand for this example. |
| `gitlab-key-review.json` | A 5 min 17 s excerpt (31 turns) of a public GitLab Engineering Key Review recording, transcript only: simplifying the wider-community MR KPI taxonomy (with a single "GitLab" mention at 58.58–70.66 s and a handoff request), followed by a 4-day metrics lag and Postgres replication ownership/tuning discussion. Carries its alert rule ("someone mentions gitlab") and answer key for alerts, topics, and loops. | Transcribed from a public GitLab Engineering Key Review recording; answer key written by hand. |
