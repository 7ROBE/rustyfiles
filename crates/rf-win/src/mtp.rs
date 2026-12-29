//! Explorer-free Windows Portable Devices (WPD / MTP / PTP) engine (`rf-win::mtp`).
//!
//! Talks directly to `IPortableDeviceManager` / `IPortableDevice` / `IPortableDeviceContent` /
//! `IPortableDeviceResources` so phones (Android, iPhone), tablets, and cameras can be listed,
//! read, copied to/from disk, created (new folder), and deleted even when `explorer.exe` is not
//! running or when the shell's MTP namespace fails with `0x80070057`.
//!
//! Parsing-name format (compatible with `Location::Shell`):
//! - Device root:  `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\<pnp_device_id>` (or `wpd://<pnp_device_id>`)
//! - Child object: `wpd://<pnp_device_id>/<object_id>`
//!
//! Everything here blocks on USB / MTP I/O — call from a worker thread, never the UI thread.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
};
use windows::Win32::Devices::PortableDevices::{
    IEnumPortableDeviceObjectIDs, IPortableDevice, IPortableDeviceContent,
    IPortableDeviceKeyCollection, IPortableDeviceManager, IPortableDevicePropVariantCollection,
    IPortableDeviceProperties, IPortableDeviceResources, IPortableDeviceValues,
    PORTABLE_DEVICE_DELETE_WITH_RECURSION, PortableDevice, PortableDeviceKeyCollection,
    PortableDeviceManager, PortableDevicePropVariantCollection, PortableDeviceValues,
    WPD_CLIENT_MAJOR_VERSION, WPD_CLIENT_MINOR_VERSION, WPD_CLIENT_NAME, WPD_CLIENT_REVISION,
    WPD_CONTENT_TYPE_FOLDER, WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT, WPD_CONTENT_TYPE_GENERIC_FILE,
    WPD_DEVICE_OBJECT_ID, WPD_OBJECT_CONTENT_TYPE, WPD_OBJECT_DATE_CREATED,
    WPD_OBJECT_DATE_MODIFIED, WPD_OBJECT_NAME, WPD_OBJECT_ORIGINAL_FILE_NAME, WPD_OBJECT_PARENT_ID,
    WPD_OBJECT_SIZE, WPD_RESOURCE_DEFAULT,
};
use windows::Win32::Foundation::S_OK;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IStream, STGM_READ,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::shell::ensure_com;
use crate::shellfolder::{Place, ShellChild, THIS_PC};
use crate::wide::wide;

/// Scheme prefix used for direct WPD object addresses inside `Location::Shell`.
pub const WPD_SCHEME: &str = "wpd://";

/// Separator between a PnP device ID and its WPD object ID inside a `wpd://` URI.
/// PnP device IDs contain `#` and `\` (e.g. `\\?\usb#vid_18d1&pid_4ee1#...#{...}`), never `|obj|`.
const OBJ_SEP: &str = "|obj|";

/// Builds a direct WPD parsing address for `(pnp_id, object_id)`.
pub fn make_uri(pnp_id: &str, object_id: &str) -> String {
    if object_id.is_empty() || object_id.eq_ignore_ascii_case("DEVICE") {
        format!("{WPD_SCHEME}{pnp_id}")
    } else {
        format!("{WPD_SCHEME}{pnp_id}{OBJ_SEP}{object_id}")
    }
}

/// Parses a `wpd://...` address or an Explorer `This PC\\\?\usb#...` MTP device root into
/// `(pnp_device_id, object_id)`.
pub fn parse_uri(parsing: &str) -> Option<(String, String)> {
    let s = parsing.trim();
    if let Some(rest) = s.strip_prefix(WPD_SCHEME) {
        if rest.is_empty() {
            return None;
        }
        return match rest.split_once(OBJ_SEP) {
            Some((dev, obj)) if !dev.is_empty() => Some((dev.to_string(), if obj.is_empty() { "DEVICE".to_string() } else { obj.to_string() })),
            None => Some((rest.to_string(), "DEVICE".to_string())),
            _ => None,
        };
    }
    // Also recognize Explorer's `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#...` device root
    // so navigating to a phone discovered under This PC can seamlessly fall back to direct WPD.
    let head = s.get(..THIS_PC.len())?;
    if !head.eq_ignore_ascii_case(THIS_PC) {
        return None;
    }
    let rest = s[THIS_PC.len()..].strip_prefix('\\')?;
    if !rest.starts_with(r"\\?\") {
        return None;
    }
    // Only the device root (no child segment after the `{GUID}` suffix of the PnP ID)
    let after_prefix = &rest[4..];
    if after_prefix.contains('\\') {
        return None;
    }
    Some((rest.to_string(), "DEVICE".to_string()))
}

