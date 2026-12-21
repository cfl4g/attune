#!/usr/bin/env python3
"""Embedding-plus-clustering diarization on CPU with sherpa-onnx: pyannote
segmentation 3.0 plus a WeSpeaker ResNet34 speaker embedding (the same
embedding family FluidAudio uses), no fixed speaker cap.

    sherpa_diar.py offline <models dir> <meeting.wav> [--threads N] [--threshold T]
    sherpa_diar.py live    <models dir> <meeting.wav> [--threads N] [--threshold D]

offline: one pass over the whole file, as a final pass would.
live: Attune's live design with sherpa-onnx parts (StreamingDiarizer.swift):
every STEP seconds, diarize the last WINDOW seconds, embed each local
speaker's speech there, and match it to a running speaker memory by cosine
distance (a new speaker when none is closer than the threshold). Only the
newest STEP is labelled; earlier labels never change. No periodic
re-diarization here: that is the offline mode run again.

Prints one JSON object (see score.py for the format).
"""
import argparse
import json
import os
import resource
import time
import wave

import numpy as np
import sherpa_onnx

WINDOW = 10.0
STEP = 2.0
MIN_SEGMENT = 0.2
MIN_EMBED_SECONDS = 0.5
RATE = 16000


def read(path):
    with wave.open(path, "rb") as w:
        assert w.getframerate() == RATE and w.getnchannels() == 1 and w.getsampwidth() == 2
        return np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).astype(np.float32) / 32768


def diarizer(models, threads, threshold):
    config = sherpa_onnx.OfflineSpeakerDiarizationConfig(
        segmentation=sherpa_onnx.OfflineSpeakerSegmentationModelConfig(
            pyannote=sherpa_onnx.OfflineSpeakerSegmentationPyannoteModelConfig(
                model=os.path.join(models, "sherpa-onnx-pyannote-segmentation-3-0", "model.onnx")),
            num_threads=threads),
        embedding=sherpa_onnx.SpeakerEmbeddingExtractorConfig(
            model=os.path.join(models, "wespeaker_en_voxceleb_resnet34_LM.onnx"), num_threads=threads),
        clustering=sherpa_onnx.FastClusteringConfig(num_clusters=-1, threshold=threshold),
        min_duration_on=0.3, min_duration_off=0.5)
    assert config.validate()
    return sherpa_onnx.OfflineSpeakerDiarization(config)


def run_offline(sd, audio):
    return [dict(speaker=str(r.speaker), start=float(r.start), end=float(r.end))
            for r in sd.process(audio).sort_by_start_time()]


def embedder(models, threads):
    config = sherpa_onnx.SpeakerEmbeddingExtractorConfig(
        model=os.path.join(models, "wespeaker_en_voxceleb_resnet34_LM.onnx"), num_threads=threads)
    return sherpa_onnx.SpeakerEmbeddingExtractor(config)


def embed(ex, samples):
    stream = ex.create_stream()
    stream.accept_waveform(RATE, samples)
    stream.input_finished()
    v = np.array(ex.compute(stream), dtype=np.float32)
    return v / (np.linalg.norm(v) + 1e-9)


def run_live(sd, ex, audio, distance):
    centroids = []  # (sum of unit embeddings, count)
    updates = []
    end = STEP
    total = len(audio) / RATE
    while end <= total + STEP - 1e-9:
        stop = min(end, total)
        start = max(0.0, stop - WINDOW)
        t = time.perf_counter()
        window = audio[int(start * RATE):int(stop * RATE)]
        spans = []
        if len(window) > RATE // 2:
            local = sd.process(window).sort_by_start_time()
            by_speaker = {}
            for r in local:
                by_speaker.setdefault(r.speaker, []).append((r.start, r.end))
            names = {}
            for speaker, segs in by_speaker.items():
                clip = np.concatenate([window[int(a * RATE):int(b * RATE)] for a, b in segs])
                if len(clip) < MIN_EMBED_SECONDS * RATE:
                    continue
                v = embed(ex, clip)
                best, best_d = None, None
                for i, (s, n) in enumerate(centroids):
                    c = s / np.linalg.norm(s)
                    d = 1 - float(c @ v)
                    if best_d is None or d < best_d:
                        best, best_d = i, d
                if best is None or best_d >= distance:
                    centroids.append((v.copy(), 1))
                    best = len(centroids) - 1
                else:
                    s, n = centroids[best]
                    centroids[best] = (s + v, n + 1)
                names[speaker] = f"S{best + 1}"
            newest = end - STEP
            for r in local:
                a, b = max(newest, start + r.start), min(stop, start + r.end)
                if r.speaker in names and b - a >= MIN_SEGMENT:
                    spans.append(dict(speaker=names[r.speaker], start=a, end=b))
        lag = (time.perf_counter() - t) * 1000
        updates.append(dict(kind="online", at=stop, lagMs=lag, **{"from": end - STEP}, to=stop, spans=spans))
        end += STEP
    final = [s for u in updates for s in u["spans"]]
    return final, updates


def main():
    p = argparse.ArgumentParser()
    p.add_argument("mode", choices=["offline", "live"])
    p.add_argument("models")
    p.add_argument("wav")
    p.add_argument("--threads", type=int, default=1)
    p.add_argument("--threshold", type=float, default=None)
    a = p.parse_args()
    audio = read(a.wav)
    t = time.perf_counter()
    sd = diarizer(a.models, a.threads, a.threshold if a.mode == "offline" and a.threshold is not None else 0.5)
    ex = embedder(a.models, a.threads) if a.mode == "live" else None
    load_ms = (time.perf_counter() - t) * 1000
    t = time.perf_counter()
    run_offline(sd, audio[:8 * RATE])  # warm-up
    warm_ms = (time.perf_counter() - t) * 1000
    t = time.perf_counter()
    out = dict(mode=a.mode, threads=a.threads, audioSeconds=len(audio) / RATE, loadMs=load_ms, warmMs=warm_ms)
    if a.mode == "offline":
        out["threshold"] = a.threshold if a.threshold is not None else 0.5
        out["final"] = run_offline(sd, audio)
    else:
        out["distance"] = a.threshold if a.threshold is not None else 0.6
        out["final"], out["updates"] = run_live(sd, ex, audio, out["distance"])
    out["elapsedMs"] = (time.perf_counter() - t) * 1000
    print(json.dumps(out))


if __name__ == "__main__":
    main()
