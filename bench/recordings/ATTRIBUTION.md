# Attribution

`fetch.py` downloads these public recordings and references for local testing. They keep
their licences, are not part of Attune, and are never committed. `manifest.json` names
every source file, its revision, what is made from it and its SHA-256. No endorsement by
the corpus authors is implied.

- **NOTSOFAR-1**, Microsoft and the NOTSOFAR authors. [Dataset](https://huggingface.co/datasets/microsoft/NOTSOFAR),
  [paper](https://arxiv.org/abs/2401.08887). CC BY 4.0. One distant channel
  (`sc_meetup_0/ch0.wav`), samples unchanged. The references leave out annotation tags and
  join a person's words across gaps of at most 0.3 s.
- **AMI Meeting Corpus**, AMI Consortium. [Download and licence](https://groups.inf.ed.ac.uk/ami/download/).
  CC BY 4.0. The headset mix, one array channel and one headset, unchanged except that the
  beside workload's headset is cut to 478.163 s. Who spoke when comes from the pinned
  [AMI diarization setup](https://github.com/pyannote/AMI-diarization-setup)
  (`only_words`), made from AMI's manual annotations, converted from RTTM to TSV.
- **AISHELL-4**, AISHELL Foundation and the corpus authors. [OpenSLR 111](https://www.openslr.org/111/),
  fetched from [AISHELL's mirror](https://huggingface.co/datasets/AISHELL/AISHELL-4).
  CC BY-SA 4.0. Channel 0 of the eight-channel FLAC, saved as 16 kHz 16-bit WAV; RTTM
  converted to TSV. Sharing these adaptations requires the BY-SA terms.
- **VoxConverse**, Joon Son Chung, Jaesung Huh, Arsha Nagrani, Triantafyllos Afouras and
  Andrew Zisserman, *Spot the conversation: speaker diarisation in the wild* (Interspeech
  2020). [Repository](https://github.com/joonson/voxconverse) (v0.3 RTTMs),
  [audio mirror](https://mm.kaist.ac.kr/datasets/voxconverse/). CC BY 4.0; the original
  video owners keep their copyright. WAVs unchanged; RTTMs converted to TSV.

Licences: [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/legalcode.txt),
[CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/legalcode.en). A new
recording needs its licence read and its training overlap checked before it joins the set.