pub fn is_wpd_uri(s: &str) -> bool {
    s.trim().starts_with(WPD_SCHEME)
}

/// True when a WPD device ID or shell parsing name belongs to Windows' `WpdBusEnum`
/// File System Volume Driver (`SWD\WPDBUSENUM`). Windows wraps ordinary USB flash drives,
/// SD card readers, and disk partitions as virtual WPD devices under `swd#wpdbusenum#`;
/// those belong under Drives when mounted (not under portable MTP/PTP Devices) and often
/// remain as stale entries that fail `IPortableDevice::Open` with `0x80070002` when unplugged.
pub(crate) fn is_mass_storage_wpd(id_or_parsing: &str) -> bool {
    let lower = id_or_parsing.to_ascii_lowercase();
    lower.contains("swd#wpdbusenum#") || lower.contains(r"swd\wpdbusenum\")
}

/// Extracts the PnP device instance ID from a WPD device interface path:
/// `\\?\usb#vid_05ac&pid_12a8&mi_00#6&a243ee8&2&0000#{6ac27878-...}`
/// -> `usb\vid_05ac&pid_12a8&mi_00\6&a243ee8&2&0000`.
pub(crate) fn pnp_interface_to_instance_id(pnp_id: &str) -> Option<String> {
    let rest = pnp_id.trim().strip_prefix(r"\\?\")?;
    // Strip the trailing `#{GUID}` device interface class suffix if present.
    let without_iface = match rest.rsplit_once("#{") {
        Some((prefix, suffix)) if suffix.ends_with('}') && !prefix.is_empty() => prefix,
        _ => rest,
    };
    if !without_iface.contains('#') {
        return None;
    }
    Some(without_iface.replace('#', r"\"))
}

/// Checks whether a PnP WPD device interface is currently physically present on the system
/// without opening an MTP session (`CM_Locate_DevNodeW` with `CM_LOCATE_DEVNODE_NORMAL`).
fn is_device_present(pnp_id: &str) -> bool {
    let Some(instance_id) = pnp_interface_to_instance_id(pnp_id) else {
        // Non-PnP-interface IDs (e.g. network/UPnP `uuid:...` WPD devices) pass through.
        return true;
    };
    let mut w_inst = wide(&instance_id);
    let mut devinst = 0u32;
    let cr = unsafe { CM_Locate_DevNodeW(&mut devinst, PWSTR(w_inst.as_mut_ptr()), CM_LOCATE_DEVNODE_NORMAL) };
    cr == CR_SUCCESS
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MtpDevice {
    pub pnp_id: String,
    pub name: String,
    pub manufacturer: String,
    pub description: String,
}

fn read_wpd_string<F>(mut f: F) -> Option<String>
where
    F: FnMut(PWSTR, *mut u32) -> windows::core::Result<()>,
{
    let mut len = 0u32;
    if f(PWSTR::null(), &mut len).is_err() || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    if f(PWSTR(buf.as_mut_ptr()), &mut len).is_err() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn take_pwstr(p: PWSTR) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let s = unsafe { p.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s.filter(|v| !v.is_empty())
}

fn client_info() -> anyhow::Result<IPortableDeviceValues> {
    let info: IPortableDeviceValues = unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)? };
    unsafe {
        let _ = info.SetStringValue(&WPD_CLIENT_NAME, w!("rustyfiles"));
        let _ = info.SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1);
        let _ = info.SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 3);
        let _ = info.SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0);
    }
    Ok(info)
}

fn open_device(pnp_id: &str) -> anyhow::Result<IPortableDevice> {
    ensure_com();
    let dev: IPortableDevice = unsafe { CoCreateInstance(&PortableDevice, None, CLSCTX_INPROC_SERVER) }
        .context("CoCreateInstance(PortableDevice)")?;
    let info = client_info()?;
    let w_id = wide(pnp_id);
    if let Err(e) = unsafe { dev.Open(PCWSTR(w_id.as_ptr()), &info) } {
        let code = e.code().0 as u32;
        log::warn!("wpd: IPortableDevice::Open({pnp_id}) failed: {e}");
        // 0x80070002 (ERROR_FILE_NOT_FOUND), 0x8007001F (ERROR_GEN_FAILURE), 0x80070490 (ERROR_NOT_FOUND)
        if matches!(code, 0x80070002 | 0x8007001F | 0x80070490) {
            anyhow::bail!("This device is no longer connected or ready.");
        }
        return Err(e).with_context(|| format!("IPortableDevice::Open({pnp_id})"));
    }
    Ok(dev)
}

/// Lists all currently connected Windows Portable Devices (MTP/PTP phones, cameras, tablets)
/// directly via `IPortableDeviceManager` with zero Explorer dependency.
pub fn enumerate_devices() -> Vec<MtpDevice> {
    ensure_com();
    let Ok(mgr): windows::core::Result<IPortableDeviceManager> =
        (unsafe { CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER) })
    else {
        return Vec::new();
    };
    // Refresh Windows' cached WPD list so unplugged devices do not linger across polls.
    let _ = unsafe { mgr.RefreshDeviceList() };
    let mut count = 0u32;
    if unsafe { mgr.GetDevices(std::ptr::null_mut(), &mut count) }.is_err() || count == 0 {
        return Vec::new();
    }
    let mut raw_ids = vec![PWSTR::null(); count as usize];
    if unsafe { mgr.GetDevices(raw_ids.as_mut_ptr(), &mut count) }.is_err() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(count as usize);
    for pw in raw_ids.into_iter().take(count as usize) {
        let Some(pnp_id) = take_pwstr(pw) else { continue };
        // Skip WPD mass-storage volume shims (USB flash drives / SD readers live under Drives, not Devices)
        // and disconnected ghost PnP entries that would fail Open() with 0x80070002.
        if is_mass_storage_wpd(&pnp_id) || !is_device_present(&pnp_id) {
            continue;
        }
        let w_id = wide(&pnp_id);
        let friendly = read_wpd_string(|buf, len| unsafe { mgr.GetDeviceFriendlyName(PCWSTR(w_id.as_ptr()), buf, len) });
        let description = read_wpd_string(|buf, len| unsafe { mgr.GetDeviceDescription(PCWSTR(w_id.as_ptr()), buf, len) }).unwrap_or_default();
        let manufacturer = read_wpd_string(|buf, len| unsafe { mgr.GetDeviceManufacturer(PCWSTR(w_id.as_ptr()), buf, len) }).unwrap_or_default();
        let name = friendly
            .or_else(|| (!description.is_empty()).then(|| description.clone()))
            .unwrap_or_else(|| "Portable Device".to_string());
        out.push(MtpDevice { pnp_id, name, manufacturer, description });
    }
    out
}

