# Vendored code

## transcribe.cpp

`transcribe.cpp/` is [transcribe.cpp](https://github.com/anomalyco/transcribe.cpp) at
`e5570b1e4584eacfb075d245366dc22a940e0f6e` (0.6.0 plus upstream patches), with the patches in
`patches/transcribe.cpp/` applied. The workspace's `Cargo.toml` points its
crates there (`[patch.crates-io]`), so the speech engine and the speaker engine build
from this copy.

It holds exactly what transcribe.cpp's Rust crates publish: the `include` list of its
root `Cargo.toml` (the C++ library, ggml and the `-sys` crate), the `transcribe-cpp-types`
crate, and the safe `transcribe-cpp` crate's sources. Its tests, models and reports stay upstream.

Attune keeps no fork of transcribe.cpp: it vendors the source and keeps each
change as a patch file, written so it can be offered upstream as it is.

| Patch | What it adds |
| --- | --- |
| `0001-nemotron-forced-language-prefix.patch` | An opt-in for Nemotron streams (`forced_language_prefix` in the stream extension, `ParakeetStreamOptions` in the Rust wrapper; it fits the struct's padding, so its size is unchanged): with a language, the RNN-T predictor starts as if it had just emitted that language's tag (`<da-DK>`), one predictor step on the tag from the reset state with the tag kept as the last token. FluidAudio's forced prefix, step for step. Off, nothing changes. Attune leaves it off (`NEMOTRON_FORCED_PREFIX`). Why: Without it, 44 of 930 FLEURS Danish sentences drift into Swedish, Norwegian or German words; with it, 21, near the 18 of FluidAudio's Core ML Nemotron with its own forced prefix. The cost: the decoder drops more words at sentence starts, 32.3 % word errors against 29.9 %, and first words come about 0.27 s later (median; 0.6 s at the 90th percentile), past the 1.5 s the live words must show within. So it is carried, measured and off. Two other seedings were measured and rejected: the tag once (14 sentences, 38.5 %) and the start symbol then the tag (36, 31.0 %). |
| `0002-whisper-word-timings.patch` | Whisper accepts word and token timestamps. A window decodes as with none (no timestamp tokens), then one teacher-forced decoder pass reads the cross-attention of the alignment heads (openai's for large-v3 turbo, which its fine-tunes keep; otherwise every head of the upper half), and dynamic time warping gives each token its span (openai-whisper's `find_alignment`), over the real audio's frames only: a window shorter than 30 s is padded to 30 s, and a token aligned into the padding would be timed after the audio ends. Fills token and word rows with times and probabilities. `AUTO` still means segments. Why: transcribe.cpp's Whisper timed only segments, and Attune's transcript needs word times to tell pauses and speakers apart. Decoding without timestamp tokens also keeps the Danish fine-tune's accuracy, should it come back (ADR 0005). The text is unchanged: Attune's final pass and a text-only run give the same words. |
| `0003-diarize-stream-probs.patch` | Exposes the per-call raw frame probabilities (`transcribe_diarize_stream_delta_probs`) already computed in feed and flush and an owned `OwnedDiarizeStream` handle (`DiarizeSession::into_stream`) on top of upstream's native streaming diarization (`transcribe_diarize_stream_*`). Why: Attune applies Schmitt-trigger hysteresis (`ONSET = 0.58`, `OFFSET = 0.40`, `MIN_ON_MS = 160 ms`) to live speaker probabilities and holds the active stream inside `SpeakerModel` across `begin`/`feed`/`finish` calls without unsafe code. |
| `0004-nemotron3-diar-legacy-gguf.patch` | Compatibility fallback in `nemotron3_diar` so upstream's native Nemotron 3 Diarization implementation continues to load Attune's existing pinned `nemotron-3-diarization-F16.gguf` (`stt.nemotron3_diar.stream.*` KV keys, split `enc.layers.*.attn.{q,k,v}.weight`, and 3-tap `diar.upsample.tap{0,1,2}.weight`) directly in the compute graph with zero extra weight-packing buffer, without changing the pinned model file or SHA-256, while keeping upstream's new GGUF schema as the primary path; also switches `Nemotron3DiarModel` to `load_common::load_weights` (`WeightStorage`) so weights memory-map on Metal like `sortformer`. |

(Previous full-implementation patches `0001-diarize-stream.patch` and `0004-nemotron3-diarization.patch` were replaced when moving to `e5570b1e`: upstream 0.6.0 now provides both the push-audio diarization stream engine and the `nemotron3_diar` family natively.)

Never edit `transcribe.cpp/` by hand. To change it:

1. Change the tree, then write the change as a patch file in `patches/transcribe.cpp/`
   with paths relative to the transcribe.cpp root (`a/src/...`, `b/src/...`), for
   example `git diff --relative=vendor/transcribe.cpp`.
2. `scripts/vendor-transcribe-cpp --check` rebuilds the tree from the pinned revision
   and the patches and says whether it matches; `--write` replaces the tree.

To move to another revision, change `REV` in `scripts/vendor-transcribe-cpp`, run
`--write`, rebase the patches onto it, and regenerate `THIRD_PARTY_NOTICES.md` with
`scripts/third-party-notices --write`. When an upstream release carries the
patches, depend on it and delete this copy.

## llama.cpp patches

`patches/llama.cpp/` carries patches applied by `scripts/bundle-llama-server.sh` when
building `llama-server` from pinned `ggml-org/llama.cpp` b12823
(`3ab385146cad1a374dadc40e042dcc50edceb046`):

| Patch | What it adds |
| --- | --- |
| `0001-decision-prefix-cache.patch` | Reuses the prompt KV cache across questions inside one `/v1/systemone` request and across consecutive passages sharing the same prefix, cutting decision latency on H2O-Lightning-4B while keeping chat completions (Gemma 4 E4B and 26B) unchanged. |
