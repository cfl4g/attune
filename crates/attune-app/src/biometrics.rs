//! Local Bluetooth LE Heart Rate (`0x180D`) monitor for Labs › Biometrics.
//!
//! On macOS this wraps `CoreBluetooth` ([`crate::macos::ble`]); on other
//! platforms it stays cleanly unsupported so tests and cross-platform builds
//! run without Bluetooth hardware.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use attune_core::biometrics::{HrMeasurement, compute_rmssd};
use rune::Waker;

/// Bluetooth adapter / permission state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BluetoothState {
    #[default]
    Disabled,
    Unknown,
    PoweredOff,
    Unauthorized,
    Unsupported,
    Ready,
}

impl BluetoothState {
    pub fn label(self) -> &'static str {
        match self {
            BluetoothState::Disabled => "Off",
            BluetoothState::Unknown => "Starting Bluetooth…",
            BluetoothState::PoweredOff => "Bluetooth is off",
            BluetoothState::Unauthorized => "Bluetooth permission needed",
            BluetoothState::Unsupported => "Bluetooth LE unavailable",
            BluetoothState::Ready => "Ready",
        }
    }
}

/// One discovered Bluetooth LE Heart Rate (`0x180D`) sensor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BleDevice {
    pub id: String,
    pub name: String,
    pub rssi: i32,
}

/// Published state of the local BLE heart rate receiver.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BleSnapshot {
    pub state: BluetoothState,
    pub scanning: bool,
    pub devices: Vec<BleDevice>,
    pub connected_id: Option<String>,
    pub connected_name: Option<String>,
    pub connecting_id: Option<String>,
    pub live_bpm: Option<u16>,
    pub live_rmssd_ms: Option<f32>,
    pub error: Option<String>,
}

struct Shared {
    snapshot: BleSnapshot,
    pending: VecDeque<(String, HrMeasurement)>,
    rr_window: VecDeque<f32>,
    wakers: Vec<Waker>,
}

/// Handle to the local BLE Heart Rate (`0x180D`) monitor.
#[derive(Clone)]
pub struct BleMonitor {
    shared: Arc<Mutex<Shared>>,
}

