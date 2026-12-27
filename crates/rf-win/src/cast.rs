//! Native Windows Cast & Wireless Display discovery and connection engine (zero-idle pure Rust).
//!
//! Discovers:
//! * **Miracast / Wi-Fi Direct wireless displays** via WinRT Association Endpoints
//!   (`System.Devices.Aep.ProtocolId:="{0407d24e-53de-4c9a-9ba1-9ced54641188}"`),
//! * **UPnP / DLNA media & display receivers** (`{0e261de4-12f0-46e6-91ba-428607ccef64}`),
//!   filtering out network routers, gateways, and printers,
//! * **Bluetooth wireless audio receivers** (headsets, speakers, soundbars) with direct native
//!   connect/disconnect via `sysstatus::btaudio::set_connected`.
//!
//! ZERO IDLE OVERHEAD. Nothing runs until the user opens the Cast flyout (`Discovery::start`);
//! dropping [`Discovery`] stops every `DeviceWatcher` and exits the MTA worker thread.

use std::collections::HashMap;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::Duration;

use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationKind, DeviceInformationUpdate, DeviceWatcher,
};
use windows::Foundation::TypedEventHandler;
use windows::core::HSTRING;
use windows_collections::IIterable;

use crate::sysstatus::bluetooth;
use crate::sysstatus::btaudio;
use crate::sysstatus::btpair::{self, PairOutcome};
use crate::sysstatus::radio::{self, Kind as RadioKind, Power as RadioPower};

/// Wi-Fi Direct / Miracast Association Endpoint protocol GUID.
const AEP_WIFI_DIRECT: &str = "{0407d24e-53de-4c9a-9ba1-9ced54641188}";
/// UPnP / DLNA Association Endpoint protocol GUID.
const AEP_UPNP: &str = "{0e261de4-12f0-46e6-91ba-428607ccef64}";

/// Category of a castable wireless display or audio receiver.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CastKind {
    /// Miracast / Wi-Fi Direct wireless display or TV.
    WirelessDisplay,
    /// Network DLNA / UPnP TV or media receiver.
    NetworkMedia,
    /// Bluetooth wireless speaker, soundbar, or headset.
    WirelessAudio,
}

/// One discovered Cast target shown in the HyperGlass Cast flyout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CastDevice {
    pub id: String,
    pub name: String,
    pub kind: CastKind,
    pub connected: bool,
    pub paired: bool,
    pub can_pair: bool,
    /// Twelve capital hex digits for Bluetooth audio devices (used by `btaudio::set_connected`).
    pub address: Option<String>,
    /// True when the audio receiver has active stereo music / voice profiles.
    pub music: bool,
    pub voice: bool,
    /// Battery level in percent when reported by a Bluetooth audio receiver.
    pub battery: Option<u8>,
}

/// Live snapshot delivered to the Cast flyout UI.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CastSnapshot {
    /// True when the PC has a Wi-Fi adapter capable of Miracast / Wi-Fi Direct discovery.
    pub wifi_available: bool,
    /// True when the Wi-Fi radio is currently turned on.
    pub wifi_on: bool,
    /// True while active discovery watchers are running.
    pub scanning: bool,
    /// Deduplicated, stably sorted cast targets.
    pub devices: Vec<CastDevice>,
}

/// Result of attempting to connect or toggle a [`CastDevice`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectOutcome {
    Connected,
    Disconnected,
    /// Paired natively as a wireless endpoint; Windows' Miracast broker handles the encrypted
    /// HDCP/RTSP display stream handoff.
    PairedHandOff,
    /// Device requires a PIN ceremony or Windows Cast broker to finish connecting.
    NeedsWindowsBroker,
    Failed,
}

// ------------------------------------------------------------------ pure filtering, merging & sorting