/// Returns connected MTP devices as `ShellChild` items ready for the sidebar or This PC.
pub fn devices_as_shell_children() -> Vec<ShellChild> {
    enumerate_devices()
        .into_iter()
        .map(|d| ShellChild {
            name: d.name,
            parsing: make_uri(&d.pnp_id, "DEVICE"),
            is_folder: true,
            fs_path: None,
            size: None,
            modified_ms: None,
            created_ms: None,
        })
        .collect()
}

fn object_props(props: &IPortableDeviceProperties, keys: &IPortableDeviceKeyCollection, obj_id: &str) -> Option<(String, bool, Option<u64>, Option<i64>, Option<i64>)> {
    let w_obj = wide(obj_id);
    let vals = unsafe { props.GetValues(PCWSTR(w_obj.as_ptr()), keys) }.ok()?;
    let orig = unsafe { vals.GetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME) }.ok().and_then(take_pwstr);
    let display = unsafe { vals.GetStringValue(&WPD_OBJECT_NAME) }.ok().and_then(take_pwstr);
    let name = orig.or(display).unwrap_or_else(|| obj_id.to_string());
    let content_type = unsafe { vals.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE) }.ok();
    let is_folder = content_type.is_some_and(|g| g == WPD_CONTENT_TYPE_FOLDER || g == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT);
    let size = if is_folder {
        None
    } else {
        unsafe { vals.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE) }.ok()
    };
    // WPD dates may be VT_DATE or string; read as optional timestamps safely without failing
    let modified_ms = unsafe { vals.GetStringValue(&WPD_OBJECT_DATE_MODIFIED) }.ok().and_then(take_pwstr).and_then(|s| parse_wpd_date_ms(&s));
    let created_ms = unsafe { vals.GetStringValue(&WPD_OBJECT_DATE_CREATED) }.ok().and_then(take_pwstr).and_then(|s| parse_wpd_date_ms(&s));
    Some((name, is_folder, size, modified_ms, created_ms))
}