impl Default for BleMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl BleMonitor {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Mutex::new(Shared {
                snapshot: BleSnapshot::default(),
                pending: VecDeque::new(),
                rr_window: VecDeque::with_capacity(32),
                wakers: Vec::new(),
            })),
        }
    }

    pub fn snapshot(&self) -> BleSnapshot {
        self.shared
            .lock()
            .map(|s| s.snapshot.clone())
            .unwrap_or_default()
    }

    pub fn register_waker(&self, waker: Waker) {
        if let Ok(mut s) = self.shared.lock() {
            s.wakers.push(waker);
        }
    }

    /// Drains all decoded heart-rate measurements received since the last call.
    pub fn drain_measurements(&self) -> Vec<(String, HrMeasurement)> {
        self.shared
            .lock()
            .map(|mut s| s.pending.drain(..).collect())
            .unwrap_or_default()
    }

    /// Enables or disables CoreBluetooth. Never initializes CoreBluetooth while
    /// disabled so macOS does not prompt for Bluetooth permission until opted in.
    pub fn set_enabled(&self, enabled: bool, preferred_device: Option<(String, String)>) {
        if !enabled {
            self.mutate(|snap| {
                *snap = BleSnapshot {
                    state: BluetoothState::Disabled,
                    ..BleSnapshot::default()
                };
            });
            #[cfg(target_os = "macos")]
            crate::macos::ble::disable();
            return;
        }
        #[cfg(target_os = "macos")]
        {
            crate::macos::ble::enable(self.clone(), preferred_device);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = preferred_device;
            self.mutate(|snap| {
                snap.state = BluetoothState::Unsupported;
            });
        }
    }

    /// Plays a heart-rate fixture as the connected sensor, one reading a
    /// second, without opening Bluetooth. `text` is
    /// [`attune_core::config::HEART_RATE_FIXTURE`]'s file.
    pub fn play_fixture(&self, text: &str) -> Result<(), String> {
        let points = fixture_points(text)?;
        let name = "Heart rate fixture".to_owned();
        self.mutate(|snap| {
            *snap = BleSnapshot {
                state: BluetoothState::Ready,
                connected_id: Some("fixture".to_owned()),
                connected_name: Some(name.clone()),
                ..BleSnapshot::default()
            };
        });
        let monitor = self.clone();
        std::thread::Builder::new()
            .name("heart-rate-fixture".to_owned())
            .spawn(move || {
                let mut second = 0.0;
                loop {
                    let bpm = fixture_bpm(&points, second);
                    second += 1.0;
                    let m = HrMeasurement {
                        bpm,
                        rr_ms: vec![60_000.0 / f32::from(bpm.max(1))],
                        contact: Some(true),
                    };
                    monitor.push_measurement(name.clone(), m);
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            })
            .map(|_| ())
            .map_err(|e| format!("could not start the heart-rate fixture: {e}"))
    }

    pub fn start_scan(&self) {
        #[cfg(target_os = "macos")]
        crate::macos::ble::start_scan();
    }

    pub fn stop_scan(&self) {
        #[cfg(target_os = "macos")]
        crate::macos::ble::stop_scan();
    }

    pub fn connect(&self, device_id: &str) {
        #[cfg(target_os = "macos")]
        crate::macos::ble::connect(device_id);
        #[cfg(not(target_os = "macos"))]
        let _ = device_id;
    }

    pub fn disconnect(&self) {
        #[cfg(target_os = "macos")]
        crate::macos::ble::disconnect();
    }

    pub(crate) fn mutate(&self, f: impl FnOnce(&mut BleSnapshot)) {
        let wakers = {
            let Ok(mut s) = self.shared.lock() else {
                return;
            };
            f(&mut s.snapshot);
            s.wakers.clone()
        };
        for w in wakers {
            w();
        }
    }

    pub(crate) fn push_measurement(&self, device_name: String, m: HrMeasurement) {
        let wakers = {
            let Ok(mut s) = self.shared.lock() else {
                return;
            };
            for &rr in &m.rr_ms {
                if s.rr_window.len() >= 30 {
                    s.rr_window.pop_front();
                }
                s.rr_window.push_back(rr);
            }
            let rmssd = compute_rmssd(&s.rr_window);
            s.snapshot.live_bpm = Some(m.bpm);
            s.snapshot.live_rmssd_ms = rmssd;
            s.snapshot.error = None;
            if s.pending.len() >= 120 {
                s.pending.pop_front();
            }
            s.pending.push_back((device_name, m));
            s.wakers.clone()
        };
        for w in wakers {
            w();
        }
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn clear_rr(&self) {
        if let Ok(mut s) = self.shared.lock() {
            s.rr_window.clear();
        }
    }
}

/// The `SECONDS BPM` points of a heart-rate fixture, in time order.
fn fixture_points(text: &str) -> Result<Vec<(f64, f64)>, String> {
    let mut points = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let point = match (parts.next(), parts.next(), parts.next()) {
            (Some(at), Some(bpm), None) => at.parse::<f64>().ok().zip(bpm.parse::<f64>().ok()),
            _ => None,
        };
        match point {
            Some((at, bpm))
                if (1.0..=300.0).contains(&bpm)
                    && points.last().is_none_or(|&(last, _)| at >= last) =>
            {
                points.push((at, bpm));
            }
            _ => return Err(format!("heart-rate fixture: bad line \"{line}\"")),
        }
    }
    if points.is_empty() {
        return Err("heart-rate fixture: no points".to_owned());
    }
    Ok(points)
}

/// The fixture's heart rate `at` seconds in: straight lines between points,
/// the first point before it and the last point after it.
fn fixture_bpm(points: &[(f64, f64)], at: f64) -> u16 {
    let next = points.partition_point(|&(t, _)| t <= at);
    let bpm = match (next.checked_sub(1).map(|i| points[i]), points.get(next)) {
        (Some((t0, b0)), Some(&(t1, b1))) if t1 > t0 => b0 + (b1 - b0) * (at - t0) / (t1 - t0),
        (Some((_, b)), _) | (None, Some(&(_, b))) => b,
        (None, None) => 0.0,
    };
    bpm.round() as u16
}

/// Maximum number of discovered BLE peripherals retained in memory at once.
/// Prevents a flood of rotating advertisements from growing the peripheral map
/// or Settings device list without bound.
pub const MAX_DISCOVERED_DEVICES: usize = 64;

/// Whether a discovered peripheral matches the remembered sensor. Matches only
/// CoreBluetooth's peripheral UUID; never falls back to the spoofable GAP name.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn matches_preferred_id(preferred_id: Option<&str>, discovered_id: &str) -> bool {
    preferred_id.is_some_and(|pref| !pref.is_empty() && pref == discovered_id)
}

