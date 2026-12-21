//! CoreBluetooth bridge for standard BLE Heart Rate (`0x180D` / `0x2A37`)
//! sensors (Garmin, Whoop, COROS, Suunto straps, Fitbit Charge 6+, and
//! Apple Watch / Pixel Watch BLE HR broadcaster apps).
//!
//! Runs on the main run loop (`CBCentralManager` with `queue: nil`), matching
//! `macos.rs`'s `StatusTarget` pattern so Objective-C objects stay on one
//! thread and never race.

#![allow(
    unsafe_code,
    reason = "CoreBluetooth Objective-C bridge; every unsafe block has a SAFETY comment"
)]

use std::cell::RefCell;
use std::collections::HashMap;

use attune_core::biometrics::parse_hr_measurement;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadOnly, Message, define_class, msg_send};
use objc2_foundation::{MainThreadMarker, NSArray, NSData, NSError, NSNumber, NSObject, NSString};

use crate::biometrics::{
    BleDevice, BleMonitor, BluetoothState, matches_preferred_id, prune_devices,
    upsert_discovered_device,
};

#[link(name = "CoreBluetooth", kind = "framework")]
unsafe extern "C" {}

const HR_SERVICE_UUID: &str = "180D";
const HR_MEASUREMENT_UUID: &str = "2A37";

struct DelegateIvars {
    monitor: BleMonitor,
    preferred_id: RefCell<Option<String>>,
    /// Strong references to discovered peripherals (CoreBluetooth drops a
    /// connection if the peripheral is not retained by the caller).
    peripherals: RefCell<HashMap<String, Retained<NSObject>>>,
    active: RefCell<Option<Retained<NSObject>>>,
    want_scan: RefCell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and no custom Drop.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    struct BleDelegate;

    // SAFETY: NSObjectProtocol has no extra requirements.
    unsafe impl NSObjectProtocol for BleDelegate {}

    impl BleDelegate {
        // SAFETY: CBCentralManagerDelegate `centralManagerDidUpdateState:`
        // takes the central manager and returns void.
        #[unsafe(method(centralManagerDidUpdateState:))]
        fn did_update_state(&self, central: &NSObject) {
            // SAFETY: `-[CBCentralManager state]` returns CBManagerState (NSInteger).
            let raw: isize = unsafe { msg_send![central, state] };
            let state = match raw {
                0 | 1 => BluetoothState::Unknown,
                2 => BluetoothState::Unsupported,
                3 => BluetoothState::Unauthorized,
                4 => BluetoothState::PoweredOff,
                5 => BluetoothState::Ready,
                _ => BluetoothState::Unknown,
            };
            self.ivars().monitor.mutate(|snap| {
                snap.state = state;
                if state != BluetoothState::Ready {
                    snap.scanning = false;
                    snap.connected_id = None;
                    snap.connected_name = None;
                    snap.connecting_id = None;
                    snap.live_bpm = None;
                    snap.live_rmssd_ms = None;
                }
            });
            if state == BluetoothState::Ready {
                let pref = self.ivars().preferred_id.borrow().clone();
                let want_scan = *self.ivars().want_scan.borrow();
                if let Some(pref) = pref {
                    self.try_connect_preferred(central, &pref);
                    // Also scan for 0x180D so the remembered sensor auto-connects
                    // when it starts broadcasting after launch.
                    self.begin_scan(central);
                } else if want_scan {
                    self.begin_scan(central);
                }
            }
        }