/// Parses common WPD / MTP ISO-like timestamps (`YYYY/MM/DD:HH:MM:SS.fff` or `YYYYMMDDTHHMMSS`) into Unix ms.
pub fn parse_wpd_date_ms(s: &str) -> Option<i64> {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() < 14 {
        return None;
    }
    let y: i32 = digits[0..4].parse().ok()?;
    let mo: u32 = digits[4..6].parse().ok()?;
    let d: u32 = digits[6..8].parse().ok()?;
    let h: u32 = digits[8..10].parse().ok()?;
    let mi: u32 = digits[10..12].parse().ok()?;
    let sec: u32 = digits[12..14].parse().ok()?;
    let nd = chrono::NaiveDate::from_ymd_opt(y, mo, d)?;
    let nt = chrono::NaiveTime::from_hms_opt(h, mi, sec)?;
    Some(nd.and_time(nt).and_utc().timestamp_millis())
}

fn build_list_keys() -> anyhow::Result<IPortableDeviceKeyCollection> {
    let keys: IPortableDeviceKeyCollection =
        unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)? };
    unsafe {
        let _ = keys.Add(&WPD_OBJECT_NAME);
        let _ = keys.Add(&WPD_OBJECT_ORIGINAL_FILE_NAME);
        let _ = keys.Add(&WPD_OBJECT_CONTENT_TYPE);
        let _ = keys.Add(&WPD_OBJECT_SIZE);
        let _ = keys.Add(&WPD_OBJECT_DATE_MODIFIED);
        let _ = keys.Add(&WPD_OBJECT_DATE_CREATED);
    }
    Ok(keys)
}

/// Lists the children of a WPD device or folder directly via `IPortableDeviceContent::EnumObjects`.
pub fn list_uri(
    parsing: &str,
    cancel: &dyn Fn() -> bool,
    on_batch: &mut dyn FnMut(Vec<ShellChild>),
) -> anyhow::Result<usize> {
    let (pnp_id, obj_id) = parse_uri(parsing).context("not a WPD URI")?;
    let dev = open_device(&pnp_id)?;
    let content: IPortableDeviceContent = unsafe { dev.Content()? };
    let props: IPortableDeviceProperties = unsafe { content.Properties()? };
    let keys = build_list_keys()?;

    let parent_w = if obj_id.eq_ignore_ascii_case("DEVICE") {
        None
    } else {
        Some(wide(&obj_id))
    };
    let parent_pcwstr = match &parent_w {
        Some(w) => PCWSTR(w.as_ptr()),
        None => WPD_DEVICE_OBJECT_ID,
    };
    let en: IEnumPortableDeviceObjectIDs = unsafe { content.EnumObjects(0, parent_pcwstr, None)? };

    let mut total = 0usize;
    loop {
        if cancel() {
            break;
        }
        let mut raw_ids = [PWSTR::null(); 32];
        let mut fetched = 0u32;
        let hr = unsafe { en.Next(&mut raw_ids, &mut fetched) };
        if fetched == 0 {
            break;
        }
        let mut batch = Vec::with_capacity(fetched as usize);
        for pw in raw_ids.into_iter().take(fetched as usize) {
            let Some(child_id) = take_pwstr(pw) else { continue };
            if let Some((name, is_folder, size, modified_ms, created_ms)) = object_props(&props, &keys, &child_id) {
                batch.push(ShellChild {
                    name,
                    parsing: make_uri(&pnp_id, &child_id),
                    is_folder,
                    fs_path: None,
                    size,
                    modified_ms,
                    created_ms,
                });
            }
        }
        total += batch.len();
        if !batch.is_empty() {
            on_batch(batch);
        }
        if hr != S_OK {
            break;
        }
    }
    Ok(total)
}