/// Returns true when a UPnP / DLNA AEP looks like a TV, display, speaker, or media renderer
/// rather than a router, NAS, gateway, or printer.
pub fn is_upnp_cast_target(name: &str, category_hint: Option<&str>) -> bool {
    if let Some(cat) = category_hint {
        let c = cat.to_ascii_lowercase();
        if c.contains("display")
            || c.contains("multimedia.dmr")
            || c.contains("audio")
            || c.contains("television")
            || c.contains("speaker")
            || c.contains("projector")
        {
            return true;
        }
        if c.contains("network.router")
            || c.contains("network.gateway")
            || c.contains("network.accesspoint")
            || c.contains("printer")
            || c.contains("scanner")
            || c.contains("storage")
            || c.contains("multimedia.dms")
        {
            return false;
        }
    }
    let n = name.to_ascii_lowercase();
    let blocked = [
        "router", "gateway", "modem", "internet gateway", "wan ", "printer", "laserjet",
        "deskjet", "officejet", "epson ", "brother ", "canon ", "media server", "plex", "nas",
        "fritz!box", "mikrotik", "unifi", "asus rt-", "tp-link", "netgear", "d-link", "linksys",
    ];
    if blocked.iter().any(|b| n.contains(b)) {
        return false;
    }
    let cast_words = [
        "tv", "television", "bravia", "samsung", "lg ", "webos", "roku", "fire tv", "chromecast",
        "miracast", "display", "monitor", "projector", "screen", "cast", "airplay", "soundbar",
        "speaker", "sonos", "bose", "denon", "yamaha", "marantz", "xbox", "shield", "apple tv",
        "tcl", "hisense", "vizio", "philips", "xiaomi", "mi box",
    ];
    cast_words.iter().any(|w| n.contains(w))
}

