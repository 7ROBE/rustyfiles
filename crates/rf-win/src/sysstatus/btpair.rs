//! On-demand Bluetooth device discovery, pairing, and unpairing (WinRT `DeviceInformation` /
//! `DeviceInformationCustomPairing`).
//!
//! ZERO IDLE OVERHEAD. Nothing runs until the user opens the Bluetooth detail card and explicitly
//! clicks "Scan nearby devices" (`Discovery::start`). Dropping the returned [`Discovery`] handle
//! stops both WinRT `DeviceWatcher`s, removes every event handler, and ends the MTA worker thread.
//!
//! PAIRING uses `DeviceInformationCustomPairing` (`ConfirmOnly | ConfirmPinMatch`) so unpackaged
//! desktop / Explorer-free Shell mode can pair headphones, speakers, mice, and controllers directly
//! without Windows' UWP pairing dialog. Devices that require typing a PIN return
//! [`PairOutcome::NeedsPin`] so the UI can direct the user cleanly.

use std::collections::HashMap;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationCustomPairing, DeviceInformationKind, DeviceInformationUpdate,
    DevicePairingKinds, DevicePairingProtectionLevel, DevicePairingRequestedEventArgs, DevicePairingResultStatus,
    DeviceUnpairingResultStatus, DeviceWatcher,
};
use windows::Foundation::TypedEventHandler;
use windows::core::HSTRING;
use windows_collections::IIterable;

use super::init_mta;

/// Classic Bluetooth Association Endpoint protocol GUID (`AEP`).
const AEP_BT_CLASSIC: &str = "{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}";
/// Bluetooth Low Energy Association Endpoint protocol GUID (`AEP`).
const AEP_BT_LE: &str = "{bb7bb05e-5972-42b5-94fc-76eaa7084d49}";

/// AEP additional properties required so Windows populates `Pairing.CanPair`, `Pairing.IsPaired`,
/// and device addresses on discovered Bluetooth endpoints.
fn aep_props() -> IIterable<HSTRING> {
    vec![
        HSTRING::from("System.Devices.Aep.CanPair"),
        HSTRING::from("System.Devices.Aep.IsPaired"),
        HSTRING::from("System.Devices.Aep.DeviceAddress"),
        HSTRING::from("System.Devices.Aep.IsConnected"),
        HSTRING::from("System.Devices.Aep.Bluetooth.Le.IsConnectable"),
    ]
    .into()
}

fn aep_selector(protocol_guid: &str, paired: bool) -> HSTRING {
    let flag = if paired { "True" } else { "False" };
    HSTRING::from(format!(
        "System.Devices.Aep.ProtocolId:=\"{protocol_guid}\" AND System.Devices.Aep.IsPaired:=System.StructuredQueryType.Boolean#{flag}"
    ))
}

/// One nearby unpaired Bluetooth device found during an active scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NearbyDevice {
    /// WinRT `DeviceInformation.Id`, passed to [`pair_device`].
    pub id: String,
    pub name: String,
    /// Twelve capital hex digits when the WinRT id carries a Bluetooth MAC address.
    pub address: Option<String>,
    /// True when found via the Bluetooth Low Energy selector rather than Classic Bluetooth.
    pub le: bool,
    /// True when Windows reports `Pairing.CanPair == true`.
    pub can_pair: bool,
}

/// Result of attempting to pair a discovered device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairOutcome {
    Paired,
    AlreadyPaired,
    /// The device requires a PIN or passkey ceremony not supported inline; open Windows Bluetooth settings.
    NeedsPin,
    Failed,
}