/// Resolves the friendly display name for a `wpd://` URI.
pub fn display_name(parsing: &str) -> Option<String> {
    let (pnp_id, obj_id) = parse_uri(parsing)?;
    if obj_id.eq_ignore_ascii_case("DEVICE") {
        return enumerate_devices()
            .into_iter()
            .find(|d| d.pnp_id.eq_ignore_ascii_case(&pnp_id))
            .map(|d| d.name);
    }
    let dev = open_device(&pnp_id).ok()?;
    let content = unsafe { dev.Content().ok()? };
    let props = unsafe { content.Properties().ok()? };
    let keys = build_list_keys().ok()?;
    object_props(&props, &keys, &obj_id).map(|(name, ..)| name)
}

/// Returns the parent `Place` of a `wpd://` URI (`This PC` when at device root).
pub fn parent(parsing: &str) -> Option<Place> {
    let (pnp_id, obj_id) = parse_uri(parsing)?;
    if obj_id.eq_ignore_ascii_case("DEVICE") {
        return Some(Place { parsing: THIS_PC.to_string(), name: "This PC".to_string(), fs_path: None });
    }
    let dev = open_device(&pnp_id).ok()?;
    let content = unsafe { dev.Content().ok()? };
    let props = unsafe { content.Properties().ok()? };
    let keys: IPortableDeviceKeyCollection =
        unsafe { CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER).ok()? };
    unsafe {
        let _ = keys.Add(&WPD_OBJECT_PARENT_ID);
    }
    let w_obj = wide(&obj_id);
    let vals = unsafe { props.GetValues(PCWSTR(w_obj.as_ptr()), &keys).ok()? };
    let parent_id = unsafe { vals.GetStringValue(&WPD_OBJECT_PARENT_ID).ok() }
        .and_then(take_pwstr)
        .unwrap_or_else(|| "DEVICE".to_string());
    let parent_uri = make_uri(&pnp_id, &parent_id);
    let name = display_name(&parent_uri).unwrap_or_else(|| parent_id.clone());
    Some(Place { parsing: parent_uri, name, fs_path: None })
}

/// Copies a WPD file object directly off a phone/camera into `dest_dir` via `IPortableDeviceResources::GetStream`
/// with zero Explorer / `IFileOperation` involvement.
pub fn copy_from_device(parsing: &str, dest_dir: &Path) -> anyhow::Result<PathBuf> {
    let (pnp_id, obj_id) = parse_uri(parsing).context("not a WPD URI")?;
    let dev = open_device(&pnp_id)?;
    let content = unsafe { dev.Content()? };
    let props = unsafe { content.Properties()? };
    let keys = build_list_keys()?;
    let (name, is_folder, ..) = object_props(&props, &keys, &obj_id).context("cannot read WPD object metadata")?;
    let safe_name = sanitize_filename(&name);
    if is_folder {
        let target_dir = dest_dir.join(&safe_name);
        std::fs::create_dir_all(&target_dir)?;
        let mut children = Vec::new();
        list_uri(parsing, &|| false, &mut |batch| children.extend(batch))?;
        for child in children {
            let _ = copy_from_device(&child.parsing, &target_dir)?;
        }
        return Ok(target_dir);
    }

    let resources: IPortableDeviceResources = unsafe { content.Transfer()? };
    let w_obj = wide(&obj_id);
    let mut optimal = 0u32;
    let mut stream: Option<IStream> = None;
    unsafe {
        resources.GetStream(
            PCWSTR(w_obj.as_ptr()),
            &WPD_RESOURCE_DEFAULT,
            STGM_READ.0,
            &mut optimal,
            &mut stream,
        )?;
    }
    let stream = stream.context("WPD GetStream returned null IStream")?;
    std::fs::create_dir_all(dest_dir)?;
    let out_path = dest_dir.join(&safe_name);
    let mut file = std::fs::File::create(&out_path)?;
    let chunk = (optimal as usize).clamp(64 * 1024, 1024 * 1024);
    let mut buf = vec![0u8; chunk];
    loop {
        let mut read = 0u32;
        let hr = unsafe { stream.Read(buf.as_mut_ptr() as *mut _, buf.len() as u32, Some(&mut read)) };
        if read > 0 {
            file.write_all(&buf[..read as usize])?;
        }
        if read == 0 || hr.is_err() {
            break;
        }
    }
    file.flush()?;
    Ok(out_path)
}

