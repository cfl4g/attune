// Reference runner for today's Swift Attune Danish path.
//
// Same packages (FluidAudio 0.15.7, WhisperKit 1.1.0) and the same settings
// as Attune's LiveDraftTranscriber (Danish case) and DanishWhisperTranscriber /
// DanishUtteranceCorrector. Manifest and output formats match tcpp-bench.
//
//   attune-ref nemotron --manifest M --out O [--realtime] [--feed-ms 80] [--limit N]
//   attune-ref whisper  --manifest M --out O --model-folder DIR --tokenizer-folder DIR
//                       [--mode final|refine] [--limit N]

import AVFoundation
import FluidAudio
import Foundation
import WhisperKit

struct Row: Codable {
    let id: String
    let wav: String
    let text: String
    let seconds: Double
    let onset_ms: Double?
}

struct Args {
    var values: [String: String] = [:]
    var flags: Set<String> = []
    init(_ argv: ArraySlice<String>) {
        var i = argv.startIndex
        while i < argv.endIndex {
            let key = argv[i]
            if key.hasPrefix("--"), i + 1 < argv.endIndex, !argv[i + 1].hasPrefix("--") {
                values[String(key.dropFirst(2))] = argv[i + 1]
                i += 2
            } else {
                flags.insert(String(key.dropFirst(2)))
                i += 1
            }
        }
    }
    func required(_ key: String) -> String {
        guard let v = values[key] else { fatalError("missing --\(key)") }
        return v
    }
}

func readManifest(_ path: String, limit: Int?) throws -> [Row] {
    let rows = try String(contentsOfFile: path, encoding: .utf8)
        .split(separator: "\n").filter { !$0.isEmpty }
        .map { try JSONDecoder().decode(Row.self, from: Data($0.utf8)) }
    return limit.map { Array(rows.prefix($0)) } ?? rows
}

func readSamples(_ path: String) throws -> [Float] {
    let file = try AVAudioFile(forReading: URL(fileURLWithPath: path))
    precondition(file.processingFormat.sampleRate == 16_000 && file.processingFormat.channelCount == 1)
    let buffer = AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: AVAudioFrameCount(file.length))!
    try file.read(into: buffer)
    return Array(UnsafeBufferPointer(start: buffer.floatChannelData![0], count: Int(buffer.frameLength)))
}

func round3(_ x: Double) -> Double { (x * 1000).rounded() / 1000 }

func emit(_ object: [String: Any?], to handle: FileHandle) {
    let clean = object.mapValues { $0 ?? NSNull() }
    let data = try! JSONSerialization.data(withJSONObject: clean, options: [.sortedKeys, .withoutEscapingSlashes])
    handle.write(data)
    handle.write(Data("\n".utf8))
}

func hasWord(_ text: String) -> Bool { text.unicodeScalars.contains { CharacterSet.alphanumerics.contains($0) } }

func openOut(_ path: String) -> FileHandle {
    FileManager.default.createFile(atPath: path, contents: nil)
    return FileHandle(forWritingAtPath: path)!
}

// MARK: - Live draft: Nemotron multilingual streaming, as LiveDraftTranscriber.load(.danish)

func runNemotron(_ args: Args) async throws {
    let rows = try readManifest(args.required("manifest"), limit: args.values["limit"].flatMap(Int.init))
    let realtime = args.flags.contains("realtime")
    let feed = (Int(args.values["feed-ms"] ?? "80") ?? 80) * 16

    let loadStart = Date()
    let directory = try await StreamingNemotronMultilingualAsrManager.downloadVariant(languageCode: "da-DK", chunkMs: 1_120)
    let manager = StreamingNemotronMultilingualAsrManager()
    try await manager.loadModels(from: directory)
    await manager.setLanguage("da-DK")
    await manager.setForcedPrefix(true)
    let loadMs = Date().timeIntervalSince(loadStart) * 1000

    // Warm-up on the first file (not counted), as tcpp-bench does.
    if let row = rows.first {
        _ = try await manager.process(samples: try readSamples(row.wav))
        _ = try await manager.finishWithTokenTimings()
        await manager.reset()
    }

    let out = openOut(args.required("out"))
    var audioS = 0.0, computeS = 0.0
    var latencies: [Double] = []
    for row in rows {
        let pcm = try readSamples(row.wav)
        audioS += Double(pcm.count) / 16_000
        await manager.reset()
        let t0 = Date()
        var first: (wall: Double, audio: Double)?
        var fed = 0
        var k = 0
        while fed < pcm.count {
            let end = min(fed + feed, pcm.count)
            if realtime {
                let due = Double(end) / 16_000
                let wait = due - Date().timeIntervalSince(t0)
                if wait > 0 { try await Task.sleep(nanoseconds: UInt64(wait * 1e9)) }
            }
            let started = Date()
            _ = try await manager.process(samples: Array(pcm[fed..<end]))
            let draft = await manager.getPartialTranscript()
            computeS += Date().timeIntervalSince(started)
            fed = end
            k += 1
            if first == nil, hasWord(draft) {
                first = (Date().timeIntervalSince(t0) * 1000, Double(fed) / 16)
            }
        }
        let started = Date()
        let (text, _) = try await manager.finishWithTokenTimings()
        computeS += Date().timeIntervalSince(started)
        var latency: Double?
        if let first, let onset = row.onset_ms { latency = realtime ? first.wall - onset : first.audio - onset }
        if let latency { latencies.append(latency) }
        emit([
            "id": row.id, "text": text.trimmingCharacters(in: .whitespacesAndNewlines), "audio_s": row.seconds,
            "onset_ms": row.onset_ms, "first_text_wall_ms": first.map { round3($0.wall) },
            "first_text_audio_ms": first.map { round3($0.audio) }, "first_text_latency_ms": latency.map(round3),
        ], to: out)
    }
    latencies.sort()
    func pct(_ p: Double) -> Double? {
        latencies.isEmpty ? nil : round3(latencies[Int((Double(latencies.count - 1) * p).rounded())])
    }
    emit([
        "mode": "stream", "label": args.values["label"] ?? "", "model": "fluidaudio-nemotron-multilingual-latin-1120ms",
        "realtime": realtime, "feed_ms": feed / 16, "files": rows.count, "load_ms": round3(loadMs),
        "audio_s": round3(audioS), "compute_s": round3(computeS), "x_realtime": round3(audioS / computeS),
        "latency_ms": ["n": latencies.count, "p50": pct(0.5), "p90": pct(0.9), "min": pct(0), "max": pct(1)],
    ], to: FileHandle.standardOutput)
}