        // SAFETY: CBCentralManagerDelegate discovery callback signature.
        #[unsafe(method(centralManager:didDiscoverPeripheral:advertisementData:RSSI:))]
        fn did_discover_peripheral(
            &self,
            central: &NSObject,
            peripheral: &NSObject,
            _adv: &NSObject,
            rssi: &NSNumber,
        ) {
            let Some(id) = peripheral_id(peripheral) else {
                return;
            };
            let name = peripheral_name(peripheral).unwrap_or_else(|| "Heart rate sensor".into());
            let rssi_val = rssi.intValue();
            // Retain the peripheral so connectPeripheral: succeeds later.
            let retained = peripheral.retain();
            self.ivars()
                .peripherals
                .borrow_mut()
                .insert(id.clone(), retained);

            let pref_id = self.ivars().preferred_id.borrow().clone();
            let mut evicted = Vec::new();
            self.ivars().monitor.mutate(|snap| {
                let mut pinned = Vec::with_capacity(3);
                if let Some(pref) = pref_id.as_deref() {
                    pinned.push(pref);
                }
                if let Some(conn) = snap.connected_id.as_deref() {
                    pinned.push(conn);
                }
                if let Some(connecting) = snap.connecting_id.as_deref() {
                    pinned.push(connecting);
                }
                evicted = upsert_discovered_device(
                    &mut snap.devices,
                    BleDevice {
                        id: id.clone(),
                        name: name.clone(),
                        rssi: rssi_val,
                    },
                    &pinned,
                );
            });
            if !evicted.is_empty() {
                let mut peripherals = self.ivars().peripherals.borrow_mut();
                for stale in evicted {
                    peripherals.remove(&stale);
                }
            }

            // Auto-connect only when CoreBluetooth's peripheral UUID matches
            // the remembered sensor and nothing is connected.
            let has_active = self.ivars().active.borrow().is_some();
            if matches_preferred_id(pref_id.as_deref(), &id) && !has_active {
                self.connect_peripheral(central, &id);
            }
        }

        // SAFETY: CBCentralManagerDelegate connection callback signature.
        #[unsafe(method(centralManager:didConnectPeripheral:))]
        fn did_connect_peripheral(&self, central: &NSObject, peripheral: &NSObject) {
            let id = peripheral_id(peripheral);
            let name = peripheral_name(peripheral).unwrap_or_else(|| "Heart rate sensor".into());
            // Stop background auto-reconnect scan once connected (unless the
            // user explicitly started a scan in Settings).
            let want_scan = *self.ivars().want_scan.borrow();
            if !want_scan {
                // SAFETY: `stopScan` takes no arguments.
                unsafe {
                    let _: () = msg_send![central, stopScan];
                }
            }
            self.ivars().monitor.clear_rr();
            let pref_id = self.ivars().preferred_id.borrow().clone();
            let mut removed = Vec::new();
            self.ivars().monitor.mutate(|snap| {
                if !want_scan {
                    snap.scanning = false;
                }
                snap.connected_id = id.clone();
                snap.connected_name = Some(name);
                snap.connecting_id = None;
                snap.error = None;
                if !want_scan {
                    let mut keep = Vec::with_capacity(2);
                    if let Some(conn) = id.as_deref() {
                        keep.push(conn);
                    }
                    if let Some(pref) = pref_id.as_deref() {
                        keep.push(pref);
                    }
                    removed = prune_devices(&mut snap.devices, &keep);
                }
            });
            if !removed.is_empty() {
                let mut peripherals = self.ivars().peripherals.borrow_mut();
                for stale in removed {
                    peripherals.remove(&stale);
                }
            }
            // SAFETY: `setDelegate:` takes id<CBPeripheralDelegate> (self lives in BLE_CONTROLLER).
            unsafe {
                let _: () = msg_send![peripheral, setDelegate: self];
            }
            if let Some(services) = uuid_array(HR_SERVICE_UUID) {
                // SAFETY: `discoverServices:` takes an NSArray<CBUUID*>.
                unsafe {
                    let _: () = msg_send![peripheral, discoverServices: &*services];
                }
            }
        }

        // SAFETY: CBCentralManagerDelegate connection failure callback signature.
        #[unsafe(method(centralManager:didFailToConnectPeripheral:error:))]
        fn did_fail_to_connect(
            &self,
            _central: &NSObject,
            _peripheral: &NSObject,
            error: *const NSError,
        ) {
            *self.ivars().active.borrow_mut() = None;
            // SAFETY: `error` is either null or a valid NSError passed by CoreBluetooth.
            let msg = unsafe { error.as_ref() }
                .map(|e| e.localizedDescription().to_string())
                .unwrap_or_else(|| "Could not connect to sensor".into());
            self.ivars().monitor.mutate(|snap| {
                snap.connecting_id = None;
                snap.connected_id = None;
                snap.connected_name = None;
                snap.error = Some(msg);
            });
        }