/// Copies a local disk file onto a WPD folder directly via `CreateObjectWithPropertiesAndData`.
pub fn copy_to_device(src_file: &Path, dest_folder_uri: &str) -> anyhow::Result<String> {
    let (pnp_id, parent_id) = parse_uri(dest_folder_uri).context("not a WPD destination URI")?;
    let file_name = src_file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .context("source file has no filename")?;
    let meta = std::fs::metadata(src_file)?;
    let dev = open_device(&pnp_id)?;
    let content = unsafe { dev.Content()? };

    let vals: IPortableDeviceValues =
        unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)? };
    let w_parent = wide(&parent_id);
    let w_name = wide(&file_name);
    unsafe {
        vals.SetStringValue(&WPD_OBJECT_PARENT_ID, PCWSTR(w_parent.as_ptr()))?;
        vals.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, meta.len())?;
        vals.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, PCWSTR(w_name.as_ptr()))?;
        vals.SetStringValue(&WPD_OBJECT_NAME, PCWSTR(w_name.as_ptr()))?;
        vals.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_GENERIC_FILE)?;
    }

    let mut stream: Option<IStream> = None;
    let mut optimal = 0u32;
    let mut cookie = PWSTR::null();
    unsafe {
        content.CreateObjectWithPropertiesAndData(&vals, &mut stream, &mut optimal, &mut cookie)?;
    }
    let _ = take_pwstr(cookie);
    let stream = stream.context("WPD CreateObjectWithPropertiesAndData returned null IStream")?;

    let mut file = std::fs::File::open(src_file)?;
    let chunk = (optimal as usize).clamp(64 * 1024, 1024 * 1024);
    let mut buf = vec![0u8; chunk];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let mut written = 0u32;
        unsafe { stream.Write(buf.as_ptr() as *const _, n as u32, Some(&mut written)).ok()? };
    }
    unsafe { stream.Commit(windows::Win32::System::Com::STGC_DEFAULT)? };
    Ok(file_name)
}

/// Creates a new folder directly on a WPD device via `CreateObjectWithPropertiesOnly`.
pub fn create_folder(dest_folder_uri: &str, name: &str) -> anyhow::Result<String> {
    let (pnp_id, parent_id) = parse_uri(dest_folder_uri).context("not a WPD URI")?;
    let dev = open_device(&pnp_id)?;
    let content = unsafe { dev.Content()? };
    let vals: IPortableDeviceValues =
        unsafe { CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)? };
    let w_parent = wide(&parent_id);
    let w_name = wide(name);
    unsafe {
        vals.SetStringValue(&WPD_OBJECT_PARENT_ID, PCWSTR(w_parent.as_ptr()))?;
        vals.SetStringValue(&WPD_OBJECT_NAME, PCWSTR(w_name.as_ptr()))?;
        vals.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER)?;
    }
    let mut new_id = PWSTR::null();
    unsafe { content.CreateObjectWithPropertiesOnly(&vals, &mut new_id)? };
    let id = take_pwstr(new_id).unwrap_or_default();
    Ok(make_uri(&pnp_id, &id))
}

