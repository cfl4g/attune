//! Call-app capture through the real capture and supervisor, on the real
//! clock, with a fake process list and fake taps in place of Core Audio: a
//! tap plays the sum of the levels its processes play, so a packet's level
//! says which processes were heard. Synthetic audio only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "an integration test's helpers sit outside #[test]; a failed unwrap fails the test"
)]

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use attune_audio::call_app::{AudioProcess, CallApp, Processes};
use attune_audio::{Capture, Delivery, Input, Stream};
use attune_core::clock::{Clock, SystemClock};
use attune_core::engine::{AudioKind, AudioPacket, AudioSource, EngineError, PacketSink};

const MICROPHONE: f32 = 0.05;

fn clock() -> Arc<dyn Clock> {
    Arc::new(SystemClock)
}

/// What the fake system has: processes with audio, what each plays, and the
/// taps opened, in order.
#[derive(Default)]
struct World {
    processes: Vec<AudioProcess>,
    levels: HashMap<u32, f32>,
    /// Taps that deliver nothing, as a tap of apps playing nothing does.
    quiet: bool,
    taps: Vec<Vec<u32>>,
}

#[derive(Clone)]
struct System(Arc<Mutex<World>>);

impl System {
    fn new() -> Self {
        System(Arc::default())
    }

    /// Starts process `object` of `bundle_id`, playing `level`.
    fn launch(&self, object: u32, bundle_id: &str, level: f32) {
        let mut world = self.0.lock().unwrap();
        world.processes.push(AudioProcess {
            object,
            bundle_id: bundle_id.into(),
            name: None,
            running_input: false,
        });
        world.levels.insert(object, level);
    }

    /// Process `object` starts recording from the microphone: it joined a call.
    fn join(&self, object: u32) {
        let mut world = self.0.lock().unwrap();
        for process in &mut world.processes {
            if process.object == object {
                process.running_input = true;
            }
        }
    }

    fn taps(&self) -> Vec<Vec<u32>> {
        self.0.lock().unwrap().taps.clone()
    }
}

struct FakeCoreAudio {
    system: System,
    clock: Arc<dyn Clock>,
}

impl Processes for FakeCoreAudio {
    fn list(&mut self) -> Result<Vec<AudioProcess>, String> {
        Ok(self.system.0.lock().unwrap().processes.clone())
    }

    fn tap(&mut self, objects: &[u32]) -> Result<Box<dyn Stream>, EngineError> {
        let mut world = self.system.0.lock().unwrap();
        world.taps.push(objects.to_vec());
        let level = objects.iter().map(|o| world.levels[o]).sum();
        Ok(Box::new(Paced::new(level, world.quiet, self.clock.clone())))
    }
}

/// 10 ms of a constant level at 16 kHz every 10 ms, as a device delivers;
/// or, quiet, nothing at all.
struct Paced {
    level: f32,
    quiet: bool,
    began: Instant,
    sent: u32,
    clock: Arc<dyn Clock>,
}

impl Paced {
    fn new(level: f32, quiet: bool, clock: Arc<dyn Clock>) -> Self {
        Paced {
            level,
            quiet,
            began: clock.now(),
            sent: 0,
            clock,
        }
    }
}

impl Stream for Paced {
    fn sample_rate(&self) -> u32 {
        16_000
    }

    fn next(&mut self, timeout: Duration) -> Delivery {
        if self.quiet {
            self.clock.sleep(timeout);
            return Delivery::Nothing;
        }
        let due = self.began + Duration::from_millis(10 * u64::from(self.sent + 1));
        let now = self.clock.now();
        if now < due {
            self.clock.sleep((due - now).min(timeout));
            if self.clock.now() < due {
                return Delivery::Nothing;
            }
        }
        self.sent += 1;
        Delivery::Audio {
            samples: vec![self.level; 160],
            ended_at: due,
        }
    }
}

struct Microphone(Arc<dyn Clock>);

impl Input for Microphone {
    fn kind(&self) -> AudioKind {
        AudioKind::Microphone
    }

    fn open(&mut self) -> Result<Box<dyn Stream>, EngineError> {
        Ok(Box::new(Paced::new(MICROPHONE, false, self.0.clone())))
    }
}

/// A capture of the microphone and the call app of `system`, started.
fn record(system: &System) -> (Capture, Receiver<AudioPacket>) {
    let clock = clock();
    let call_app = CallApp::new(
        FakeCoreAudio {
            system: system.clone(),
            clock: clock.clone(),
        },
        clock.clone(),
    );
    let mut capture = Capture::new(
        vec![Box::new(Microphone(clock.clone())), Box::new(call_app)],
        clock,
    );
    let (sender, packets) = sync_channel(10_000);
    capture.start(PacketSink::new(vec![sender])).unwrap();
    (capture, packets)
}

/// Receives until the system track's last packet plays `level`, or `limit`
/// passes.
fn until_system_plays(
    packets: &Receiver<AudioPacket>,
    level: f32,
    limit: Duration,
) -> Vec<AudioPacket> {
    let clock = SystemClock;
    let began = clock.now();
    let mut received = Vec::new();
    loop {
        assert!(
            (clock.now() - began) < limit,
            "the system track never played {level} in {limit:?}; last: {:?}",
            received
                .iter()
                .rev()
                .find(|p: &&AudioPacket| p.kind == AudioKind::System)
                .map(|p| p.samples[0])
        );
        if let Ok(packet) = packets.recv_timeout(Duration::from_millis(50)) {
            let done = packet.kind == AudioKind::System && (packet.samples[0] - level).abs() < 1e-6;
            received.push(packet);
            if done {
                return received;
            }
        }
    }
}