        // SAFETY: CBCentralManagerDelegate disconnect callback signature.
        #[unsafe(method(centralManager:didDisconnectPeripheral:error:))]
        fn did_disconnect(
            &self,
            central: &NSObject,
            _peripheral: &NSObject,
            _error: *const NSError,
        ) {
            *self.ivars().active.borrow_mut() = None;
            self.ivars().monitor.clear_rr();
            self.ivars().monitor.mutate(|snap| {
                snap.connected_id = None;
                snap.connected_name = None;
                snap.connecting_id = None;
                snap.live_bpm = None;
                snap.live_rmssd_ms = None;
            });
            // Automatically resume watching for the remembered sensor if the
            // user did not explicitly disconnect/forget it.
            let pref = self.ivars().preferred_id.borrow().clone();
            if let Some(pref) = pref {
                self.try_connect_preferred(central, &pref);
                self.begin_scan(central);
            }
        }

        // SAFETY: CBPeripheralDelegate service discovery callback signature.
        #[unsafe(method(peripheral:didDiscoverServices:))]
        fn did_discover_services(&self, peripheral: &NSObject, _error: *const NSError) {
            // SAFETY: `-[CBPeripheral services]` returns NSArray<CBService*> or nil.
            let services: Option<Retained<NSArray<NSObject>>> =
                unsafe { msg_send![peripheral, services] };
            let Some(services) = services else {
                return;
            };
            let Some(chars) = uuid_array(HR_MEASUREMENT_UUID) else {
                return;
            };
            for service in services {
                // SAFETY: `discoverCharacteristics:forService:` takes NSArray<CBUUID*> and CBService*.
                unsafe {
                    let _: () = msg_send![
                        peripheral,
                        discoverCharacteristics: &*chars,
                        forService: &*service
                    ];
                }
            }
        }

        // SAFETY: CBPeripheralDelegate characteristic discovery callback signature.
        #[unsafe(method(peripheral:didDiscoverCharacteristicsForService:error:))]
        fn did_discover_characteristics(
            &self,
            peripheral: &NSObject,
            service: &NSObject,
            _error: *const NSError,
        ) {
            // SAFETY: `-[CBService characteristics]` returns NSArray<CBCharacteristic*> or nil.
            let chars: Option<Retained<NSArray<NSObject>>> =
                unsafe { msg_send![service, characteristics] };
            let Some(chars) = chars else {
                return;
            };
            for ch in chars {
                // SAFETY: `setNotifyValue:forCharacteristic:` enables GATT notifications.
                unsafe {
                    let _: () = msg_send![peripheral, setNotifyValue: true, forCharacteristic: &*ch];
                }
            }
        }

        // SAFETY: CBPeripheralDelegate value update callback signature.
        #[unsafe(method(peripheral:didUpdateValueForCharacteristic:error:))]
        fn did_update_value(
            &self,
            peripheral: &NSObject,
            characteristic: &NSObject,
            _error: *const NSError,
        ) {
            // SAFETY: `-[CBCharacteristic value]` returns NSData* or nil.
            let data: Option<Retained<NSData>> = unsafe { msg_send![characteristic, value] };
            let Some(data) = data else {
                return;
            };
            let bytes = data.to_vec();
            if let Some(measurement) = parse_hr_measurement(&bytes) {
                let name = peripheral_name(peripheral).unwrap_or_else(|| "Heart rate sensor".into());
                self.ivars().monitor.push_measurement(name, measurement);
            }
        }
    }
);

impl BleDelegate {
    fn new(
        monitor: BleMonitor,
        preferred: Option<(String, String)>,
        mtm: MainThreadMarker,
    ) -> Retained<Self> {
        let pref_id = preferred.map(|(id, _)| id);
        let this = Self::alloc(mtm).set_ivars(DelegateIvars {
            monitor,
            preferred_id: RefCell::new(pref_id),
            peripherals: RefCell::new(HashMap::new()),
            active: RefCell::new(None),
            want_scan: RefCell::new(false),
        });
        // SAFETY: NSObject's designated initializer on a fresh allocation.
        unsafe { msg_send![super(this), init] }
    }

    fn begin_scan(&self, central: &NSObject) {
        let Some(services) = uuid_array(HR_SERVICE_UUID) else {
            return;
        };
        let nil: *const AnyObject = std::ptr::null();
        // SAFETY: `scanForPeripheralsWithServices:options:` accepts NSArray<CBUUID*> and nil options.
        unsafe {
            let _: () = msg_send![
                central,
                scanForPeripheralsWithServices: &*services,
                options: nil
            ];
        }
        self.ivars().monitor.mutate(|snap| {
            snap.scanning = true;
            snap.error = None;
        });
    }