/// Deduplicates and sorts discovered cast devices: connected first, then WirelessDisplay ->
/// NetworkMedia -> WirelessAudio, then alphabetically by name.
pub fn merge_devices(entries: Vec<CastDevice>) -> Vec<CastDevice> {
    let mut out: Vec<CastDevice> = Vec::new();
    for dev in entries {
        let trimmed = dev.name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let dev = CastDevice { name: trimmed.to_string(), ..dev };
        let existing = out.iter_mut().find(|o| {
            o.id == dev.id
                || (o.address.is_some() && o.address == dev.address && o.kind == dev.kind)
                || (o.kind == dev.kind && o.name.eq_ignore_ascii_case(&dev.name))
        });
        match existing {
            Some(first) => {
                first.connected |= dev.connected;
                first.paired |= dev.paired;
                first.can_pair |= dev.can_pair;
                first.music |= dev.music;
                first.voice |= dev.voice;
                first.battery = first.battery.or(dev.battery);
                if first.address.is_none() {
                    first.address = dev.address;
                }
                if dev.name.chars().count() > first.name.chars().count() {
                    first.name = dev.name;
                }
            }
            None => out.push(dev),
        }
    }
    out.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

// ------------------------------------------------------------------ live WinRT discovery

fn aep_props() -> IIterable<HSTRING> {
    vec![
        HSTRING::from("System.Devices.Aep.CanPair"),
        HSTRING::from("System.Devices.Aep.IsPaired"),
        HSTRING::from("System.Devices.Aep.IsConnected"),
        HSTRING::from("System.Devices.Aep.DeviceAddress"),
        HSTRING::from("System.Devices.Aep.Category"),
        HSTRING::from("System.Devices.Aep.IsPresent"),
    ]
    .into()
}

fn protocol_selector(guid: &str) -> HSTRING {
    HSTRING::from(format!("System.Devices.Aep.ProtocolId:=\"{guid}\""))
}

fn read_prop_string(info: &DeviceInformation, key: &str) -> Option<String> {
    let props = info.Properties().ok()?;
    let val = props.Lookup(&HSTRING::from(key)).ok()?;
    let pv: windows::Foundation::IPropertyValue = windows::core::Interface::cast(&val).ok()?;
    if let Ok(s) = pv.GetString() {
        let text = s.to_string();
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    let mut arr = windows::core::Array::<HSTRING>::new();
    if pv.GetStringArray(&mut arr).is_ok() && !arr.is_empty() {
        let joined = arr
            .iter()
            .map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    None
}

fn read_prop_bool(info: &DeviceInformation, key: &str) -> Option<bool> {
    let props = info.Properties().ok()?;
    let val = props.Lookup(&HSTRING::from(key)).ok()?;
    let pv: windows::Foundation::IPropertyValue = windows::core::Interface::cast(&val).ok()?;
    pv.GetBoolean().ok()
}

fn device_from_aep(info: &DeviceInformation, kind: CastKind) -> Option<CastDevice> {
    let id = info.Id().ok()?.to_string();
    let name = info.Name().ok()?.to_string();
    if name.trim().is_empty() {
        return None;
    }
    if kind == CastKind::NetworkMedia {
        let cat = read_prop_string(info, "System.Devices.Aep.Category");
        if !is_upnp_cast_target(&name, cat.as_deref()) {
            return None;
        }
    }
    let pairing = info.Pairing().ok();
    let paired = pairing.as_ref().and_then(|p| p.IsPaired().ok()).unwrap_or(false);
    let can_pair = pairing.and_then(|p| p.CanPair().ok()).unwrap_or(false);
    let connected = read_prop_bool(info, "System.Devices.Aep.IsConnected").unwrap_or(false);
    let address = btaudio::address_of_winrt_id(&id);
    Some(CastDevice {
        id,
        name,
        kind,
        connected,
        paired,
        can_pair,
        address,
        music: false,
        voice: false,
        battery: None,
    })
}

fn bt_audio_devices() -> Vec<CastDevice> {
    let snap = bluetooth::read_once();
    if !snap.available || snap.power != RadioPower::On {
        return Vec::new();
    }
    snap.devices
        .into_iter()
        .filter(|d| d.audio)
        .map(|d| CastDevice {
            id: d.address.clone().unwrap_or_else(|| format!("bt:{}", d.name)),
            name: d.name,
            kind: CastKind::WirelessAudio,
            connected: d.connected,
            paired: d.paired,
            can_pair: false,
            address: d.address,
            music: d.music,
            voice: d.voice,
            battery: d.battery,
        })
        .collect()
}

fn read_wifi_state() -> (bool, bool) {
    match radio::find(RadioKind::WiFi) {
        Some(r) => (true, radio::power_of(&r) == RadioPower::On),
        None => (false, false),
    }
}

enum Msg {
    Added(CastDevice),
    Removed(String),
    Rescan,
    Quit,
}

const BURST: Duration = Duration::from_millis(160);
const BT_REFRESH: Duration = Duration::from_secs(3);

/// Active Cast discovery session. Dropping it stops all watchers immediately (zero idle cost).
#[must_use = "dropping Discovery stops Cast scanning"]
pub struct Discovery {
    tx: Option<Sender<Msg>>,
}

impl Discovery {
    /// Starts on-demand discovery of wireless displays, DLNA receivers, and Bluetooth audio sinks.
    pub fn start(on_change: impl Fn(&CastSnapshot) + Send + Sync + 'static) -> Discovery {
        let (tx, rx) = channel::<Msg>();
        let wake = tx.clone();
        let spawned = std::thread::Builder::new().name("rf-cast-scan".into()).spawn(move || {
            crate::sysstatus::init_mta();
            let mut watchers = start_watchers(&wake);
            let mut aep_map: HashMap<String, CastDevice> = HashMap::new();
            let mut last_sent: Option<CastSnapshot> = None;

            let mut publish = |aep_map: &HashMap<String, CastDevice>| {
                let (wifi_available, wifi_on) = read_wifi_state();
                let mut combined: Vec<CastDevice> = aep_map.values().cloned().collect();
                combined.extend(bt_audio_devices());
                let snap = CastSnapshot {
                    wifi_available,
                    wifi_on,
                    scanning: true,
                    devices: merge_devices(combined),
                };
                if last_sent.as_ref() != Some(&snap) {
                    on_change(&snap);
                    last_sent = Some(snap);
                }
            };

            publish(&aep_map);

            let mut quit = false;
            while !quit {
                let first = match rx.recv_timeout(BT_REFRESH) {
                    Ok(msg) => msg,
                    Err(RecvTimeoutError::Timeout) => {
                        publish(&aep_map);
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                };
                let mut rescan = false;
                match first {
                    Msg::Quit => break,
                    Msg::Added(dev) => {
                        aep_map.insert(dev.id.clone(), dev);
                    }
                    Msg::Removed(id) => {
                        aep_map.remove(&id);
                    }
                    Msg::Rescan => rescan = true,
                }
                loop {
                    match rx.recv_timeout(BURST) {
                        Ok(Msg::Quit) => {
                            quit = true;
                            break;
                        }
                        Ok(Msg::Added(dev)) => {
                            aep_map.insert(dev.id.clone(), dev);
                        }
                        Ok(Msg::Removed(id)) => {
                            aep_map.remove(&id);
                        }
                        Ok(Msg::Rescan) => rescan = true,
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
                if rescan {
                    stop_watchers(&mut watchers);
                    aep_map.clear();
                    watchers = start_watchers(&wake);
                }
                publish(&aep_map);
            }

            stop_watchers(&mut watchers);
        });
        if let Err(e) = spawned {
            log::warn!("cast: scanner thread did not start: {e}");
        }
        Discovery { tx: Some(tx) }
    }

    /// Restarts all active watchers to discover newly turned-on displays or after toggling Wi-Fi on.
    pub fn rescan(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Rescan);
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Msg::Quit);
        }
    }
}

fn start_watchers(tx: &Sender<Msg>) -> Vec<(DeviceWatcher, i64, i64, i64)> {
    let sources = [
        (protocol_selector(AEP_WIFI_DIRECT), CastKind::WirelessDisplay),
        (protocol_selector(AEP_UPNP), CastKind::NetworkMedia),
    ];
    let mut out = Vec::new();
    for (sel, kind) in sources {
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
                && let Some(dev) = device_from_aep(info, kind)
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
                && let Some(dev) = device_from_aep(&info, kind)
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

fn stop_watchers(watchers: &mut Vec<(DeviceWatcher, i64, i64, i64)>) {
    for (w, a, u, r) in watchers.drain(..) {
        let _ = w.Stop();
        let _ = w.RemoveAdded(a);
        let _ = w.RemoveUpdated(u);
        let _ = w.RemoveRemoved(r);
    }
}

/// Connects or disconnects `device` (blocking; call off the UI thread).
///
/// * `WirelessAudio` connects/disconnects Bluetooth A2DP/HFP audio natively via `btaudio`.
/// * `WirelessDisplay` / `NetworkMedia` pairs the WinRT Association Endpoint natively if unpaired,
///   then returns [`ConnectOutcome::PairedHandOff`] / [`ConnectOutcome::NeedsWindowsBroker`] so
///   the flyout can open the OS Miracast session broker when encrypted desktop projection requires it.
pub fn toggle_device(device: &CastDevice) -> ConnectOutcome {
    crate::sysstatus::init_mta();
    match device.kind {
        CastKind::WirelessAudio => {
            let Some(addr) = device.address.as_deref() else {
                return ConnectOutcome::Failed;
            };
            let want = !device.connected;
            match btaudio::set_connected(addr, want) {
                Ok(_) => {
                    if want {
                        ConnectOutcome::Connected
                    } else {
                        ConnectOutcome::Disconnected
                    }
                }
                Err(e) => {
                    log::warn!("cast: bluetooth audio toggle failed: {e}");
                    ConnectOutcome::Failed
                }
            }
        }
        CastKind::WirelessDisplay | CastKind::NetworkMedia => {
            if !device.paired && device.can_pair {
                match btpair::pair_device(&device.id) {
                    PairOutcome::Paired | PairOutcome::AlreadyPaired => ConnectOutcome::PairedHandOff,
                    PairOutcome::NeedsPin => ConnectOutcome::NeedsWindowsBroker,
                    PairOutcome::Failed => ConnectOutcome::NeedsWindowsBroker,
                }
            } else {
                ConnectOutcome::NeedsWindowsBroker
            }
        }
    }
}

/// Turns the Wi-Fi radio on (used by the Cast flyout's 1-click Wi-Fi banner when Miracast needs Wi-Fi).
pub fn enable_wifi() {
    radio::set(RadioKind::WiFi, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str, kind: CastKind, connected: bool) -> CastDevice {
        CastDevice {
            id: id.into(),
            name: name.into(),
            kind,
            connected,
            paired: true,
            can_pair: true,
            address: None,
            music: false,
            voice: false,
            battery: None,
        }
    }

    #[test]
    fn upnp_filter_keeps_displays_and_receivers_and_drops_routers_and_printers() {
        assert!(is_upnp_cast_target("Living Room Samsung TV", None));
        assert!(is_upnp_cast_target("Sony BRAVIA 4K", None));
        assert!(is_upnp_cast_target("Roku Ultra", None));
        assert!(is_upnp_cast_target("Custom Box", Some("Display.Monitor")));
        assert!(is_upnp_cast_target("Denon AVR", Some("Multimedia.DMR")));
        assert!(!is_upnp_cast_target("ASUS RT-AX86U Router", None));
        assert!(!is_upnp_cast_target("HP LaserJet Pro", None));
        assert!(!is_upnp_cast_target("Living Room TV", Some("Network.Router")));
        assert!(!is_upnp_cast_target("Plex Media Server", Some("Multimedia.DMS")));
    }

    #[test]
    fn merge_devices_sorts_connected_first_then_by_kind_and_deduplicates() {
        let list = merge_devices(vec![
            dev("bt-1", "Sony WH-1000XM5", CastKind::WirelessAudio, false),
            dev("dlna-1", "Bedroom TV", CastKind::NetworkMedia, false),
            dev("wfd-1", "Living Room TV", CastKind::WirelessDisplay, false),
            dev("wfd-dup", "living room tv", CastKind::WirelessDisplay, true),
            dev("bt-2", "AirPods Pro", CastKind::WirelessAudio, true),
            dev("blank", "   ", CastKind::WirelessDisplay, false),
        ]);
        let summary: Vec<(&str, CastKind, bool)> =
            list.iter().map(|d| (d.name.as_str(), d.kind, d.connected)).collect();
        assert_eq!(
            summary,
            [
                ("Living Room TV", CastKind::WirelessDisplay, true),
                ("AirPods Pro", CastKind::WirelessAudio, true),
                ("Bedroom TV", CastKind::NetworkMedia, false),
                ("Sony WH-1000XM5", CastKind::WirelessAudio, false),
            ]
        );
    }

    #[test]
    #[ignore = "scans real nearby Cast/Miracast/DLNA/Bluetooth audio devices for 3 seconds; run by hand"]
    fn live_probe_cast_devices() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(CastSnapshot::default()));
        let s = seen.clone();
        let _scan = Discovery::start(move |snap| {
            if let Ok(mut g) = s.lock() {
                *g = snap.clone();
            }
        });
        std::thread::sleep(Duration::from_secs(3));
        let snap = seen.lock().unwrap().clone();
        println!(
            "wifi_available={} wifi_on={} devices={}",
            snap.wifi_available,
            snap.wifi_on,
            snap.devices.len()
        );
        for d in &snap.devices {
            println!("  {:?} name={:?} connected={} paired={} can_pair={}", d.kind, d.name, d.connected, d.paired, d.can_pair);
        }
    }
}