/// Pure deduplication and stable sorting of raw discovered entries.
///
/// Dual-mode headsets and phones advertise on both Classic Bluetooth and BLE with the same address
/// (often with a truncated BLE name). Entries sharing an address are merged into one row, keeping
/// the longer name and preferring the Classic endpoint (which exposes A2DP/HFP audio) when pairable.
pub fn merge_nearby(entries: Vec<NearbyDevice>) -> Vec<NearbyDevice> {
    let mut merged: Vec<NearbyDevice> = Vec::new();
    for dev in entries {
        let trimmed = dev.name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let dev = NearbyDevice { name: trimmed.to_string(), ..dev };
        let existing = if dev.address.is_some() {
            merged.iter_mut().find(|m| m.address == dev.address)
        } else {
            merged.iter_mut().find(|m| m.id == dev.id)
        };
        match existing {
            Some(first) => {
                // Prefer a pairable Classic entry over BLE so headsets pair with their audio profiles.
                let take_id = (!first.can_pair && dev.can_pair) || (first.le && !dev.le && dev.can_pair);
                if take_id {
                    first.id = dev.id;
                    first.le = dev.le;
                }
                first.can_pair |= dev.can_pair;
                if dev.name.chars().count() > first.name.chars().count() {
                    first.name = dev.name;
                }
            }
            None => merged.push(dev),
        }
    }
    merged.sort_by(|a, b| {
        b.can_pair
            .cmp(&a.can_pair)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    merged
}

/// Maps a WinRT [`DevicePairingResultStatus`] (plus whether a PIN ceremony was requested) into [`PairOutcome`].
pub fn classify_pair_status(status: DevicePairingResultStatus, pin_requested: bool) -> PairOutcome {
    if pin_requested && status != DevicePairingResultStatus::Paired && status != DevicePairingResultStatus::AlreadyPaired {
        return PairOutcome::NeedsPin;
    }
    match status {
        DevicePairingResultStatus::Paired => PairOutcome::Paired,
        DevicePairingResultStatus::AlreadyPaired => PairOutcome::AlreadyPaired,
        DevicePairingResultStatus::ProtectionLevelCouldNotBeMet
        | DevicePairingResultStatus::AuthenticationNotAllowed
        | DevicePairingResultStatus::InvalidCeremonyData
        | DevicePairingResultStatus::RequiredHandlerNotRegistered => PairOutcome::NeedsPin,
        _ => PairOutcome::Failed,
    }
}

/// Active nearby-device discovery session. Dropping it stops scanning immediately.
#[must_use = "dropping Discovery stops Bluetooth scanning"]
pub struct Discovery {
    tx: Option<Sender<Msg>>,
}

impl Drop for Discovery {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Msg::Quit);
        }
    }
}

enum Msg {
    Added(NearbyDevice),
    Removed(String),
    Quit,
}

const BURST: Duration = Duration::from_millis(160);

impl Discovery {
    /// Starts active Classic + BLE unpaired discovery on a dedicated MTA thread. `on_change` is
    /// invoked from that thread whenever the deduplicated list of nearby devices changes.
    pub fn start(on_change: impl Fn(&[NearbyDevice]) + Send + Sync + 'static) -> Discovery {
        let (tx, rx) = channel::<Msg>();
        let wake = tx.clone();
        let spawned = std::thread::Builder::new().name("rf-bt-scan".into()).spawn(move || {
            init_mta();
            let mut watchers = start_watchers(&wake);
            let mut raw: HashMap<String, NearbyDevice> = HashMap::new();
            let mut last_sent: Vec<NearbyDevice> = Vec::new();
            let mut quit = false;

            while !quit {
                let first = match rx.recv() {
                    Ok(msg) => msg,
                    Err(_) => break,
                };
                match first {
                    Msg::Quit => break,
                    Msg::Added(dev) => {
                        raw.insert(dev.id.clone(), dev);
                    }
                    Msg::Removed(id) => {
                        raw.remove(&id);
                    }
                }
                // Coalesce burst of initial advertisements before pushing to the UI.
                loop {
                    match rx.recv_timeout(BURST) {
                        Ok(Msg::Quit) => {
                            quit = true;
                            break;
                        }
                        Ok(Msg::Added(dev)) => {
                            raw.insert(dev.id.clone(), dev);
                        }
                        Ok(Msg::Removed(id)) => {
                            raw.remove(&id);
                        }
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => {
                            quit = true;
                            break;
                        }
                    }
                }
                if quit {
                    break;
                }
                let next = merge_nearby(raw.values().cloned().collect());
                if next != last_sent {
                    on_change(&next);
                    last_sent = next;
                }
            }

            for (w, a, u, r) in watchers.drain(..) {
                let _ = w.Stop();
                let _ = w.RemoveAdded(a);
                let _ = w.RemoveUpdated(u);
                let _ = w.RemoveRemoved(r);
            }
        });
        if let Err(e) = spawned {
            log::warn!("btpair: scanner thread did not start: {e}");
        }
        Discovery { tx: Some(tx) }
    }
}

fn device_from_info(info: &DeviceInformation, le: bool) -> Option<NearbyDevice> {
    let id = info.Id().ok()?.to_string();
    let name = info.Name().ok()?.to_string();
    if name.trim().is_empty() {
        return None;
    }
    let pairing = info.Pairing().ok();
    if pairing.as_ref().and_then(|p| p.IsPaired().ok()).unwrap_or(false) {
        return None;
    }
    let can_pair = pairing.and_then(|p| p.CanPair().ok()).unwrap_or(false);
    let address = super::btaudio::address_of_winrt_id(&id);
    Some(NearbyDevice { id, name, address, le, can_pair })
}