    fn try_connect_preferred(&self, central: &NSObject, id: &str) {
        let known = self.ivars().peripherals.borrow().contains_key(id);
        if known {
            self.connect_peripheral(central, id);
            return;
        }
        let Some(nsuuid_cls) = AnyClass::get(c"NSUUID") else {
            return;
        };
        let id_str = NSString::from_str(id);
        // SAFETY: `[[NSUUID alloc] initWithUUIDString:]` returns an NSUUID or nil for invalid strings.
        let uuid: Option<Retained<NSObject>> = unsafe {
            let alloc: Allocated<NSObject> = msg_send![nsuuid_cls, alloc];
            msg_send![alloc, initWithUUIDString: &*id_str]
        };
        let Some(uuid) = uuid else {
            return;
        };
        let ids = NSArray::from_retained_slice(&[uuid]);
        // SAFETY: `retrievePeripheralsWithIdentifiers:` takes NSArray<NSUUID*> and returns NSArray<CBPeripheral*>.
        let found: Option<Retained<NSArray<NSObject>>> =
            unsafe { msg_send![central, retrievePeripheralsWithIdentifiers: &*ids] };
        if let Some(p) = found.and_then(|arr| arr.firstObject()) {
            self.ivars()
                .peripherals
                .borrow_mut()
                .insert(id.to_string(), p);
            self.connect_peripheral(central, id);
            return;
        }
        // Fallback: check peripherals already connected to macOS with 0x180D.
        if let Some(services) = uuid_array(HR_SERVICE_UUID) {
            // SAFETY: `retrieveConnectedPeripheralsWithServices:` takes NSArray<CBUUID*>.
            let connected: Option<Retained<NSArray<NSObject>>> =
                unsafe { msg_send![central, retrieveConnectedPeripheralsWithServices: &*services] };
            if let Some(connected) = connected {
                for p in connected {
                    let Some(pid) = peripheral_id(&p) else {
                        continue;
                    };
                    if pid == id {
                        self.ivars().peripherals.borrow_mut().insert(pid.clone(), p);
                        self.connect_peripheral(central, &pid);
                        return;
                    }
                }
            }
        }
    }

    fn connect_peripheral(&self, central: &NSObject, id: &str) {
        let peripheral = self.ivars().peripherals.borrow().get(id).cloned();
        let Some(peripheral) = peripheral else {
            return;
        };
        *self.ivars().preferred_id.borrow_mut() = Some(id.to_string());
        *self.ivars().active.borrow_mut() = Some(peripheral.clone());
        self.ivars().monitor.mutate(|snap| {
            snap.connecting_id = Some(id.to_string());
            snap.error = None;
        });
        let nil: *const AnyObject = std::ptr::null();
        // SAFETY: `connectPeripheral:options:` takes a retained CBPeripheral* and nil options.
        unsafe {
            let _: () = msg_send![central, connectPeripheral: &*peripheral, options: nil];
        }
    }
}

fn uuid_array(code: &str) -> Option<Retained<NSArray<NSObject>>> {
    let cls = AnyClass::get(c"CBUUID")?;
    let s = NSString::from_str(code);
    // SAFETY: `+[CBUUID UUIDWithString:]` takes an NSString and returns a CBUUID.
    let uuid: Option<Retained<NSObject>> = unsafe { msg_send![cls, UUIDWithString: &*s] };
    Some(NSArray::from_retained_slice(&[uuid?]))
}

fn peripheral_id(peripheral: &NSObject) -> Option<String> {
    // SAFETY: `-[CBPeripheral identifier]` returns an NSUUID.
    let uuid: Option<Retained<NSObject>> = unsafe { msg_send![peripheral, identifier] };
    let uuid = uuid?;
    // SAFETY: `-[NSUUID UUIDString]` returns an NSString.
    let s: Option<Retained<NSString>> = unsafe { msg_send![&*uuid, UUIDString] };
    Some(s?.to_string())
}