/// Inserts or updates a discovered device, sorts strongest-first, and evicts
/// the weakest non-pinned devices above [`MAX_DISCOVERED_DEVICES`]. Returns
/// the IDs that were evicted so the caller can release their CoreBluetooth
/// handles in lockstep.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn upsert_discovered_device(
    devices: &mut Vec<BleDevice>,
    device: BleDevice,
    pinned_ids: &[&str],
) -> Vec<String> {
    if let Some(existing) = devices.iter_mut().find(|d| d.id == device.id) {
        existing.name = device.name;
        existing.rssi = device.rssi;
    } else {
        devices.push(device);
    }
    devices.sort_by(|a, b| b.rssi.cmp(&a.rssi).then_with(|| a.id.cmp(&b.id)));
    let mut evicted = Vec::new();
    while devices.len() > MAX_DISCOVERED_DEVICES {
        let Some(pos) = devices
            .iter()
            .rposition(|d| !pinned_ids.contains(&d.id.as_str()))
        else {
            break;
        };
        evicted.push(devices.remove(pos).id);
    }
    evicted
}

/// Drops every device not listed in `keep_ids` and returns the removed IDs.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn prune_devices(devices: &mut Vec<BleDevice>, keep_ids: &[&str]) -> Vec<String> {
    let mut removed = Vec::new();
    devices.retain(|d| {
        if keep_ids.contains(&d.id.as_str()) {
            true
        } else {
            removed.push(d.id.clone());
            false
        }
    });
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_joins_points_and_holds_the_ends() {
        let points = fixture_points("# rest, then a climb\n10 60\n20 80\n").unwrap();
        assert_eq!(fixture_bpm(&points, 0.0), 60);
        assert_eq!(fixture_bpm(&points, 15.0), 70);
        assert_eq!(fixture_bpm(&points, 99.0), 80);
        assert!(fixture_points("20 80\n10 60\n").is_err());
        assert!(fixture_points("10 sixty\n").is_err());
        assert!(fixture_points("").is_err());
    }

    #[test]
    fn fixture_readings_reach_the_monitor_as_a_connected_sensor() {
        let monitor = BleMonitor::new();
        monitor.play_fixture("0 72\n").unwrap();
        for _ in 0..500 {
            if monitor.snapshot().live_bpm.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let snap = monitor.snapshot();
        assert_eq!(snap.live_bpm, Some(72));
        assert_eq!(snap.connected_name.as_deref(), Some("Heart rate fixture"));
        assert_eq!(monitor.drain_measurements()[0].1.bpm, 72);
    }

    #[test]
    fn matches_preferred_id_requires_exact_nonempty_uuid() {
        assert!(matches_preferred_id(Some("UUID-1"), "UUID-1"));
        assert!(!matches_preferred_id(Some("UUID-1"), "UUID-2"));
        assert!(!matches_preferred_id(Some("UUID-1"), "uuid-1"));
        assert!(!matches_preferred_id(Some(""), ""));
        assert!(!matches_preferred_id(None, "UUID-1"));
    }

    #[test]
    fn upsert_caps_devices_and_preserves_pinned() {
        let mut devices = Vec::new();
        // Insert a pinned sensor with the weakest RSSI first.
        upsert_discovered_device(
            &mut devices,
            BleDevice {
                id: "pinned".into(),
                name: "My Watch".into(),
                rssi: -100,
            },
            &["pinned"],
        );
        let mut evicted_total = Vec::new();
        for i in 0..(MAX_DISCOVERED_DEVICES + 10) {
            let evicted = upsert_discovered_device(
                &mut devices,
                BleDevice {
                    id: format!("dev-{i:03}"),
                    name: "Spoof".into(),
                    rssi: -90 + (i as i32),
                },
                &["pinned"],
            );
            evicted_total.extend(evicted);
        }
        assert_eq!(devices.len(), MAX_DISCOVERED_DEVICES);
        assert!(devices.iter().any(|d| d.id == "pinned"));
        assert_eq!(evicted_total.len(), 11);
        assert!(!evicted_total.iter().any(|id| id == "pinned"));
    }

    #[test]
    fn prune_devices_keeps_only_active_ids() {
        let mut devices = vec![
            BleDevice {
                id: "a".into(),
                name: "A".into(),
                rssi: -40,
            },
            BleDevice {
                id: "b".into(),
                name: "B".into(),
                rssi: -50,
            },
            BleDevice {
                id: "c".into(),
                name: "C".into(),
                rssi: -60,
            },
        ];
        let removed = prune_devices(&mut devices, &["b"]);
        assert_eq!(removed, vec!["a", "c"]);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id, "b");
    }
}