fn start_watchers(tx: &Sender<Msg>) -> Vec<(DeviceWatcher, i64, i64, i64)> {
    // Watch Bluetooth Classic and BLE Association Endpoints (`DeviceInformationKind::AssociationEndpoint`)
    // with `System.Devices.Aep.CanPair` requested; `DeviceInterface` watchers always report `CanPair == false`.
    let selectors = [
        (aep_selector(AEP_BT_CLASSIC, false), false),
        (aep_selector(AEP_BT_LE, false), true),
    ];
    let mut out = Vec::new();
    for (sel, le) in selectors {
        let Ok(w) = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
            &sel,
            &aep_props(),
            DeviceInformationKind::AssociationEndpoint,
        ) else {
            continue;
        };
        let tx_add = tx.clone();
        let tx_upd = tx.clone();
        let tx_rem = tx.clone();
        let a = w.Added(&TypedEventHandler::<DeviceWatcher, DeviceInformation>::new(move |_, info| {
            if let Some(info) = info.as_ref()
                && let Some(dev) = device_from_info(info, le)
            {
                let _ = tx_add.send(Msg::Added(dev));
            }
            Ok(())
        }));
        let u = w.Updated(&TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, upd| {
            if let Some(upd) = upd.as_ref()
                && let Ok(id) = upd.Id()
                && let Ok(op) = DeviceInformation::CreateFromIdAsyncWithKindAndAdditionalProperties(
                    &id,
                    &aep_props(),
                    DeviceInformationKind::AssociationEndpoint,
                )
                && let Ok(info) = op.join()
                && let Some(dev) = device_from_info(&info, le)
            {
                let _ = tx_upd.send(Msg::Added(dev));
            }
            Ok(())
        }));
        let r = w.Removed(&TypedEventHandler::<DeviceWatcher, DeviceInformationUpdate>::new(move |_, upd| {
            if let Some(upd) = upd.as_ref()
                && let Ok(id) = upd.Id()
            {
                let _ = tx_rem.send(Msg::Removed(id.to_string()));
            }
            Ok(())
        }));
        if let (Ok(a), Ok(u), Ok(r)) = (a, u, r)
            && w.Start().is_ok()
        {
            out.push((w, a, u, r));
        }
    }
    out
}

/// Attempts to pair an unpaired Bluetooth Association Endpoint by its WinRT [`NearbyDevice::id`].
/// Blocks; call off the UI thread.
pub fn pair_device(device_id: &str) -> PairOutcome {
    init_mta();
    let h_id = HSTRING::from(device_id);
    let info = DeviceInformation::CreateFromIdAsyncWithKindAndAdditionalProperties(
        &h_id,
        &aep_props(),
        DeviceInformationKind::AssociationEndpoint,
    )
    .and_then(|op| op.join())
    .or_else(|_| DeviceInformation::CreateFromIdAsync(&h_id).and_then(|op| op.join()));
    let Ok(info) = info else {
        log::warn!("btpair: CreateFromIdAsync failed for device");
        return PairOutcome::Failed;
    };
    let Ok(pairing) = info.Pairing() else {
        return PairOutcome::Failed;
    };
    if pairing.IsPaired().unwrap_or(false) {
        return PairOutcome::AlreadyPaired;
    }
    let Ok(custom) = pairing.Custom() else {
        return PairOutcome::Failed;
    };
    let pin_needed = Arc::new(Mutex::new(false));
    let pin_flag = pin_needed.clone();
    let token = custom.PairingRequested(&TypedEventHandler::<
        DeviceInformationCustomPairing,
        DevicePairingRequestedEventArgs,
    >::new(move |_, args| {
        if let Some(args) = args.as_ref()
            && let Ok(kind) = args.PairingKind()
        {
            if kind == DevicePairingKinds::ConfirmOnly || kind == DevicePairingKinds::ConfirmPinMatch {
                let _ = args.Accept();
            } else if let Ok(mut flag) = pin_flag.lock() {
                *flag = true;
            }
        }
        Ok(())
    }));
    let Ok(token) = token else {
        return PairOutcome::Failed;
    };
    let kinds = DevicePairingKinds::ConfirmOnly | DevicePairingKinds::ConfirmPinMatch;
    let mut status = custom
        .PairAsync(kinds)
        .and_then(|op| op.join())
        .and_then(|res| res.Status());
    // Some BLE peripherals (mice, controllers, wheels) reject default encryption/MITM protection;
    // retry with `DevicePairingProtectionLevel::None` before reporting failure.
    if matches!(status, Ok(DevicePairingResultStatus::ProtectionLevelCouldNotBeMet)) {
        status = custom
            .PairWithProtectionLevelAsync(kinds, DevicePairingProtectionLevel::None)
            .and_then(|op| op.join())
            .and_then(|res| res.Status());
    }
    let _ = custom.RemovePairingRequested(token);
    let was_pin = pin_needed.lock().map(|g| *g).unwrap_or(false);
    match status {
        Ok(st) => {
            let outcome = classify_pair_status(st, was_pin);
            log::info!("btpair: pairing finished with status {:?} -> {:?}", st, outcome);
            outcome
        }
        Err(e) => {
            log::warn!("btpair: PairAsync failed: {e}");
            PairOutcome::Failed
        }
    }
}