// MARK: - Danish Whisper turbo: final pass and live refinement, as DanishWhisperTranscriber

func cleaned(_ text: String) -> String {
    text.replacingOccurrences(of: "<\\|[^|]*\\|>", with: "", options: .regularExpression)
        .trimmingCharacters(in: .whitespacesAndNewlines)
}

func runWhisper(_ args: Args) async throws {
    let rows = try readManifest(args.required("manifest"), limit: args.values["limit"].flatMap(Int.init))
    let mode = args.values["mode"] ?? "final"

    let loadStart = Date()
    let whisper = try await WhisperKit(WhisperKitConfig(
        modelFolder: args.required("model-folder"),
        tokenizerFolder: URL(fileURLWithPath: args.required("tokenizer-folder")),
        computeOptions: ModelComputeOptions(textDecoderCompute: .cpuAndGPU),
        verbose: false,
        logLevel: .error,
        prewarm: true,
        load: true,
        download: false
    ))
    let loadMs = Date().timeIntervalSince(loadStart) * 1000

    let final = DecodingOptions(
        task: .transcribe, language: "da", temperature: 0, usePrefillPrompt: true, detectLanguage: false,
        withoutTimestamps: true, wordTimestamps: true, chunkingStrategy: .vad
    )
    let refine = DecodingOptions(
        task: .transcribe, language: "da", temperature: 0, temperatureFallbackCount: 1, usePrefillPrompt: true,
        detectLanguage: false, withoutTimestamps: true, wordTimestamps: true
    )

    // Warm-up on the first file (not counted) with the measured mode's options, as tcpp-bench does.
    if let row = rows.first {
        if mode == "final" {
            _ = try await whisper.transcribe(audioPath: row.wav, decodeOptions: final)
        } else {
            _ = try await whisper.transcribe(audioArray: try readSamples(row.wav), decodeOptions: refine)
        }
    }

    let out = openOut(args.required("out"))
    var audioS = 0.0, computeS = 0.0
    for row in rows {
        audioS += row.seconds
        let started = Date()
        let text: String
        if mode == "final" {
            let results = try await whisper.transcribe(audioPath: row.wav, decodeOptions: final)
            text = results.map { cleaned($0.text) }.joined(separator: " ")
        } else {
            // DanishUtteranceCorrector skips clips under 0.5 s.
            if row.seconds < 0.5 {
                text = ""
            } else {
                let samples = try readSamples(row.wav)
                let results = try await whisper.transcribe(audioArray: samples, decodeOptions: refine)
                text = results.flatMap(\.segments).map { cleaned($0.text) }.joined(separator: " ")
            }
        }
        let ms = Date().timeIntervalSince(started) * 1000
        computeS += ms / 1000
        emit(["id": row.id, "text": text, "compute_ms": round3(ms), "audio_s": row.seconds], to: out)
    }
    emit([
        "mode": "offline", "label": args.values["label"] ?? "", "model": "whisperkit-" + mode,
        "files": rows.count, "load_ms": round3(loadMs), "audio_s": round3(audioS), "compute_s": round3(computeS),
        "x_realtime": round3(audioS / computeS),
    ], to: FileHandle.standardOutput)
}

let argv = CommandLine.arguments
guard argv.count >= 2 else { fatalError("usage: attune-ref nemotron|whisper ...") }
let args = Args(argv.dropFirst(2))
switch argv[1] {
case "nemotron": try await runNemotron(args)
case "whisper": try await runWhisper(args)
default: fatalError("unknown command \(argv[1])")
}
