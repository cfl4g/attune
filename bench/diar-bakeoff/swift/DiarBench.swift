import FluidAudio
import Foundation

/// Bake-off harness compiled inside a read-only export of the Swift Attune's
/// ConversationTracker module, so it drives the app's own StreamingDiarizer
/// (live path) and the final pass's OfflineDiarizerManager configuration
/// unchanged. Prints one JSON object.
///
///   diar-bench live|final|sortformer <meeting.wav>
public enum DiarBench {
    public static func main(_ arguments: [String]) async throws {
        let mode = arguments[0]
        let url = URL(fileURLWithPath: arguments[1])
        let samples = try AudioConverter().resampleAudioFile(url)
        let output: [String: Any]
        switch mode {
        case "live": output = try await live(samples)
        case "final": output = try await final(samples)
        case "sortformer": output = try await sortformer(samples)
        default: throw AppError("unknown mode \(mode)")
        }
        var result = output
        result["mode"] = mode
        result["audioSeconds"] = Double(samples.count) / 16_000
        let data = try JSONSerialization.data(withJSONObject: result, options: [.sortedKeys])
        FileHandle.standardOutput.write(data)
        FileHandle.standardOutput.write(Data("\n".utf8))
    }

    private static func spans(_ spans: [SpeakerSpan]) -> [[String: Any]] {
        spans.map { ["speaker": $0.speaker, "start": $0.start, "end": $0.end] }
    }

    private static func ms(since start: Date) -> Double { Date().timeIntervalSince(start) * 1000 }

    /// Attune's live path: online pyannote every 2 s over a 10 s window, plus
    /// offline re-diarization of the meeting so far, with merges accepted as
    /// the session does when no participant has been named
    /// (MeetingSessionRun: diarizer.process, replaceSpeakerSpans, merge).
    /// Audio goes in 100 ms packets as fast as the diarizer takes it. After
    /// each packet the harness waits for a re-diarization run started by it,
    /// as replays do (StreamingDiarizer.waitForRediarization), and records the
    /// run's duration, so its result is placed at the time it would show live.
    private static func live(_ samples: [Float]) async throws -> [String: Any] {
        // Warm up a throwaway instance on the first 12 s: CoreML compilation
        // and first-use allocation stay out of the timed run.
        var start = Date()
        let warm = try await StreamingDiarizer()
        _ = try await warm.process(samples: Array(samples.prefix(16_000 * 12)), sampleRate: 16_000)
        await warm.waitForRediarization()
        let warmMs = ms(since: start)

        start = Date()
        let diarizer = try await StreamingDiarizer()
        let loadMs = ms(since: start)
        let packet = 1_600
        var heard = 0.0
        var updates: [[String: Any]] = []
        var pendingRun: (at: Double, ms: Double)?
        var processMs = 0.0
        var rediarizationMs: [Double] = []
        let began = Date()
        for offset in stride(from: 0, to: samples.count, by: packet) {
            let piece = Array(samples[offset..<min(offset + packet, samples.count)])
            let before = heard
            heard += Double(piece.count) / 16_000
            let t = Date()
            let update = try await diarizer.process(samples: piece, sampleRate: 16_000)
            let dt = ms(since: t)
            processMs += dt
            if let history = update.history, let run = pendingRun {
                updates.append(["kind": "history", "at": run.at, "lagMs": run.ms, "from": 0.0, "to": history.until,
                                "spans": spans(history.spans)])
                pendingRun = nil
            }
            let from = (before / StreamingDiarizer.step).rounded(.down) * StreamingDiarizer.step
            let to = (heard / StreamingDiarizer.step).rounded(.down) * StreamingDiarizer.step
            if to > from {
                updates.append(["kind": "online", "at": heard, "lagMs": dt, "from": from, "to": to, "spans": spans(update.spans)])
            }
            if !update.merges.isEmpty, let merged = await diarizer.merge(update.merges) {
                updates.append(["kind": "merge", "at": heard, "lagMs": dt, "from": 0.0, "to": merged.until,
                                "spans": spans(merged.spans)])
            }
            let w = Date()
            await diarizer.waitForRediarization()
            let waited = ms(since: w)
            if waited > 5 {
                pendingRun = (heard, waited)
                rediarizationMs.append(waited)
            }
        }
        let t = Date()
        let rest = try await diarizer.finish()
        let from = (heard / StreamingDiarizer.step).rounded(.down) * StreamingDiarizer.step
        updates.append(["kind": "finish", "at": heard, "lagMs": ms(since: t), "from": from, "to": heard, "spans": spans(rest)])
        return ["warmMs": warmMs, "loadMs": loadMs, "elapsedMs": ms(since: began), "processMs": processMs,
                "rediarizationMs": rediarizationMs, "updates": updates]
    }

    /// The final pass's diarizer, configured as TranscriptionEngine.diarize
    /// does with no speaker count given.
    private static func final(_ samples: [Float]) async throws -> [String: Any] {
        var start = Date()
        let manager = OfflineDiarizerManager(config: .default)
        try await manager.prepareModels()
        // Warm-up only; a quiet opening raises noSpeechDetected, which Attune catches too.
        _ = try? await manager.process(audio: Array(samples.prefix(16_000 * 8)))
        let warmMs = ms(since: start)
        start = Date()
        let result = try await manager.process(audio: samples)
        let elapsed = ms(since: start)
        let segments = result.segments.map {
            ["speaker": $0.speakerId, "start": Double($0.startTimeSeconds), "end": Double($0.endTimeSeconds)] as [String: Any]
        }
        return ["warmMs": warmMs, "elapsedMs": elapsed, "segments": segments]
    }

    /// FluidAudio's own incremental CoreML Sortformer (not used by Attune
    /// today), v2.1 weights, ~1.04 s latency, larger FIFO ("balanced").
    private static func sortformer(_ samples: [Float]) async throws -> [String: Any] {
        let config = SortformerConfig.balancedV2_1
        var start = Date()
        let models = try await SortformerModels.loadFromHuggingFace(config: config)
        let warm = SortformerDiarizer(config: config)
        warm.initialize(models: models)
        for offset in stride(from: 0, to: min(samples.count, 16_000 * 8), by: 1_600) {
            _ = try warm.process(samples: samples[offset..<min(offset + 1_600, samples.count)])
        }
        let warmMs = ms(since: start)
        let diarizer = SortformerDiarizer(config: config)
        diarizer.initialize(models: models)
        start = Date()
        var chunks = 0
        for offset in stride(from: 0, to: samples.count, by: 1_600) {
            if try diarizer.process(samples: samples[offset..<min(offset + 1_600, samples.count)]) != nil { chunks += 1 }
        }
        _ = try diarizer.finalizeSession()
        let elapsed = ms(since: start)
        var segments: [[String: Any]] = []
        for (index, speaker) in diarizer.timeline.speakers {
            for s in speaker.finalizedSegments + speaker.tentativeSegments {
                segments.append(["speaker": "\(index)", "start": Double(s.startTime), "end": Double(s.endTime)])
            }
        }
        return ["warmMs": warmMs, "elapsedMs": elapsed, "chunks": chunks, "segments": segments,
                "chunkSeconds": Double(config.chunkLen) * 0.08, "rightSeconds": Double(config.chunkRightContext) * 0.08]
    }
}