/// Unpairs a paired Bluetooth device matching `address` (preferred, unpairs both Classic and BLE
/// endpoints of a dual-mode device) or `name`. Blocks; call off the UI thread.
pub fn unpair_device(name: &str, address: Option<&str>) -> bool {
    init_mta();
    let selectors = [
        aep_selector(AEP_BT_CLASSIC, true),
        aep_selector(AEP_BT_LE, true),
    ];
    let mut any_unpaired = false;
    for sel in selectors {
        let Some(found) = DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
            &sel,
            &aep_props(),
            DeviceInformationKind::AssociationEndpoint,
        )
        .ok()
        .and_then(|op| op.join().ok()) else {
            continue;
        };
        for info in found {
            let id = match info.Id() {
                Ok(id) => id.to_string(),
                Err(_) => continue,
            };
            let matches = match address {
                Some(addr) => super::btaudio::address_of_winrt_id(&id).as_deref() == Some(addr),
                None => info.Name().ok().is_some_and(|n| n.to_string() == name),
            };
            if !matches {
                continue;
            }
            if let Ok(pairing) = info.Pairing()
                && let Ok(op) = pairing.UnpairAsync()
                && let Ok(res) = op.join()
                && let Ok(st) = res.Status()
            {
                if matches!(st, DeviceUnpairingResultStatus::Unpaired | DeviceUnpairingResultStatus::AlreadyUnpaired) {
                    any_unpaired = true;
                } else {
                    log::warn!("btpair: UnpairAsync returned {:?}", st);
                }
            }
        }
    }
    any_unpaired
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str, address: Option<&str>, le: bool, can_pair: bool) -> NearbyDevice {
        NearbyDevice {
            id: id.into(),
            name: name.into(),
            address: address.map(str::to_string),
            le,
            can_pair,
        }
    }

    #[test]
    fn merge_nearby_deduplicates_dual_mode_devices_and_prefers_classic_longer_name() {
        let list = merge_nearby(vec![
            dev("ble-1", "Buds", Some("AABBCCDDEEFF"), true, true),
            dev("cls-1", "Galaxy Buds Pro", Some("AABBCCDDEEFF"), false, true),
            dev("blank", "   ", Some("112233445566"), true, true),
            dev("mouse", "MX Master", None, true, true),
            dev("mouse", "MX Master 3S", None, true, true),
            dev("unpairable", "Anchor Beacon", Some("001122334455"), true, false),
        ]);
        assert_eq!(list.len(), 3);
        // Pairable devices come first, alphabetically; Classic id & longer name win on address collision.
        assert_eq!(list[0].id, "cls-1");
        assert_eq!(list[0].name, "Galaxy Buds Pro");
        assert!(!list[0].le);
        assert_eq!(list[1].name, "MX Master 3S");
        assert_eq!(list[2].name, "Anchor Beacon");
        assert!(!list[2].can_pair);
    }

    #[test]
    fn classify_pair_status_maps_winrt_outcomes_cleanly() {
        assert_eq!(classify_pair_status(DevicePairingResultStatus::Paired, false), PairOutcome::Paired);
        assert_eq!(classify_pair_status(DevicePairingResultStatus::AlreadyPaired, false), PairOutcome::AlreadyPaired);
        assert_eq!(classify_pair_status(DevicePairingResultStatus::ProtectionLevelCouldNotBeMet, false), PairOutcome::NeedsPin);
        assert_eq!(classify_pair_status(DevicePairingResultStatus::Failed, true), PairOutcome::NeedsPin);
        assert_eq!(classify_pair_status(DevicePairingResultStatus::AuthenticationTimeout, false), PairOutcome::Failed);
    }

    /// Read-only live probe: scans nearby Bluetooth AEPs for 4 seconds and prints what Windows reports.
    #[test]
    #[ignore = "scans real nearby Bluetooth devices for 4 seconds; run by hand"]
    fn live_probe_nearby_bt() {
        let seen = Arc::new(Mutex::new(Vec::<NearbyDevice>::new()));
        let s = seen.clone();
        let _scan = Discovery::start(move |list| {
            if let Ok(mut g) = s.lock() {
                *g = list.to_vec();
            }
        });
        std::thread::sleep(Duration::from_secs(4));
        let found = seen.lock().unwrap().clone();
        println!("FOUND {} nearby AEP devices:", found.len());
        for d in &found {
            println!("  name={:?} le={} can_pair={} addr={:?} id={:?}", d.name, d.le, d.can_pair, d.address, d.id);
        }
    }
}