/// Deletes one or more WPD objects directly via `IPortableDeviceContent::Delete` (recursive).
pub fn delete_objects(uris: &[String]) -> anyhow::Result<()> {
    let mut by_device: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for u in uris {
        if let Some((pnp, obj)) = parse_uri(u) {
            by_device.entry(pnp).or_default().push(obj);
        }
    }
    for (pnp_id, objs) in by_device {
        let dev = open_device(&pnp_id)?;
        let content = unsafe { dev.Content()? };
        let coll: IPortableDevicePropVariantCollection =
            unsafe { CoCreateInstance(&PortableDevicePropVariantCollection, None, CLSCTX_INPROC_SERVER)? };
        for obj in objs {
            let pv = PROPVARIANT::from(obj.as_str());
            unsafe { coll.Add(&pv)? };
        }
        unsafe { content.Delete(PORTABLE_DEVICE_DELETE_WITH_RECURSION.0 as u32, &coll, std::ptr::null_mut())? };
    }
    Ok(())
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() { "unnamed".to_string() } else { trimmed.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wpd_uri_round_trips_root_and_nested_objects() {
        let pnp = r"\\?\usb#vid_18d1&pid_4ee1#abc123#{6ac27878-a6fa-4155-ba85-f98f491d4f33}";
        let root = make_uri(pnp, "DEVICE");
        assert!(is_wpd_uri(&root));
        assert_eq!(parse_uri(&root), Some((pnp.to_string(), "DEVICE".to_string())));

        let child = make_uri(pnp, "o1002A");
        assert_eq!(parse_uri(&child), Some((pnp.to_string(), "o1002A".to_string())));

        // Explorer's This PC device parsing name also parses cleanly as a WPD device root
        let explorer_root = format!(r"{THIS_PC}\{pnp}");
        assert_eq!(parse_uri(&explorer_root), Some((pnp.to_string(), "DEVICE".to_string())));
        // Non-device paths return None
        assert_eq!(parse_uri(THIS_PC), None);
        assert_eq!(parse_uri(r"C:\Users\Test"), None);
    }

    #[test]
    fn wpd_date_parser_handles_iso_and_slash_formats() {
        let ms = parse_wpd_date_ms("2026/12/28:05:30:15.000").unwrap();
        let ms2 = parse_wpd_date_ms("20261228T053015").unwrap();
        assert_eq!(ms, ms2);
        assert!(ms > 1_700_000_000_000);
        assert_eq!(parse_wpd_date_ms("invalid"), None);
    }

    #[test]
    fn filename_sanitizer_replaces_illegal_windows_chars() {
        assert_eq!(sanitize_filename("IMG:01/02?.jpg"), "IMG_01_02_.jpg");
        assert_eq!(sanitize_filename("   "), "unnamed");
    }

    #[test]
    fn mass_storage_wpd_filter_skips_usb_disks_and_keeps_phones() {
        // USB flash drives and partitions exposed through WpdBusEnum belong under Drives, not portable Devices
        assert!(is_mass_storage_wpd(
            r"\\?\swd#wpdbusenum#_??_usbstor#disk&ven_&prod_usb_disk_2.0&rev_pmap#070a9595682b2d07&0#{53f56307-b6bf-11d0-94f2-00a0c91efb8b}#{6ac27878-a6fa-4155-ba85-f98f491d4f33}"
        ));
        assert!(is_mass_storage_wpd(
            r"\\?\SWD#WPDBUSENUM#{DE148DF2-673C-11F1-992A-90DE80519FE8}#0000000000100000#{6ac27878-a6fa-4155-ba85-f98f491d4f33}"
        ));
        assert!(is_mass_storage_wpd(
            r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\swd#wpdbusenum#_??_usbstor#disk&ven_test"
        ));
        // Real MTP/PTP phones and cameras stay visible
        assert!(!is_mass_storage_wpd(
            r"\\?\usb#vid_05ac&pid_12a8&mi_00#6&a243ee8&2&0000#{6ac27878-a6fa-4155-ba85-f98f491d4f33}"
        ));
        assert!(!is_mass_storage_wpd(
            r"\\?\usb#vid_18d1&pid_4ee1#abc123#{6ac27878-a6fa-4155-ba85-f98f491d4f33}"
        ));
    }

    #[test]
    fn pnp_interface_converts_to_device_instance_id() {
        assert_eq!(
            pnp_interface_to_instance_id(
                r"\\?\usb#vid_05ac&pid_12a8&mi_00#6&a243ee8&2&0000#{6ac27878-a6fa-4155-ba85-f98f491d4f33}"
            ),
            Some(r"usb\vid_05ac&pid_12a8&mi_00\6&a243ee8&2&0000".to_string())
        );
        assert_eq!(pnp_interface_to_instance_id("uuid:1234-5678"), None);
    }

    #[test]
    fn enumerate_devices_excludes_wpdbusenum_mass_storage() {
        for dev in enumerate_devices() {
            assert!(!is_mass_storage_wpd(&dev.pnp_id), "leaked mass-storage WPD: {}", dev.pnp_id);
        }
    }
}
