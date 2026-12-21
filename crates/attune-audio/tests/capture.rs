//! Capture through its public interface, on the real clock: the WAV fixture
//! and fake devices stand in for hardware, and every packet is read from the
//! sink the workers would read. Synthetic audio only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::{Duration, Instant};

use attune_audio::fixture::Fixture;
use attune_audio::{AudioWriter, Capture, CaptureOptions, Delivery, Input, Stream, SystemAudio};
use attune_core::clock::{Clock, SystemClock};
use attune_core::config::Config;
use attune_core::echo::{EchoEnvelope, Signal};
use attune_core::engine::{AudioKind, AudioPacket, AudioSource, EngineError, PacketSink};
use attune_core::time::StreamTime;

/// The capture's holdback: a window goes out once it is this old.
const HOLDBACK: Duration = Duration::from_millis(250);
const WINDOW: usize = 160;
/// Samples per packet emitted by `Capture`'s timeline: 40 ms at 16 kHz.
const CAPTURE_WINDOW: usize = 640;

fn clock() -> Arc<dyn Clock> {
    Arc::new(SystemClock)
}

fn temp(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("attune-capture-{name}-{}", std::process::id()));
    std::fs::remove_file(&path).ok();
    path
}

/// One second of a 16 kHz ramp, every sample distinct, as a WAV fixture.
fn ramp_wav(name: &str) -> (PathBuf, Vec<f32>) {
    let path = temp(&format!("{name}.wav"));
    let samples: Vec<f32> = (0..16_000).map(|n| (n + 1) as f32 / 32_000.0).collect();
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for &sample in &samples {
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();
    (path, samples)
}

fn sink(capacity: usize) -> (PacketSink, Receiver<AudioPacket>) {
    let (sender, packets) = sync_channel(capacity);
    (PacketSink::new(vec![sender]), packets)
}

fn samples(packets: &[AudioPacket]) -> Vec<f32> {
    packets
        .iter()
        .flat_map(|p| p.samples.iter().copied())
        .collect()
}

/// Every packet is 40 ms at 16 kHz and starts where the one before ended.
fn assert_contiguous(packets: &[AudioPacket], from: StreamTime) {
    let mut expected = from;
    for (index, packet) in packets.iter().enumerate() {
        assert_eq!(
            packet.start, expected,
            "packet {index} starts where the last ended"
        );
        assert_eq!(
            packet.samples.len(),
            CAPTURE_WINDOW,
            "packet {index} is 40 ms"
        );
        assert_eq!(packet.sample_rate, 16_000);
        expected = packet.end();
    }
}

fn wait(duration: Duration) {
    SystemClock.sleep(duration);
}

#[test]
fn fixture_capture_plays_the_file_at_real_time_pace_in_contiguous_packets() {
    let (path, file) = ramp_wav("pace");
    let clock = clock();
    let mut capture = Capture::new(
        vec![Box::new(Fixture::open(&path, clock.clone()).unwrap())],
        clock.clone(),
    );
    std::fs::remove_file(&path).unwrap();
    let (sink, packets) = sink(4_096);

    let began = clock.now();
    capture.start(sink).unwrap();
    // The timeline begins between these two moments, once the file is open.
    let started = clock.now();
    // Each packet is let out no sooner than its end plus the holdback.
    let mut received = Vec::new();
    while clock.now() - began < Duration::from_millis(700) {
        if let Ok(packet) = packets.recv_timeout(Duration::from_millis(50)) {
            let at = clock.now() - began;
            let due = packet.end().since(StreamTime::ZERO) + HOLDBACK;
            assert!(
                at >= due,
                "packet ending {:?} out at {at:?}, before {due:?}",
                packet.end()
            );
            received.push(packet);
        }
    }
    let stopping = clock.now();
    capture.stop();
    let stopped = clock.now();
    received.extend(packets.try_iter());

    assert_contiguous(&received, StreamTime::ZERO);
    assert!(received.iter().all(|p| p.kind == AudioKind::Microphone));
    // Stop lets out the held-back audio and what the file had played by
    // then, padding the final partial 40 ms window with silence. No
    // allowance for a slow computer: a late thread delays audio, never
    // loses it.
    let heard = samples(&received);
    let audio_end = heard
        .iter()
        .rposition(|s| *s != 0.0)
        .map_or(0, |last| last + 1);
    let played_duration = StreamTime::ZERO
        .after_samples(audio_end, 16_000)
        .since(StreamTime::ZERO);
    let last = received.last().unwrap();
    let covered = last.end().since(StreamTime::ZERO);
    let ran = stopping - started;
    let elapsed = stopped - began;
    assert!(
        covered + Duration::from_millis(40) >= ran
            && last.start.since(StreamTime::ZERO) < elapsed
            && played_duration <= elapsed,
        "{covered:?} covered ({played_duration:?} audio) for a {ran:?} run ({elapsed:?} elapsed)"
    );
    // The file itself, from its start, after at most one 40 ms window of
    // lead-in: the timeline begins once the fixture is open.
    let lead = heard.iter().take_while(|s| **s == 0.0).count();
    assert!(lead < CAPTURE_WINDOW, "{lead} samples of lead-in");
    let first = file.iter().position(|s| *s == heard[lead]).unwrap();
    assert!(
        first < CAPTURE_WINDOW,
        "starts {first} samples into the file"
    );
    let played = &heard[lead..heard.len() - CAPTURE_WINDOW];
    let expected: Vec<f32> = file
        .iter()
        .copied()
        .cycle()
        .skip(first)
        .take(played.len())
        .collect();
    assert_eq!(played, &expected[..], "the file, in order, nothing lost");
}

#[test]
fn capture_continues_stream_time_across_pause_and_resume() {
    let (path, _) = ramp_wav("pause");
    let clock = clock();
    let mut capture = Capture::new(
        vec![Box::new(Fixture::open(&path, clock.clone()).unwrap())],
        clock.clone(),
    );
    std::fs::remove_file(&path).unwrap();
    let (sink, packets) = sink(4_096);

    // Each stretch of recording began between `start` being called and
    // returning, and ended between `stop` being called and returning.
    let began = clock.now();
    capture.start(sink.clone()).unwrap();
    let started = clock.now();
    wait(Duration::from_millis(300));
    let pausing = clock.now();
    capture.stop();
    let paused_at = clock.now();
    let before: Vec<_> = packets.try_iter().collect();
    wait(Duration::from_millis(400));
    let resuming = clock.now();
    capture.start(sink.clone()).unwrap();
    let resumed = clock.now();
    wait(Duration::from_millis(300));
    let ending = clock.now();
    capture.stop();
    let ended = clock.now();
    let after: Vec<_> = packets.try_iter().collect();

    assert!(!before.is_empty() && !after.is_empty());
    assert_eq!(
        after[0].start,
        before.last().unwrap().end(),
        "resume continues the stream"
    );
    let all: Vec<_> = before.iter().chain(&after).cloned().collect();
    assert_contiguous(&all, StreamTime::ZERO);
    // The pause is not on the stream clock. Each stretch's non-silence audio
    // fits within its wall-clock run, and `stop` pads only the final partial
    // 40 ms window with silence (while covering the stretch to within its last
    // 10 ms fixture chunk).
    let assert_stretch =
        |packets: &[AudioPacket], start: StreamTime, ran: Duration, elapsed: Duration| {
            let heard = samples(packets);
            let audio_end = heard
                .iter()
                .rposition(|s| *s != 0.0)
                .map_or(0, |last| last + 1);
            let played = StreamTime::ZERO
                .after_samples(audio_end, 16_000)
                .since(StreamTime::ZERO);
            let last = packets.last().unwrap();
            let covered = last.end().since(start);
            assert!(
                covered + Duration::from_millis(10) >= ran
                    && last.start.since(start) < elapsed
                    && played <= elapsed,
                "{covered:?} covered ({played:?} audio) for a {ran:?} run ({elapsed:?} elapsed)"
            );
        };
    assert_stretch(
        &before,
        StreamTime::ZERO,
        pausing - started,
        paused_at - began,
    );
    assert_stretch(
        &after,
        before.last().unwrap().end(),
        ending - resumed,
        ended - resuming,
    );
}

#[test]
fn capture_counts_the_packets_a_full_queue_missed_and_never_waits() {
    let (path, _) = ramp_wav("missed");
    let clock = clock();
    let mut capture = Capture::new(
        vec![Box::new(Fixture::open(&path, clock.clone()).unwrap())],
        clock.clone(),
    );
    std::fs::remove_file(&path).unwrap();
    let (fast, fast_packets) = sync_channel(4_096);
    let (stuck, stuck_packets) = sync_channel(3);
    let sink = PacketSink::new(vec![fast, stuck]);

    capture.start(sink.clone()).unwrap();
    wait(Duration::from_millis(500));
    capture.stop();

    let delivered = fast_packets.try_iter().count() as u64;
    assert!(delivered > 5, "{delivered} packets");
    assert_eq!(
        stuck_packets.try_iter().count(),
        3,
        "the stuck queue holds 3"
    );
    assert_eq!(
        sink.missed(),
        delivered - 3,
        "every other packet is a counted miss"
    );
}

#[test]
fn capture_writer_saves_exactly_what_capture_sent() {
    let (path, _) = ramp_wav("writer-in");
    let recording = temp("writer-out.wav");
    let clock = clock();
    let mut capture = Capture::new(
        vec![Box::new(Fixture::open(&path, clock.clone()).unwrap())],
        clock.clone(),
    )
    .record_to(&recording)
    .unwrap();
    std::fs::remove_file(&path).unwrap();
    let (sink, packets) = sink(4_096);

    capture.start(sink.clone()).unwrap();
    wait(Duration::from_millis(300));
    capture.stop();
    // Stop flushed: the file on disk is a whole WAV of everything so far,
    // while the recording is still open (as after a crash).
    let sent: Vec<_> = packets.try_iter().collect();
    assert_eq!(read_wav(&recording), samples(&sent));

    capture.start(sink).unwrap();
    wait(Duration::from_millis(200));
    drop(capture);
    let all: Vec<_> = sent.into_iter().chain(packets.try_iter()).collect();
    assert_eq!(read_wav(&recording), samples(&all));
    std::fs::remove_file(&recording).unwrap();
}

fn read_wav(path: &PathBuf) -> Vec<f32> {
    let channels = read_channels(path);
    assert_eq!(channels.len(), 1, "one channel");
    channels.into_iter().next().unwrap()
}

/// Each channel of a 16 kHz float WAV.
fn read_channels(path: &PathBuf) -> Vec<Vec<f32>> {
    let mut reader = hound::WavReader::open(path).unwrap();
    assert_eq!(reader.spec().sample_rate, 16_000);
    let count = usize::from(reader.spec().channels);
    let interleaved: Vec<f32> = reader.samples::<f32>().map(Result::unwrap).collect();
    (0..count)
        .map(|channel| {
            interleaved
                .iter()
                .skip(channel)
                .step_by(count)
                .copied()
                .collect()
        })
        .collect()
}

fn packet(start_ms: u64, value: f32) -> AudioPacket {
    track_packet(AudioKind::Microphone, start_ms, value)
}

fn track_packet(kind: AudioKind, start_ms: u64, value: f32) -> AudioPacket {
    AudioPacket {
        kind,
        start: StreamTime::from_millis(start_ms),
        sample_rate: 16_000,
        samples: Arc::from(vec![value; WINDOW]),
    }
}

#[test]
fn writer_places_windows_on_the_stream_timeline_and_pads_a_missed_one() {
    let path = temp("writer-gap.wav");
    let writer = AudioWriter::create(&path, 1).unwrap();
    let queue = writer.queue();
    queue.write(vec![packet(0, 0.5)]);
    // 10-20 ms never arrived.
    queue.write(vec![packet(20, -0.25)]);
    drop(queue);
    let recorded = writer.finish().unwrap();
    assert_eq!((recorded.samples, recorded.padded), (480, 160));
    let expected: Vec<f32> = [vec![0.5; WINDOW], vec![0.0; WINDOW], vec![-0.25; WINDOW]].concat();
    assert_eq!(read_wav(&path), expected);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn writer_keeps_a_channel_per_track_lined_up_and_pads_both() {
    let path = temp("writer-tracks.wav");
    let writer = AudioWriter::create(&path, 2).unwrap();
    let queue = writer.queue();
    let window = |start_ms, microphone, system| {
        vec![
            track_packet(AudioKind::Microphone, start_ms, microphone),
            track_packet(AudioKind::System, start_ms, system),
        ]
    };
    queue.write(window(0, 0.5, -0.5));
    queue.write(window(20, 0.25, -0.25));
    drop(queue);
    let recorded = writer.finish().unwrap();
    assert_eq!((recorded.samples, recorded.padded), (480, 160));
    let channels = read_channels(&path);
    let expected = |a: f32, b: f32| [vec![a; WINDOW], vec![0.0; WINDOW], vec![b; WINDOW]].concat();
    assert_eq!(channels[0], expected(0.5, 0.25), "the microphone");
    assert_eq!(channels[1], expected(-0.5, -0.25), "the system audio");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn writer_reports_a_window_that_does_not_fit_its_channels() {
    let path = temp("writer-mismatch.wav");
    let writer = AudioWriter::create(&path, 2).unwrap();
    writer.queue().write(vec![packet(0, 0.5)]);
    let error = writer.flush().unwrap_err();
    assert!(
        error.0.contains("a window of 1 tracks in a 2-channel"),
        "{error}"
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn writer_continues_a_recording_where_it_ends_fitting_new_tracks_to_its_channels() {
    let path = temp("writer-resume.wav");
    let writer = AudioWriter::create(&path, 1).unwrap();
    writer.queue().write(vec![packet(0, 0.5)]);
    writer.finish().unwrap();

    // Continued as a call: two tracks into the one-channel recording.
    let (writer, end) = AudioWriter::resume(&path).unwrap();
    assert_eq!(end, StreamTime::from_millis(10), "where it ended");
    let queue = writer.queue();
    queue.write(vec![
        track_packet(AudioKind::Microphone, 10, 0.25),
        track_packet(AudioKind::System, 10, 0.125),
    ]);
    drop(queue);
    let recorded = writer.finish().unwrap();
    assert_eq!((recorded.samples, recorded.padded), (320, 0));
    let expected: Vec<f32> = [vec![0.5; WINDOW], vec![0.375; WINDOW]].concat();
    assert_eq!(
        read_wav(&path),
        expected,
        "the old samples, then both tracks summed"
    );

    // A two-channel recording continued with the microphone only.
    let calls = temp("writer-resume-call.wav");
    let writer = AudioWriter::create(&calls, 2).unwrap();
    writer.queue().write(vec![
        track_packet(AudioKind::Microphone, 0, 0.5),
        track_packet(AudioKind::System, 0, -0.5),
    ]);
    writer.finish().unwrap();
    let (writer, _) = AudioWriter::resume(&calls).unwrap();
    writer.queue().write(vec![packet(10, 0.25)]);
    writer.finish().unwrap();
    let channels = read_channels(&calls);
    assert_eq!(
        channels[0],
        [vec![0.5; WINDOW], vec![0.25; WINDOW]].concat()
    );
    assert_eq!(
        channels[1],
        [vec![-0.5; WINDOW], vec![0.0; WINDOW]].concat(),
        "silence where no track is"
    );

    // And continued with the system audio only: it stays in its channel.
    let (writer, _) = AudioWriter::resume(&calls).unwrap();
    writer
        .queue()
        .write(vec![track_packet(AudioKind::System, 20, -0.25)]);
    writer.finish().unwrap();
    let channels = read_channels(&calls);
    assert_eq!(
        channels[0][2 * WINDOW..],
        [0.0; WINDOW],
        "no microphone, silence in its channel"
    );
    assert_eq!(
        channels[1][2 * WINDOW..],
        [-0.25; WINDOW],
        "the system audio in the system audio's channel"
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(&calls).unwrap();
}

#[test]
fn export_audio_of_a_continued_call_takes_the_appended_audio_mixed() {
    // A call recorded, then continued with the microphone alone, as the
    // writer keeps them: Export Audio… reads the whole file.
    let path = temp("export-continued.wav");
    let writer = AudioWriter::create(&path, 2).unwrap();
    writer.queue().write(vec![
        track_packet(AudioKind::Microphone, 0, 0.25),
        track_packet(AudioKind::System, 0, -0.125),
    ]);
    writer.finish().unwrap();
    let (writer, end) = AudioWriter::resume(&path).unwrap();
    writer
        .queue()
        .write(vec![packet(end.as_micros() / 1_000, 0.375)]);
    writer.finish().unwrap();

    let out = temp("export-continued-out").with_extension("wav");
    attune_core::audio_export::export_audio(&path, &out, &AtomicBool::new(false), &mut |_| {})
        .unwrap();
    let mut wav = hound::WavReader::open(&out).unwrap();
    assert_eq!((wav.spec().channels, wav.spec().sample_rate), (1, 16_000));
    let mixed: Vec<i16> = wav.samples::<i16>().map(Result::unwrap).collect();
    let level = |value: f32| (value * 32_767.0).round() as i16;
    let expected = [vec![level(0.125); WINDOW], vec![level(0.375); WINDOW]].concat();
    assert_eq!(
        mixed, expected,
        "the call's two sides summed, then the continued part"
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(&out).unwrap();
}

#[test]
fn capture_continued_goes_on_at_the_end_of_its_recording() {
    let (input, ramp) = ramp_wav("resume-in");
    let recording = temp("resume-out.wav");
    let writer = AudioWriter::create(&recording, 1).unwrap();
    writer.queue().write(vec![packet(0, 0.5)]);
    writer.finish().unwrap();
    let clock = clock();
    let mut capture = Capture::new(
        vec![Box::new(Fixture::open(&input, clock.clone()).unwrap())],
        clock.clone(),
    )
    .continue_recording(&recording)
    .unwrap();
    std::fs::remove_file(&input).unwrap();
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    wait(Duration::from_millis(300));
    drop(capture);
    let sent: Vec<_> = packets.try_iter().collect();
    assert!(!sent.is_empty());
    assert_contiguous(&sent, StreamTime::from_millis(10));
    let saved = read_wav(&recording);
    assert_eq!(
        &saved[..WINDOW],
        &[0.5; WINDOW],
        "the earlier recording first"
    );
    assert_eq!(&saved[WINDOW..], samples(&sent).as_slice());
    assert_eq!(&saved[WINDOW..WINDOW + 4], &ramp[..4], "then the new audio");
    std::fs::remove_file(&recording).unwrap();
}

/// The system clock, except that the thread that made it reads the time
/// `late` after it asked, as a thread woken late on a busy computer does.
struct LateOnThisThread {
    thread: std::thread::ThreadId,
    late: Duration,
}

impl Clock for LateOnThisThread {
    fn now(&self) -> Instant {
        if std::thread::current().id() == self.thread {
            SystemClock.sleep(self.late);
        }
        SystemClock.now()
    }
    fn wall(&self) -> std::time::SystemTime {
        SystemClock.wall()
    }
    fn sleep(&self, duration: Duration) {
        SystemClock.sleep(duration);
    }
}

#[test]
fn capture_starts_when_the_input_opened_though_start_hears_of_it_late() {
    let (input, ramp) = ramp_wav("late-start");
    let fixture = Fixture::open(&input, clock()).unwrap();
    std::fs::remove_file(&input).unwrap();
    // The thread calling start learns of the open 5 ms late; the file has
    // played 80 samples by then.
    let late = Arc::new(LateOnThisThread {
        thread: std::thread::current().id(),
        late: Duration::from_millis(5),
    });
    let mut capture = Capture::new(vec![Box::new(fixture)], late);
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    wait(Duration::from_millis(300));
    capture.stop();
    let heard = samples(&packets.try_iter().collect::<Vec<_>>());
    assert_eq!(&heard[..4], &ramp[..4], "the file from its first sample");
}

#[test]
fn writer_refuses_to_overwrite_an_existing_file() {
    let path = temp("writer-exists.wav");
    std::fs::write(&path, b"someone's recording").unwrap();
    let error = AudioWriter::create(&path, 1).err().unwrap();
    assert!(
        error.0.contains("could not create the recording"),
        "{error}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"someone's recording");
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn writer_reports_a_packet_at_the_wrong_rate() {
    let path = temp("writer-rate.wav");
    let writer = AudioWriter::create(&path, 1).unwrap();
    writer.queue().write(vec![AudioPacket {
        sample_rate: 48_000,
        ..packet(0, 0.5)
    }]);
    let error = writer.flush().unwrap_err();
    assert!(error.0.contains("48000 Hz packet"), "{error}");
    std::fs::remove_file(&path).unwrap();
}

/// What a fake device does at each open, in order; the last one repeats.
#[derive(Clone)]
enum Plan {
    Refuse(&'static str),
    /// Delivers 10 ms buffers of `level`, failing after `chunks` of them.
    Play {
        level: f32,
        chunks: Option<usize>,
    },
    /// Plays `level`, but after `after` buffers the thread reading it stops
    /// for `pause`, as a supervisor starved on a busy computer does. The
    /// device keeps capturing meanwhile, so its buffers queue up.
    Stall {
        level: f32,
        after: u32,
        pause: Duration,
    },
}

/// A device the test scripts: what each open does, and when it moves.
struct FakeDevice {
    kind: AudioKind,
    plans: VecDeque<Plan>,
    opens: Arc<AtomicUsize>,
    moved: Arc<AtomicBool>,
    open_streams: Arc<AtomicUsize>,
    stalling: Arc<AtomicBool>,
    clock: Arc<dyn Clock>,
}

struct Probe {
    opens: Arc<AtomicUsize>,
    moved: Arc<AtomicBool>,
    open_streams: Arc<AtomicUsize>,
    /// Set when a `Plan::Stall` stream's reader stops.
    stalling: Arc<AtomicBool>,
}

fn fake(kind: AudioKind, plans: &[Plan]) -> (Box<dyn Input>, Probe) {
    let (opens, moved, open_streams) = (
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
    );
    let stalling = Arc::new(AtomicBool::new(false));
    let device = FakeDevice {
        kind,
        plans: plans.iter().cloned().collect(),
        opens: opens.clone(),
        moved: moved.clone(),
        open_streams: open_streams.clone(),
        stalling: stalling.clone(),
        clock: clock(),
    };
    (
        Box::new(device),
        Probe {
            opens,
            moved,
            open_streams,
            stalling,
        },
    )
}

impl Input for FakeDevice {
    fn kind(&self) -> AudioKind {
        self.kind
    }

    fn open(&mut self) -> Result<Box<dyn Stream>, EngineError> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let plan = if self.plans.len() > 1 {
            self.plans.pop_front().unwrap()
        } else {
            self.plans[0].clone()
        };
        match plan {
            Plan::Refuse(reason) => Err(EngineError(reason.into())),
            Plan::Play { level, chunks } => {
                self.open_streams.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(FakeStream {
                    level,
                    remaining: chunks,
                    stall: None,
                    began: self.clock.now(),
                    sent: 0,
                    clock: self.clock.clone(),
                    open_streams: self.open_streams.clone(),
                }))
            }
            Plan::Stall {
                level,
                after,
                pause,
            } => {
                self.open_streams.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(FakeStream {
                    level,
                    remaining: None,
                    stall: Some((after, pause, self.stalling.clone())),
                    began: self.clock.now(),
                    sent: 0,
                    clock: self.clock.clone(),
                    open_streams: self.open_streams.clone(),
                }))
            }
        }
    }

    fn moved(&mut self) -> bool {
        let moved = self.moved.swap(false, Ordering::SeqCst);
        if moved {
            // Finding the new device takes a while (listing devices can), and
            // the old device's buffers queue up meanwhile.
            self.clock.sleep(Duration::from_millis(100));
        }
        moved
    }
}

struct FakeStream {
    level: f32,
    remaining: Option<usize>,
    stall: Option<(u32, Duration, Arc<AtomicBool>)>,
    began: Instant,
    sent: u32,
    clock: Arc<dyn Clock>,
    open_streams: Arc<AtomicUsize>,
}

impl Stream for FakeStream {
    fn sample_rate(&self) -> u32 {
        16_000
    }

    fn next(&mut self, timeout: Duration) -> Delivery {
        if self.remaining == Some(0) {
            return Delivery::Failed("unplugged".into());
        }
        if let Some((after, pause, stalling)) = &self.stall
            && self.sent == *after
        {
            stalling.store(true, Ordering::SeqCst);
            self.clock.sleep(*pause);
            self.stall = None;
        }
        // Buffers due by now are waiting, as in a device's queue; the next
        // one comes when it is due, if that is within `timeout`.
        let due = self.began + Duration::from_millis(10) * (self.sent + 1);
        let now = self.clock.now();
        if due > now {
            if due - now > timeout {
                self.clock.sleep(timeout);
                return Delivery::Nothing;
            }
            self.clock.sleep(due - now);
        }
        self.sent += 1;
        self.remaining = self.remaining.map(|left| left - 1);
        Delivery::Audio {
            samples: vec![self.level; WINDOW],
            ended_at: due,
        }
    }
}

impl Drop for FakeStream {
    fn drop(&mut self) {
        self.open_streams.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Receives until `done` holds for what arrived, or `limit` passes.
fn receive_until(
    packets: &Receiver<AudioPacket>,
    limit: Duration,
    done: impl Fn(&[AudioPacket]) -> bool,
) -> Vec<AudioPacket> {
    let clock = SystemClock;
    let began = clock.now();
    let mut received = Vec::new();
    while !done(&received) {
        assert!(clock.now() - began < limit, "gave up after {limit:?}");
        if let Ok(packet) = packets.recv_timeout(Duration::from_millis(50)) {
            received.push(packet);
        }
    }
    received
}

/// The level of each packet: its first sample, which the fakes keep constant.
fn levels(packets: &[AudioPacket]) -> Vec<f32> {
    packets.iter().map(|p| p.samples[WINDOW / 2]).collect()
}

#[test]
fn supervisor_reopens_a_device_that_failed_and_the_stream_carries_on() {
    let (device, probe) = fake(
        AudioKind::Microphone,
        &[
            Plan::Play {
                level: 0.5,
                chunks: Some(20),
            },
            Plan::Refuse("not connected"),
            Plan::Play {
                level: 0.25,
                chunks: None,
            },
        ],
    );
    let mut capture = Capture::new(vec![device], clock());
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    let received = receive_until(&packets, Duration::from_secs(5), |got| {
        levels(got).iter().filter(|l| **l == 0.25).count() >= 10
    });
    capture.stop();

    assert_eq!(
        probe.opens.load(Ordering::SeqCst),
        3,
        "opened, failed to reopen, reopened"
    );
    assert_eq!(
        probe.open_streams.load(Ordering::SeqCst),
        0,
        "stop closed the device"
    );
    assert_contiguous(&received, StreamTime::ZERO);
    // The first device's audio, silence while it was gone, then the second's.
    let levels = levels(&received);
    let first_quiet = levels.iter().position(|l| *l == 0.0).unwrap();
    let back = levels.iter().position(|l| *l == 0.25).unwrap();
    assert!(
        levels[..first_quiet].iter().all(|l| *l == 0.5),
        "{levels:?}"
    );
    assert!(
        levels[first_quiet..back].iter().all(|l| *l == 0.0),
        "{levels:?}"
    );
    assert!(levels[back..].iter().all(|l| *l == 0.25), "{levels:?}");
    // 20 10 ms buffers (200 ms = 5 40 ms packets) played, and the outage
    // lasted the half-second backoff (>= 10 40 ms packets).
    assert!(
        (4..=6).contains(&first_quiet),
        "{first_quiet} packets before the outage"
    );
    assert!(
        back - first_quiet >= 10,
        "{} packets of outage",
        back - first_quiet
    );
}

#[test]
fn supervisor_moves_to_the_new_device_without_a_gap() {
    let (device, probe) = fake(
        AudioKind::Microphone,
        &[
            Plan::Play {
                level: 0.5,
                chunks: None,
            },
            Plan::Play {
                level: 0.25,
                chunks: None,
            },
        ],
    );
    let mut capture = Capture::new(vec![device], clock());
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    // The system default changes; the supervisor looks once a second.
    probe.moved.store(true, Ordering::SeqCst);
    let received = receive_until(&packets, Duration::from_secs(5), |got| {
        levels(got).iter().filter(|l| **l == 0.25).count() >= 10
    });
    capture.stop();

    assert_eq!(probe.opens.load(Ordering::SeqCst), 2);
    assert_eq!(
        probe.open_streams.load(Ordering::SeqCst),
        0,
        "both devices closed"
    );
    assert_contiguous(&received, StreamTime::ZERO);
    let levels = levels(&received);
    let switched = levels.iter().position(|l| *l != 0.5).unwrap();
    assert!(
        levels[switched..].iter().all(|l| *l == 0.25),
        "no silence at the switch: {levels:?}"
    );
}

/// The packets of one track.
fn of(kind: AudioKind, packets: &[AudioPacket]) -> Vec<AudioPacket> {
    packets.iter().filter(|p| p.kind == kind).cloned().collect()
}

fn playing(kind: AudioKind, level: f32) -> Box<dyn Input> {
    fake(
        kind,
        &[Plan::Play {
            level,
            chunks: None,
        }],
    )
    .0
}

#[test]
fn capture_sends_each_window_as_a_microphone_and_a_system_packet_lined_up() {
    // The system audio is listed first; the microphone still leads each window.
    let mut capture = Capture::new(
        vec![
            playing(AudioKind::System, 0.25),
            playing(AudioKind::Microphone, 0.5),
        ],
        clock(),
    );
    assert_eq!(capture.tracks(), [AudioKind::Microphone, AudioKind::System]);
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    let received = receive_until(&packets, Duration::from_secs(5), |got| got.len() >= 60);
    capture.stop();
    received.len().checked_rem(2).filter(|r| *r == 0).unwrap();

    for pair in received.chunks(2) {
        assert_eq!(
            [pair[0].kind, pair[1].kind],
            [AudioKind::Microphone, AudioKind::System],
            "a microphone packet, then the system packet of the same window"
        );
        assert_eq!(pair[0].start, pair[1].start, "the same window");
    }
    let (microphone, system) = (
        of(AudioKind::Microphone, &received),
        of(AudioKind::System, &received),
    );
    assert_contiguous(&microphone, StreamTime::ZERO);
    assert_contiguous(&system, StreamTime::ZERO);
    // Away from the edges, each track carries its own input only.
    let middle = |track: &[AudioPacket]| levels(&track[3..track.len() - 3]);
    assert!(
        middle(&microphone).iter().all(|l| *l == 0.5),
        "{:?}",
        levels(&microphone)
    );
    assert!(
        middle(&system).iter().all(|l| *l == 0.25),
        "{:?}",
        levels(&system)
    );
}

#[test]
fn a_failed_device_is_silence_in_its_track_while_the_other_track_carries_on() {
    let (system, probe) = fake(
        AudioKind::System,
        &[
            Plan::Play {
                level: 0.25,
                chunks: Some(20),
            },
            Plan::Refuse("the tap went away"),
            Plan::Play {
                level: 0.75,
                chunks: None,
            },
        ],
    );
    let mut capture = Capture::new(vec![playing(AudioKind::Microphone, 0.5), system], clock());
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    let received = receive_until(&packets, Duration::from_secs(5), |got| {
        levels(&of(AudioKind::System, got))
            .iter()
            .filter(|l| **l == 0.75)
            .count()
            >= 10
    });
    capture.stop();

    assert_eq!(probe.opens.load(Ordering::SeqCst), 3);
    let (microphone, system) = (
        of(AudioKind::Microphone, &received),
        of(AudioKind::System, &received),
    );
    assert_contiguous(&microphone, StreamTime::ZERO);
    assert_contiguous(&system, StreamTime::ZERO);
    assert_eq!(
        microphone.len(),
        system.len(),
        "a packet of each per window"
    );
    let microphone = levels(&microphone);
    assert!(
        microphone[1..microphone.len() - 1]
            .iter()
            .all(|l| *l == 0.5),
        "the microphone never stopped: {microphone:?}"
    );
    let system = levels(&system);
    let quiet = system.iter().position(|l| *l == 0.0).unwrap();
    let back = system.iter().position(|l| *l == 0.75).unwrap();
    assert!(system[..quiet].iter().all(|l| *l == 0.25), "{system:?}");
    assert!(system[quiet..back].iter().all(|l| *l == 0.0), "{system:?}");
    assert!(back - quiet >= 10, "{} packets of outage", back - quiet);
}

#[test]
fn capture_mixed_sends_one_summed_packet_per_window() {
    let mut capture = Capture::new(
        vec![
            playing(AudioKind::Microphone, 0.5),
            playing(AudioKind::System, 0.25),
        ],
        clock(),
    )
    .mixed();
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    let received = receive_until(&packets, Duration::from_secs(5), |got| got.len() >= 30);
    capture.stop();

    assert_contiguous(&received, StreamTime::ZERO);
    assert!(received.iter().all(|p| p.kind == AudioKind::Mixed));
    // Away from the edges, both inputs are in every sample.
    let middle = &samples(&received)[5 * WINDOW..25 * WINDOW];
    assert!(middle.iter().all(|s| *s == 0.75), "summed");
}

#[test]
fn capture_records_a_channel_per_track_exactly_as_it_sent_them() {
    let recording = temp("tracks-out.wav");
    let mut capture = Capture::new(
        vec![
            playing(AudioKind::Microphone, 0.5),
            playing(AudioKind::System, 0.25),
        ],
        clock(),
    )
    .record_to(&recording)
    .unwrap();
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    wait(Duration::from_millis(400));
    drop(capture);
    let sent: Vec<_> = packets.try_iter().collect();
    let channels = read_channels(&recording);
    assert_eq!(channels.len(), 2);
    assert_eq!(channels[0], samples(&of(AudioKind::Microphone, &sent)));
    assert_eq!(channels[1], samples(&of(AudioKind::System, &sent)));
    assert!(channels[0].contains(&0.5) && channels[1].contains(&0.25));
    std::fs::remove_file(&recording).unwrap();
}

#[test]
fn capture_start_fails_with_the_devices_reason_and_closes_the_other_input() {
    let (microphone, microphone_probe) = fake(
        AudioKind::Microphone,
        &[Plan::Play {
            level: 0.5,
            chunks: None,
        }],
    );
    let (system, system_probe) = fake(
        AudioKind::System,
        &[
            Plan::Refuse("Attune may not record other apps' audio."),
            Plan::Play {
                level: 0.25,
                chunks: None,
            },
        ],
    );
    let mut capture = Capture::new(vec![microphone, system], clock());
    let (sink, packets) = sink(4_096);

    let error = capture.start(sink.clone()).unwrap_err();
    assert_eq!(error.0, "Attune may not record other apps' audio.");
    assert_eq!(
        microphone_probe.open_streams.load(Ordering::SeqCst),
        0,
        "the microphone closed"
    );
    assert!(packets.try_recv().is_err(), "nothing was sent");

    // Once allowed, Record works with the same inputs.
    capture.start(sink).unwrap();
    let received = receive_until(&packets, Duration::from_secs(5), |got| got.len() >= 5);
    capture.stop();
    assert_eq!(received[0].start, StreamTime::ZERO);
    assert_eq!(system_probe.opens.load(Ordering::SeqCst), 2);
}

#[test]
fn a_supervisor_that_falls_behind_loses_no_audio() {
    // The reader stops for longer than the holdback; the device's audio
    // waits in its queue, and the stream waits for it instead of going out
    // as silence.
    let (device, probe) = fake(
        AudioKind::Microphone,
        &[Plan::Stall {
            level: 0.5,
            after: 20,
            pause: Duration::from_millis(600),
        }],
    );
    let mut capture = Capture::new(vec![device], clock());
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    let received = receive_until(&packets, Duration::from_secs(5), |got| got.len() >= 100);
    capture.stop();

    assert!(probe.stalling.load(Ordering::SeqCst), "the reader stalled");
    assert_contiguous(&received, StreamTime::ZERO);
    let levels = levels(&received);
    assert!(
        levels.iter().all(|l| *l == 0.5),
        "silence where the device had audio: {levels:?}"
    );
}

#[test]
fn stop_lets_out_what_the_device_captured_while_its_supervisor_was_behind() {
    let (device, probe) = fake(
        AudioKind::Microphone,
        &[Plan::Stall {
            level: 0.5,
            after: 20,
            pause: Duration::from_millis(400),
        }],
    );
    let clock = clock();
    let mut capture = Capture::new(vec![device], clock.clone());
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    let started = clock.now();
    // Stop while the reader is stopped: the device keeps capturing.
    while !probe.stalling.load(Ordering::SeqCst) {
        wait(Duration::from_millis(5));
    }
    wait(Duration::from_millis(100));
    let stopping = clock.now();
    capture.stop();
    let received: Vec<_> = packets.try_iter().collect();

    assert_contiguous(&received, StreamTime::ZERO);
    let covered = received.last().unwrap().end().since(StreamTime::ZERO);
    assert!(
        covered + Duration::from_millis(10) >= stopping - started,
        "{covered:?} of audio for {:?} of recording",
        stopping - started
    );
    assert!(levels(&received).iter().all(|l| *l == 0.5));
}

/// Deterministic pseudo-speech at 16 kHz: noise shaped by syllable-like
/// bursts whose rhythm depends on `seed` (Hex's `echo::tests::speech`, as in
/// `attune-core`'s echo tests).
fn pseudo_speech(seconds: f32, seed: u32) -> Vec<f32> {
    let mut state = seed.wrapping_mul(2_654_435_761).max(1);
    let mut noise = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        (state as f32 / u32::MAX as f32) * 2.0 - 1.0
    };
    let syllable = 0.11 + (seed % 7) as f32 * 0.013;
    (0..(seconds * 16_000.0) as usize)
        .map(|index| {
            let time = index as f32 / 16_000.0;
            let phase = (time / syllable).fract();
            let word = ((time / (syllable * (3.0 + (seed % 3) as f32))).floor() as u32 + seed) % 4;
            let envelope = if word == 0 {
                0.02
            } else {
                (phase * std::f32::consts::PI).sin()
            };
            noise() * 0.2 * envelope
        })
        .collect()
}

fn write_wav(name: &str, samples: &[f32]) -> PathBuf {
    let path = temp(&format!("{name}.wav"));
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&path, spec).unwrap();
    for &sample in samples {
        writer.write_sample(sample).unwrap();
    }
    writer.finalize().unwrap();
    path
}

#[test]
fn a_synthetic_call_through_capture_keeps_its_tracks_aligned_for_the_echo_check() {
    // The other side talks for 8 s; the speakers play it and the microphone
    // hears it 80 ms later at a tenth of the level. From 5 s the person at
    // the computer talks over it (double-talk).
    let system = pseudo_speech(8.0, 11);
    let mut microphone = vec![0.0_f32; system.len()];
    for (index, sample) in system.iter().enumerate() {
        if let Some(target) = microphone.get_mut(index + 80 * 16) {
            *target += sample * 0.1;
        }
    }
    for (offset, sample) in pseudo_speech(2.5, 29).iter().enumerate() {
        microphone[5 * 16_000 + offset] += sample * 0.9;
    }
    let (microphone_wav, system_wav) = (
        write_wav("call-microphone", &microphone),
        write_wav("call-system", &system),
    );
    let clock = clock();
    let mut capture = Capture::new(
        vec![
            Box::new(Fixture::open(&microphone_wav, clock.clone()).unwrap()),
            Box::new(
                Fixture::open(&system_wav, clock.clone())
                    .unwrap()
                    .as_input(AudioKind::System),
            ),
        ],
        clock.clone(),
    );
    std::fs::remove_file(&microphone_wav).unwrap();
    std::fs::remove_file(&system_wav).unwrap();
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    let received = receive_until(&packets, Duration::from_secs(15), |got| {
        got.last()
            .is_some_and(|p| p.end() >= StreamTime::from_millis(7_800))
    });
    capture.stop();

    let mut envelope = EchoEnvelope::default();
    for packet in &received {
        envelope.hear(packet);
    }
    assert_eq!(
        envelope.assess(1_000, 4_000),
        Some(Signal::Bleed),
        "the remote voice heard through the speakers"
    );
    assert_eq!(
        envelope.assess(5_200, 7_400),
        Some(Signal::Local),
        "the person talking over the call"
    );
}

#[test]
fn open_records_the_tracks_of_the_chosen_source_and_no_microphone_for_other_apps_alone() {
    // The fixtures stand in for the microphone and the system audio.
    let (microphone, _) = ramp_wav("open-microphone");
    let (system, _) = ramp_wav("open-system");
    let config = Config {
        audio_fixture: Some(microphone.clone()),
        system_audio_fixture: Some(system.clone()),
        ..Config::default()
    };
    let tracks = |which: SystemAudio| {
        let options = CaptureOptions {
            system_audio: which,
            ..CaptureOptions::default()
        };
        attune_audio::open(&config, clock(), &options)
            .unwrap()
            .tracks()
            .to_vec()
    };
    assert_eq!(tracks(SystemAudio::Off), [AudioKind::Microphone]);
    assert_eq!(
        tracks(SystemAudio::AllApps),
        [AudioKind::Microphone, AudioKind::System]
    );
    assert_eq!(tracks(SystemAudio::AllAppsOnly), [AudioKind::System]);

    // Other apps alone: every packet is the system audio's, and the
    // recording is its one channel.
    let recording = temp("open-other-apps.wav");
    let mut capture = attune_audio::open(
        &config,
        clock(),
        &CaptureOptions {
            system_audio: SystemAudio::AllAppsOnly,
            recording: Some(recording.clone()),
            ..CaptureOptions::default()
        },
    )
    .unwrap();
    let (sink, packets) = sink(4_096);
    capture.start(sink).unwrap();
    wait(Duration::from_millis(300));
    drop(capture);
    let sent: Vec<_> = packets.try_iter().collect();
    assert!(!sent.is_empty());
    assert!(sent.iter().all(|p| p.kind == AudioKind::System));
    assert_eq!(read_channels(&recording).len(), 1);

    // With one fixture, it plays as the system audio.
    let one = Config {
        system_audio_fixture: None,
        ..config.clone()
    };
    let options = CaptureOptions {
        system_audio: SystemAudio::AllAppsOnly,
        ..CaptureOptions::default()
    };
    assert_eq!(
        attune_audio::open(&one, clock(), &options)
            .unwrap()
            .tracks(),
        [AudioKind::System]
    );
    for file in [microphone, system, recording] {
        std::fs::remove_file(file).unwrap();
    }
}