fn peripheral_name(peripheral: &NSObject) -> Option<String> {
    // SAFETY: `-[CBPeripheral name]` returns an NSString or nil.
    let s: Option<Retained<NSString>> = unsafe { msg_send![peripheral, name] };
    let name = s?.to_string();
    let trimmed = name.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

struct Controller {
    central: Retained<NSObject>,
    delegate: Retained<BleDelegate>,
}

thread_local! {
    static BLE: RefCell<Option<Controller>> = const { RefCell::new(None) };
}

pub fn enable(monitor: BleMonitor, preferred: Option<(String, String)>) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    BLE.with(|slot| {
        if let Some(ctrl) = slot.borrow().as_ref() {
            let pref_id = preferred.map(|(id, _)| id);
            *ctrl.delegate.ivars().preferred_id.borrow_mut() = pref_id.clone();
            if let Some(pref) = pref_id {
                ctrl.delegate.try_connect_preferred(&ctrl.central, &pref);
                // SAFETY: `-[CBCentralManager state]` returns CBManagerState (5 = PoweredOn).
                let raw: isize = unsafe { msg_send![&*ctrl.central, state] };
                if raw == 5 {
                    ctrl.delegate.begin_scan(&ctrl.central);
                }
            }
            return;
        }
        let Some(cls) = AnyClass::get(c"CBCentralManager") else {
            monitor.mutate(|snap| snap.state = BluetoothState::Unsupported);
            return;
        };
        let delegate = BleDelegate::new(monitor.clone(), preferred, mtm);
        let nil: *const AnyObject = std::ptr::null();
        // SAFETY: `[[CBCentralManager alloc] initWithDelegate:queue:]` with nil
        // queue dispatches all callbacks on the main run loop.
        let central: Option<Retained<NSObject>> = unsafe {
            let alloc: Allocated<NSObject> = msg_send![cls, alloc];
            msg_send![alloc, initWithDelegate: &*delegate, queue: nil]
        };
        if let Some(central) = central {
            monitor.mutate(|snap| snap.state = BluetoothState::Unknown);
            *slot.borrow_mut() = Some(Controller { central, delegate });
        } else {
            monitor.mutate(|snap| snap.state = BluetoothState::Unsupported);
        }
    });
}

pub fn disable() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    BLE.with(|slot| {
        if let Some(ctrl) = slot.borrow_mut().take() {
            // SAFETY: `stopScan` takes no arguments.
            unsafe {
                let _: () = msg_send![&*ctrl.central, stopScan];
            }
            if let Some(p) = ctrl.delegate.ivars().active.borrow_mut().take() {
                // SAFETY: `cancelPeripheralConnection:` cancels an active peripheral.
                unsafe {
                    let _: () = msg_send![&*ctrl.central, cancelPeripheralConnection: &*p];
                }
            }
        }
    });
}

pub fn start_scan() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    BLE.with(|slot| {
        let borrow = slot.borrow();
        let Some(ctrl) = borrow.as_ref() else {
            return;
        };
        *ctrl.delegate.ivars().want_scan.borrow_mut() = true;
        // SAFETY: `-[CBCentralManager state]` returns CBManagerState (5 = PoweredOn).
        let raw: isize = unsafe { msg_send![&*ctrl.central, state] };
        if raw == 5 {
            ctrl.delegate.begin_scan(&ctrl.central);
        }
    });
}

pub fn stop_scan() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    BLE.with(|slot| {
        let borrow = slot.borrow();
        let Some(ctrl) = borrow.as_ref() else {
            return;
        };
        *ctrl.delegate.ivars().want_scan.borrow_mut() = false;
        // SAFETY: `stopScan` takes no arguments.
        unsafe {
            let _: () = msg_send![&*ctrl.central, stopScan];
        }
        ctrl.delegate.ivars().monitor.mutate(|snap| {
            snap.scanning = false;
        });
    });
}

pub fn connect(device_id: &str) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    BLE.with(|slot| {
        let borrow = slot.borrow();
        let Some(ctrl) = borrow.as_ref() else {
            return;
        };
        ctrl.delegate.connect_peripheral(&ctrl.central, device_id);
    });
}

pub fn disconnect() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    BLE.with(|slot| {
        let borrow = slot.borrow();
        let Some(ctrl) = borrow.as_ref() else {
            return;
        };
        *ctrl.delegate.ivars().preferred_id.borrow_mut() = None;
        if let Some(p) = ctrl.delegate.ivars().active.borrow_mut().take() {
            // SAFETY: `cancelPeripheralConnection:` cancels an active peripheral.
            unsafe {
                let _: () = msg_send![&*ctrl.central, cancelPeripheralConnection: &*p];
            }
        }
        ctrl.delegate.ivars().monitor.mutate(|snap| {
            snap.connected_id = None;
            snap.connected_name = None;
            snap.connecting_id = None;
            snap.live_bpm = None;
            snap.live_rmssd_ms = None;
        });
    });
}
