# Vendored code

## transcribe.cpp

`transcribe.cpp/` is [transcribe.cpp](https://github.com/anomalyco/transcribe.cpp) at
`2778ae4bf5ca5f394d129a39467f4ad9552dc34f`, the revision Hex pins
(anomalyco/hex@e8cbeb9, `Cargo.toml` `[patch.crates-io]`), with the patches in
`patches/transcribe.cpp/` applied. The workspace's `Cargo.toml` points both of its
crates there (`[patch.crates-io]`), so the speech engine and the speaker engine build
from this copy.

It holds exactly what transcribe.cpp's Rust crates publish: the `include` list of its
root `Cargo.toml` (the C++ library, ggml and the `-sys` crate) and the safe
`transcribe-cpp` crate's sources. Its tests, models and reports stay upstream.

Hex carries its transcribe.cpp patches on a branch of its own transcribe.cpp
repository. Attune keeps no fork: it vendors the source and keeps each change as a
patch file, written so it can be offered upstream as it is.

| Patch | What it adds |
| --- | --- |
| `0001-diarize-stream.patch` | A push-audio diarization stream for the DIARIZE role (`transcribe_diarize_stream_begin/feed/finalize`), implemented for Sortformer on the streaming state it already had, and its Rust binding (`DiarizeSession::stream`). transcribe.cpp's Sortformer doc lists this entry point as future work. |
| `0002-nemotron-forced-language-prefix.patch` | An opt-in for Nemotron streams (`forced_language_prefix` in the stream extension, `ParakeetStreamOptions` in the Rust wrapper; it fits the struct's padding, so its size is unchanged): with a language, the RNN-T predictor starts as if it had just emitted that language's tag (`<da-DK>`), one predictor step on the tag from the reset state with the tag kept as the last token. FluidAudio's forced prefix, step for step. Off, nothing changes. Attune leaves it off (`NEMOTRON_FORCED_PREFIX`). Why: Without it, 44 of 930 FLEURS Danish sentences drift into Swedish, Norwegian or German words; with it, 21, near the 18 of FluidAudio's Core ML Nemotron with its own forced prefix. The cost: the decoder drops more words at sentence starts, 32.3 % word errors against 29.9 %, and first words come about 0.27 s later (median; 0.6 s at the 90th percentile), past the 1.5 s the live words must show within. So it is carried, measured and off. Two other seedings were measured and rejected: the tag once (14 sentences, 38.5 %) and the start symbol then the tag (36, 31.0 %). |
| `0003-whisper-word-timings.patch` | Whisper accepts word and token timestamps. A window decodes as with none (no timestamp tokens), then one teacher-forced decoder pass reads the cross-attention of the alignment heads (openai's for large-v3 turbo, which its fine-tunes keep; otherwise every head of the upper half), and dynamic time warping gives each token its span (openai-whisper's `find_alignment`), over the real audio's frames only: a window shorter than 30 s is padded to 30 s, and a token aligned into the padding would be timed after the audio ends. Fills token and word rows with times and probabilities. `AUTO` still means segments. Why: transcribe.cpp's Whisper timed only segments, and Attune's transcript needs word times to tell pauses and speakers apart. Decoding without timestamp tokens also keeps the Danish fine-tune's accuracy, should it come back (ADR 0005). The text is unchanged: Attune's final pass and a text-only run give the same words. |
| `0004-nemotron3-diarization.patch` | The Nemotron 3 Diarization family (`nemotron3_diar`: Streaming Sortformer v3, eight speakers, 10 ms frames) for the DIARIZE role, whole recordings and the push-audio stream of `0001`. Its graphs, embedder, speaker cache and stream stages are glimpse-hq/transcribe.cpp@`2877ec028ff483b46d946d2bb326aad61a464cf8` (MIT), which made the published GGUFs (`Glimpse-Dictation/Nemotron-3-Diarization-gguf`); on this revision it hands frame probabilities to the role layer instead of making its own segments, and keeps them once. It takes Sortformer's preset extension: `DEFAULT` and `VERY_HIGH_LATENCY` the 30.4 s offline geometry, `LOW_LATENCY` NVIDIA's published 1.04 s one; it has no published high-latency geometry, so `HIGH_LATENCY` is refused. Why: the four-voice Sortformer merges people past four; a real seven-person meeting is in ADR 0006. The donor's environment preset override, offline parity dumps and conversion script are left out. |

Never edit `transcribe.cpp/` by hand. To change it:

1. Change the tree, then write the change as a patch file in `patches/transcribe.cpp/`
   with paths relative to the transcribe.cpp root (`a/src/...`, `b/src/...`), for
   example `git diff --relative=vendor/transcribe.cpp`.
2. `scripts/vendor-transcribe-cpp --check` rebuilds the tree from the pinned revision
   and the patches and says whether it matches; `--write` replaces the tree.

To move to another revision, change `REV` in `scripts/vendor-transcribe-cpp`, run
`--write`, and rebase the patches onto it. When an upstream release carries the
patches, depend on it and delete this copy.

## llama.cpp patches

`patches/llama.cpp/` carries patches applied by `scripts/bundle-llama-server.sh` when
building `llama-server` from pinned `ggml-org/llama.cpp` b12823
(`3ab385146cad1a374dadc40e042dcc50edceb046`):

| Patch | What it adds |
| --- | --- |
| `0001-decision-prefix-cache.patch` | Reuses the prompt KV cache across questions inside one `/v1/systemone` request and across consecutive passages sharing the same prefix, cutting decision latency on H2O-Lightning-4B while keeping chat completions (Gemma 4 E4B and 26B) unchanged. |