fn system_track(packets: &[AudioPacket]) -> Vec<&AudioPacket> {
    packets
        .iter()
        .filter(|p| p.kind == AudioKind::System)
        .collect()
}

/// Every window has a system packet, each starting where the last ended.
fn assert_continuous(track: &[&AudioPacket]) {
    for pair in track.windows(2) {
        assert_eq!(
            pair[0].end(),
            pair[1].start,
            "a gap or overlap in the system track"
        );
    }
}

/// Receives for `span`.
fn receive_for(packets: &Receiver<AudioPacket>, span: Duration) -> Vec<AudioPacket> {
    let clock = SystemClock;
    let began = clock.now();
    let mut received = Vec::new();
    while (clock.now() - began) < span {
        if let Ok(packet) = packets.recv_timeout(Duration::from_millis(20)) {
            received.push(packet);
        }
    }
    received
}

fn microphone_seconds(packets: &[AudioPacket]) -> f64 {
    packets
        .iter()
        .filter(|p| p.kind == AudioKind::Microphone)
        .map(|p| p.samples.len() as f64 / 16_000.0)
        .sum()
}

fn levels(track: &[&AudioPacket]) -> Vec<f32> {
    let mut levels: Vec<f32> = Vec::new();
    for packet in track {
        for &sample in packet.samples.iter() {
            if levels.last() != Some(&sample) {
                levels.push(sample);
            }
        }
    }
    levels
}

#[test]
fn only_the_call_app_and_its_helpers_are_recorded() {
    let system = System::new();
    system.launch(7, "us.zoom.xos", 0.2);
    system.launch(3, "us.zoom.caphost", 0.1);
    system.launch(5, "com.spotify.client", 0.4);
    system.launch(6, "com.google.Chrome", 0.25);
    let (mut capture, packets) = record(&system);
    // Zoom and its audio helper, mixed: never the music or the browser.
    let mut received = until_system_plays(&packets, 0.2 + 0.1, Duration::from_secs(3));
    received.extend(receive_for(&packets, Duration::from_millis(300)));
    capture.stop();
    assert_eq!(system.taps(), vec![vec![3, 7]]);
    let track = system_track(&received);
    assert_continuous(&track);
    // Silence until the tap's first buffer, then Zoom alone.
    assert_eq!(levels(&track).last(), Some(&(0.2 + 0.1)));
    assert!(
        levels(&track).iter().all(|&l| l == 0.0 || l == 0.2 + 0.1),
        "{:?}",
        levels(&track)
    );
}

#[test]
fn the_track_is_silence_until_a_call_app_opens_then_it_follows_the_call() {
    let system = System::new();
    // A browser alone is no call.
    system.launch(6, "com.google.Chrome", 0.25);
    let (mut capture, packets) = record(&system);
    let mut received = receive_for(&packets, Duration::from_millis(1_500));
    assert!(system.taps().is_empty());
    assert_eq!(levels(&system_track(&received)), vec![0.0]);
    // The silent track never held the microphone back by the timeline's
    // one-second wait for a live input.
    assert!(
        microphone_seconds(&received) > 1.0,
        "{} s",
        microphone_seconds(&received)
    );

    // Teams opens: the one call app open is assumed.
    system.launch(11, "com.microsoft.teams2", 0.15);
    received.extend(until_system_plays(&packets, 0.15, Duration::from_secs(4)));
    // The call happens in Google Meet: Chrome's helper takes the microphone.
    system.launch(12, "com.google.Chrome.helper", 0.5);
    system.join(12);
    received.extend(until_system_plays(
        &packets,
        0.25 + 0.5,
        Duration::from_secs(4),
    ));
    received.extend(receive_for(&packets, Duration::from_millis(300)));
    capture.stop();

    assert_eq!(system.taps(), vec![vec![11], vec![6, 12]]);
    let track = system_track(&received);
    assert_continuous(&track);
    assert_eq!(levels(&track).last(), Some(&(0.25 + 0.5)));
    assert!(
        levels(&track)
            .iter()
            .all(|&l| [0.0, 0.15, 0.25 + 0.5].contains(&l)),
        "{:?}",
        levels(&track)
    );
    // The microphone track ran on through every switch.
    let microphone: Vec<&AudioPacket> = received
        .iter()
        .filter(|p| p.kind == AudioKind::Microphone)
        .collect();
    assert_continuous(&microphone);
    assert_eq!(levels(&microphone), vec![MICROPHONE]);
}

#[test]
fn a_call_app_playing_nothing_is_silence_and_never_holds_the_microphone_back() {
    let system = System::new();
    system.launch(7, "us.zoom.xos", 0.2);
    system.0.lock().unwrap().quiet = true;
    let (mut capture, packets) = record(&system);
    let received = receive_for(&packets, Duration::from_millis(1_500));
    capture.stop();
    assert_eq!(system.taps(), vec![vec![7]]);
    let track = system_track(&received);
    assert_continuous(&track);
    assert_eq!(levels(&track), vec![0.0]);
    assert!(
        microphone_seconds(&received) > 1.0,
        "{} s",
        microphone_seconds(&received)
    );
}
