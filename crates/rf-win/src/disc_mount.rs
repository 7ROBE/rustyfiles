//! Native pure-Rust Windows virtual disc image mounting (`virtdisk.dll`) and optical ejection.
//!
//! Works 100% without `explorer.exe` and without any file-association shell verbs:
//! - Mounts `.iso` and `.img` disc images read-only with `ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME`
//!   (no UAC / administrator rights required on Windows 10 & 11).
//! - Mounts `.vhd` and `.vhdx` virtual disks (tries read-write first, falls back to read-only).
//! - Unmounts by image file path (`DetachVirtualDisk`) or by mounted virtual CD/DVD drive letter
//!   (`IOCTL_STORAGE_EJECT_MEDIA`).
//! - Uses `load_system_dll(w!("virtdisk.dll"))` dynamically so it works identically on x64 and ARM64
//!   with zero new Cargo dependencies.
//!
//! All Win32 calls here can block on storage I/O — call them off the UI thread.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
    GetLogicalDrives, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::core::{GUID, PCWSTR, s, w};

use crate::wide::wide;

// `virtdisk.h` constants
const VIRTUAL_STORAGE_TYPE_DEVICE_UNKNOWN: u32 = 0;
const VIRTUAL_STORAGE_TYPE_DEVICE_ISO: u32 = 1;
const VIRTUAL_STORAGE_TYPE_DEVICE_VHD: u32 = 2;
const VIRTUAL_STORAGE_TYPE_DEVICE_VHDX: u32 = 3;

const VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT: GUID = GUID::from_u128(0xEC984AEC_A0F9_47E9_901F_71415A66345B);

const VIRTUAL_DISK_ACCESS_ATTACH_RO: u32 = 0x0001_0000;
const VIRTUAL_DISK_ACCESS_ATTACH_RW: u32 = 0x0002_0000;
const VIRTUAL_DISK_ACCESS_DETACH: u32 = 0x0004_0000;
const VIRTUAL_DISK_ACCESS_GET_INFO: u32 = 0x0008_0000;

const OPEN_VIRTUAL_DISK_FLAG_NONE: u32 = 0;

const ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY: u32 = 0x0000_0001;
const ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME: u32 = 0x0000_0004;

const DETACH_VIRTUAL_DISK_FLAG_NONE: u32 = 0;

const GET_STORAGE_DEPENDENCY_FLAG_HOST_VOLUMES: u32 = 1;
const STORAGE_DEPENDENCY_INFO_VERSION_2: u32 = 2;

/// `CTL_CODE(IOCTL_STORAGE_BASE, 0x0202, METHOD_BUFFERED, FILE_READ_ACCESS)`
const IOCTL_STORAGE_EJECT_MEDIA: u32 = 0x002D_4808;
/// `CTL_CODE(IOCTL_STORAGE_BASE, 0x0420, METHOD_BUFFERED, FILE_ANY_ACCESS)`
const IOCTL_STORAGE_GET_DEVICE_NUMBER: u32 = 0x002D_1080;

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtualStorageType {
    device_id: u32,
    vendor_id: GUID,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StorageDependencyInfoType2 {
    dependency_type_flags: u32,
    provider_specific_flags: u32,
    virtual_storage_type: VirtualStorageType,
    ancestor_level: u32,
    dependency_device_name: *const u16,
    host_volume_name: *const u16,
    dependent_volume_name: *const u16,
    dependent_volume_relative_path: *const u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct StorageDependencyInfoV2Header {
    version: u32,
    number_entries: u32,
    entry0: StorageDependencyInfoType2,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct StorageDeviceNumber {
    device_type: u32,
    device_number: u32,
    partition_number: u32,
}

type OpenVirtualDiskFn = unsafe extern "system" fn(
    virtual_storage_type: *const VirtualStorageType,
    path: PCWSTR,
    virtual_disk_access_mask: u32,
    flags: u32,
    parameters: *const c_void,
    handle: *mut HANDLE,
) -> u32;

type AttachVirtualDiskFn = unsafe extern "system" fn(
    virtual_disk_handle: HANDLE,
    security_descriptor: *const c_void,
    flags: u32,
    provider_specific_flags: u32,
    parameters: *const c_void,
    overlapped: *mut c_void,
) -> u32;

type DetachVirtualDiskFn = unsafe extern "system" fn(
    virtual_disk_handle: HANDLE,
    flags: u32,
    provider_specific_flags: u32,
) -> u32;

type GetVirtualDiskPhysicalPathFn = unsafe extern "system" fn(
    virtual_disk_handle: HANDLE,
    disk_path_size_in_bytes: *mut u32,
    disk_path: *mut u16,
) -> u32;

type GetStorageDependencyInformationFn = unsafe extern "system" fn(
    object_handle: HANDLE,
    flags: u32,
    storage_dependency_info_size: u32,
    storage_dependency_info: *mut c_void,
    size_used: *mut u32,
) -> u32;

struct VirtDiskApi {
    open: OpenVirtualDiskFn,
    attach: AttachVirtualDiskFn,
    detach: DetachVirtualDiskFn,
    physical_path: GetVirtualDiskPhysicalPathFn,
    get_dependency_info: GetStorageDependencyInformationFn,
}

fn api() -> anyhow::Result<&'static VirtDiskApi> {
    static API: OnceLock<Result<VirtDiskApi, String>> = OnceLock::new();
    let res = API.get_or_init(|| unsafe {
        let dll = crate::load_system_dll(w!("virtdisk.dll"))
            .map_err(|e| format!("could not load System32\\virtdisk.dll: {e}"))?;
        let open = GetProcAddress(dll, s!("OpenVirtualDisk"))
            .ok_or_else(|| "virtdisk.dll missing OpenVirtualDisk".to_string())?;
        let attach = GetProcAddress(dll, s!("AttachVirtualDisk"))
            .ok_or_else(|| "virtdisk.dll missing AttachVirtualDisk".to_string())?;
        let detach = GetProcAddress(dll, s!("DetachVirtualDisk"))
            .ok_or_else(|| "virtdisk.dll missing DetachVirtualDisk".to_string())?;
        let physical_path = GetProcAddress(dll, s!("GetVirtualDiskPhysicalPath"))
            .ok_or_else(|| "virtdisk.dll missing GetVirtualDiskPhysicalPath".to_string())?;
        let get_dependency_info = GetProcAddress(dll, s!("GetStorageDependencyInformation"))
            .ok_or_else(|| "virtdisk.dll missing GetStorageDependencyInformation".to_string())?;
        Ok(VirtDiskApi {
            open: std::mem::transmute(open),
            attach: std::mem::transmute(attach),
            detach: std::mem::transmute(detach),
            physical_path: std::mem::transmute(physical_path),
            get_dependency_info: std::mem::transmute(get_dependency_info),
        })
    });
    res.as_ref().map_err(|e| anyhow::anyhow!("{e}"))
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Disc image extensions Windows' built-in virtual disk service can mount natively.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscImageKind {
    Iso,
    Img,
    Vhd,
    Vhdx,
}

/// Identifies a mountable disc image from its file name alone (O(1), zero disk I/O).
pub fn disc_image_kind_name(name: &str) -> Option<DiscImageKind> {
    let (_, ext) = name.rsplit_once('.')?;
    if ext.eq_ignore_ascii_case("iso") {
        Some(DiscImageKind::Iso)
    } else if ext.eq_ignore_ascii_case("img") {
        Some(DiscImageKind::Img)
    } else if ext.eq_ignore_ascii_case("vhd") {
        Some(DiscImageKind::Vhd)
    } else if ext.eq_ignore_ascii_case("vhdx") {
        Some(DiscImageKind::Vhdx)
    } else {
        None
    }
}

/// True when `name` ends in `.iso`, `.img`, `.vhd`, or `.vhdx` (O(1), zero disk I/O).
pub fn is_disc_image_name(name: &str) -> bool {
    disc_image_kind_name(name).is_some()
}

/// True when `path` has a mountable disc image extension (`.iso`, `.img`, `.vhd`, `.vhdx`).
pub fn is_disc_image(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_disc_image_name)
}

/// Returns the lowest newly appeared drive root (`F:\`, etc.) between two `GetLogicalDrives()` masks. Pure.
pub fn newly_mounted_drive_from_masks(before: u32, after: u32) -> Option<PathBuf> {
    let diff = after & !before;
    if diff == 0 {
        return None;
    }
    for i in 0..26u8 {
        if diff & (1u32 << i) != 0 {
            let letter = (b'A' + i) as char;
            return Some(PathBuf::from(format!("{letter}:\\")));
        }
    }
    None
}

/// Parses a Win32 physical device path such as `\\.\CDROM0` or `\\.\PHYSICALDRIVE3`
/// into `(is_cdrom, number)` so it can be matched against `IOCTL_STORAGE_GET_DEVICE_NUMBER`. Pure.
pub fn parse_physical_device_index(physical: &str) -> Option<(bool, u32)> {
    let trimmed = physical.trim_end_matches('\0').trim();
    let tail = trimmed
        .strip_prefix(r"\\.\")
        .or_else(|| trimmed.strip_prefix(r"\\?\"))
        .unwrap_or(trimmed);
    let upper = tail.to_ascii_uppercase();
    if let Some(num) = upper.strip_prefix("CDROM") {
        return num.parse::<u32>().ok().map(|n| (true, n));
    }
    if let Some(num) = upper.strip_prefix("PHYSICALDRIVE") {
        return num.parse::<u32>().ok().map(|n| (false, n));
    }
    None
}

fn storage_type_candidates(kind: DiscImageKind) -> &'static [VirtualStorageType] {
    const UNKNOWN: VirtualStorageType = VirtualStorageType {
        device_id: VIRTUAL_STORAGE_TYPE_DEVICE_UNKNOWN,
        vendor_id: GUID::zeroed(),
    };
    const ISO: VirtualStorageType = VirtualStorageType {
        device_id: VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
        vendor_id: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    };
    const VHD: VirtualStorageType = VirtualStorageType {
        device_id: VIRTUAL_STORAGE_TYPE_DEVICE_VHD,
        vendor_id: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    };
    const VHDX: VirtualStorageType = VirtualStorageType {
        device_id: VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
        vendor_id: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    };
    match kind {
        DiscImageKind::Iso => &[ISO, UNKNOWN],
        DiscImageKind::Img => &[ISO, UNKNOWN],
        DiscImageKind::Vhd => &[VHD, UNKNOWN],
        DiscImageKind::Vhdx => &[VHDX, UNKNOWN],
    }
}

fn win32_err(code: u32, action: &str) -> anyhow::Error {
    let io_err = std::io::Error::from_raw_os_error(code as i32);
    anyhow::anyhow!("{action} failed (error {code}): {io_err}")
}

fn open_virtual_disk(api: &VirtDiskApi, path: &Path, kind: DiscImageKind, access: u32) -> anyhow::Result<OwnedHandle> {
    let path_w = wide(path);
    let mut last_err = 0u32;
    for st in storage_type_candidates(kind) {
        let mut handle = HANDLE::default();
        let rc = unsafe {
            (api.open)(
                st as *const VirtualStorageType,
                PCWSTR(path_w.as_ptr()),
                access,
                OPEN_VIRTUAL_DISK_FLAG_NONE,
                std::ptr::null(),
                &mut handle,
            )
        };
        if rc == ERROR_SUCCESS.0 && !handle.is_invalid() && !handle.0.is_null() {
            return Ok(OwnedHandle(handle));
        }
        last_err = rc;
    }
    Err(win32_err(last_err, "OpenVirtualDisk"))
}

fn query_physical_path(api: &VirtDiskApi, handle: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 512];
    let mut bytes = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let rc = unsafe { (api.physical_path)(handle, &mut bytes, buf.as_mut_ptr()) };
    if rc != ERROR_SUCCESS.0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]);
    (!s.is_empty()).then_some(s)
}

fn volume_device_number(letter: char) -> Option<StorageDeviceNumber> {
    let dev = wide(&format!(r"\\.\{}:", letter.to_ascii_uppercase()));
    let h = unsafe {
        CreateFileW(
            PCWSTR(dev.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .ok()?;
    let h = OwnedHandle(h);
    let mut out = StorageDeviceNumber::default();
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h.0,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            None,
            0,
            Some((&mut out as *mut StorageDeviceNumber).cast::<c_void>()),
            std::mem::size_of::<StorageDeviceNumber>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .is_ok();
    ok.then_some(out)
}

/// Resolves a `GetVirtualDiskPhysicalPath` string (e.g. `\\.\CDROM0` or `\\.\PHYSICALDRIVE2`)
/// to its mounted drive root (`F:\`).
fn drive_for_physical_path(physical: &str) -> Option<PathBuf> {
    let (is_cdrom, dev_num) = parse_physical_device_index(physical)?;
    // FILE_DEVICE_CD_ROM = 0x02, FILE_DEVICE_DISK = 0x07
    let want_type = if is_cdrom { 0x02u32 } else { 0x07u32 };
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u8 {
        if mask & (1u32 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i) as char;
        if let Some(num) = volume_device_number(letter)
            && num.device_number == dev_num
            && (num.device_type == want_type || (is_cdrom && drive_type(letter) == 5))
        {
            return Some(PathBuf::from(format!("{letter}:\\")));
        }
    }
    None
}

fn drive_type(letter: char) -> u32 {
    let root = wide(&format!("{}:\\", letter.to_ascii_uppercase()));
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }
}

/// Mounts an `.iso`, `.img`, `.vhd`, or `.vhdx` image natively via `virtdisk.dll` without Explorer
/// and returns the mounted drive root (e.g. `Some("F:\\")`) when a drive letter is assigned.
///
/// If the image is already mounted, resolves and returns its existing drive letter.
/// Blocking: call off the UI thread.
pub fn mount_disc_image(path: &Path) -> anyhow::Result<Option<PathBuf>> {
    let Some(kind) = path.file_name().and_then(|n| n.to_str()).and_then(disc_image_kind_name) else {
        anyhow::bail!("Unsupported disc image type: {}", path.display());
    };
    anyhow::ensure!(path.is_file(), "Disc image file not found: {}", path.display());

    let api = api()?;
    let read_only = matches!(kind, DiscImageKind::Iso | DiscImageKind::Img);

    // Check if the image is already attached first; if so, return its existing drive letter immediately.
    let access = if read_only {
        VIRTUAL_DISK_ACCESS_ATTACH_RO | VIRTUAL_DISK_ACCESS_GET_INFO
    } else {
        VIRTUAL_DISK_ACCESS_ATTACH_RW | VIRTUAL_DISK_ACCESS_GET_INFO
    };
    let (handle, attach_ro) = match open_virtual_disk(api, path, kind, access) {
        Ok(h) => (h, read_only),
        Err(err) if !read_only => {
            // Fall back to read-only for read-only VHD/VHDX files or non-admin access.
            let h = open_virtual_disk(api, path, kind, VIRTUAL_DISK_ACCESS_ATTACH_RO | VIRTUAL_DISK_ACCESS_GET_INFO)
                .map_err(|_| err)?;
            (h, true)
        }
        Err(err) => return Err(err),
    };

    if let Some(phys) = query_physical_path(api, handle.0)
        && let Some(root) = drive_for_physical_path(&phys)
    {
        return Ok(Some(root));
    }

    let before_mask = unsafe { GetLogicalDrives() };
    let mut flags = ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME;
    if attach_ro {
        flags |= ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY;
    }

    let mut rc = unsafe {
        (api.attach)(
            handle.0,
            std::ptr::null(),
            flags,
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    // If RW attach failed on VHD/VHDX due to permissions/read-only media, retry read-only once.
    if rc != ERROR_SUCCESS.0 && !attach_ro {
        if let Ok(ro_handle) = open_virtual_disk(api, path, kind, VIRTUAL_DISK_ACCESS_ATTACH_RO | VIRTUAL_DISK_ACCESS_GET_INFO) {
            rc = unsafe {
                (api.attach)(
                    ro_handle.0,
                    std::ptr::null(),
                    ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME | ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY,
                    0,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                )
            };
            if rc == ERROR_SUCCESS.0 {
                return Ok(wait_for_mounted_drive(api, ro_handle.0, before_mask));
            }
        }
    }

    if rc != ERROR_SUCCESS.0 {
        // If another mount raced or Windows says already attached, still try to resolve the drive.
        if let Some(phys) = query_physical_path(api, handle.0)
            && let Some(root) = drive_for_physical_path(&phys)
        {
            return Ok(Some(root));
        }
        return Err(win32_err(rc, "AttachVirtualDisk"));
    }

    Ok(wait_for_mounted_drive(api, handle.0, before_mask))
}

fn wait_for_mounted_drive(api: &VirtDiskApi, handle: HANDLE, before_mask: u32) -> Option<PathBuf> {
    let deadline = Instant::now() + Duration::from_millis(2500);
    loop {
        let after_mask = unsafe { GetLogicalDrives() };
        if let Some(root) = newly_mounted_drive_from_masks(before_mask, after_mask) {
            return Some(root);
        }
        if let Some(phys) = query_physical_path(api, handle)
            && let Some(root) = drive_for_physical_path(&phys)
        {
            return Some(root);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(45));
    }
}

/// Unmounts/detaches a mounted `.iso`, `.img`, `.vhd`, or `.vhdx` image by its file path.
/// Blocking: call off the UI thread.
pub fn unmount_disc_image(path: &Path) -> anyhow::Result<()> {
    let Some(kind) = path.file_name().and_then(|n| n.to_str()).and_then(disc_image_kind_name) else {
        anyhow::bail!("Unsupported disc image type: {}", path.display());
    };
    let api = api()?;
    let handle = open_virtual_disk(api, path, kind, VIRTUAL_DISK_ACCESS_DETACH)?;
    let rc = unsafe { (api.detach)(handle.0, DETACH_VIRTUAL_DISK_FLAG_NONE, 0) };
    if rc != ERROR_SUCCESS.0 {
        return Err(win32_err(rc, "DetachVirtualDisk"));
    }
    Ok(())
}

unsafe fn wide_ptr_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    while len < 4096 && unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    if len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) }))
}

/// Joins a `HostVolumeName` (`\\?\Volume{GUID}\` or `\\?\Volume{GUID}`) and a
/// `DependentVolumeRelativePath` (`\Downloads\foo.iso`) into a valid Win32 backing file path. Pure.
pub fn combine_host_volume_path(host_volume: &str, relative_path: &str) -> Option<String> {
    let host = host_volume.trim().trim_end_matches('\\');
    let rel = relative_path.trim();
    if host.is_empty() || rel.is_empty() {
        return None;
    }
    if rel.starts_with('\\') {
        Some(format!("{host}{rel}"))
    } else {
        Some(format!("{host}\\{rel}"))
    }
}

/// Queries `GetStorageDependencyInformation(GET_STORAGE_DEPENDENCY_FLAG_HOST_VOLUMES, V2)` on a
/// mounted drive letter (`'F'`) and returns `(VirtualStorageType, backing_file_path)` when the
/// drive is backed by a Windows Virtual Disk (`.iso`, `.img`, `.vhd`, `.vhdx`).
fn virtual_backing_for_drive(api: &VirtDiskApi, letter: char) -> Option<(VirtualStorageType, String)> {
    let up = letter.to_ascii_uppercase();
    if !up.is_ascii_uppercase() {
        return None;
    }
    let dev = wide(&format!(r"\\.\{up}:"));
    let h = unsafe {
        CreateFileW(
            PCWSTR(dev.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .ok()?;
    let h = OwnedHandle(h);

    let mut raw = vec![0u64; 1024]; // 8 KiB, 8-byte aligned
    let mut used = 0u32;
    let ptr = raw.as_mut_ptr().cast::<c_void>();
    let size = (raw.len() * std::mem::size_of::<u64>()) as u32;
    unsafe {
        std::ptr::write(ptr.cast::<u32>(), STORAGE_DEPENDENCY_INFO_VERSION_2);
    }
    let rc = unsafe {
        (api.get_dependency_info)(
            h.0,
            GET_STORAGE_DEPENDENCY_FLAG_HOST_VOLUMES,
            size,
            ptr,
            &mut used,
        )
    };
    if rc != ERROR_SUCCESS.0 || (used as usize) < std::mem::size_of::<StorageDependencyInfoV2Header>() {
        return None;
    }
    let hdr = unsafe { std::ptr::read(ptr.cast::<StorageDependencyInfoV2Header>()) };
    if hdr.number_entries == 0 {
        return None;
    }
    let host_vol = unsafe { wide_ptr_to_string(hdr.entry0.host_volume_name) }?;
    let rel_path = unsafe { wide_ptr_to_string(hdr.entry0.dependent_volume_relative_path) }?;
    let full = combine_host_volume_path(&host_vol, &rel_path)?;
    Some((hdr.entry0.virtual_storage_type, full))
}

/// Returns `true` if `letter` is a currently attached Windows Virtual Disk (`.iso`/`.img`/`.vhd`/`.vhdx`).
pub fn is_virtual_disk_drive(letter: char) -> bool {
    api().ok().and_then(|a| virtual_backing_for_drive(a, letter)).is_some()
}

/// Detaches a mounted virtual disc/disk drive (`.iso`, `.img`, `.vhd`, `.vhdx`) by drive letter
/// via `GetStorageDependencyInformation` + `OpenVirtualDisk(DETACH)` + `DetachVirtualDisk`.
///
/// Unlike `IOCTL_STORAGE_EJECT_MEDIA` (which only unloads the disc media and leaves an empty
/// "DVD Drive (F:) — No media in drive" behind), `DetachVirtualDisk` cleanly removes the virtual
/// drive device and drive letter completely — matching Windows Explorer's Eject on mounted ISOs.
/// Returns `Ok(true)` if the drive was a virtual disk and was detached, `Ok(false)` if not a virtual disk.
pub fn detach_virtual_disk_drive(letter: char) -> anyhow::Result<bool> {
    let up = letter.to_ascii_uppercase();
    anyhow::ensure!(up.is_ascii_uppercase(), "Invalid drive letter: {letter}");
    let api = api()?;
    let Some((st, backing_path)) = virtual_backing_for_drive(api, up) else {
        return Ok(false);
    };
    let path_w = wide(&backing_path);
    let mut vh = HANDLE::default();
    let rc = unsafe {
        (api.open)(
            &st as *const VirtualStorageType,
            PCWSTR(path_w.as_ptr()),
            VIRTUAL_DISK_ACCESS_DETACH,
            OPEN_VIRTUAL_DISK_FLAG_NONE,
            std::ptr::null(),
            &mut vh,
        )
    };
    if rc != ERROR_SUCCESS.0 || vh.is_invalid() || vh.0.is_null() {
        return Err(win32_err(rc, "OpenVirtualDisk(DETACH)"));
    }
    let vh = OwnedHandle(vh);
    let drc = unsafe { (api.detach)(vh.0, DETACH_VIRTUAL_DISK_FLAG_NONE, 0) };
    if drc != ERROR_SUCCESS.0 {
        return Err(win32_err(drc, "DetachVirtualDisk"));
    }
    // Wait briefly for Windows PnP to remove the virtual drive letter from GetLogicalDrives()
    let bit = 1u32 << (up as u8 - b'A');
    let deadline = Instant::now() + Duration::from_millis(1500);
    while (unsafe { GetLogicalDrives() } & bit) != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(35));
    }
    Ok(true)
}

/// Ejects an optical or virtual mounted `.iso`/`.img` CD/DVD drive by drive letter (`'F'`).
/// For mounted virtual ISOs/IMGs, calls `DetachVirtualDisk` so the virtual DVD drive disappears
/// completely instead of staying behind as an empty "No media in drive" shell. For physical
/// CD/DVD drives, falls back to `IOCTL_STORAGE_EJECT_MEDIA`.
/// Blocking: call off the UI thread.
pub fn eject_optical_drive(letter: char) -> anyhow::Result<()> {
    let up = letter.to_ascii_uppercase();
    anyhow::ensure!(up.is_ascii_uppercase(), "Invalid drive letter: {letter}");
    if detach_virtual_disk_drive(up)? {
        return Ok(());
    }
    let dtype = drive_type(up);
    anyhow::ensure!(dtype == 5, "Drive {up}: is not an optical or mounted disc drive");

    let dev = wide(&format!(r"\\.\{up}:"));
    let h = unsafe {
        CreateFileW(
            PCWSTR(dev.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }
    .map_err(|e| anyhow::anyhow!("Could not open optical drive {up}: {e}"))?;
    let h = OwnedHandle(h);
    let mut returned = 0u32;
    unsafe {
        DeviceIoControl(
            h.0,
            IOCTL_STORAGE_EJECT_MEDIA,
            None,
            0,
            None,
            0,
            Some(&mut returned),
            None,
        )
    }
    .map_err(|e| anyhow::anyhow!("Could not eject optical drive {up}: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disc_image_names_match_case_insensitively() {
        assert_eq!(disc_image_kind_name("Windows11.ISO"), Some(DiscImageKind::Iso));
        assert_eq!(disc_image_kind_name("ubuntu.iso"), Some(DiscImageKind::Iso));
        assert_eq!(disc_image_kind_name("recovery.img"), Some(DiscImageKind::Img));
        assert_eq!(disc_image_kind_name("backup.VHD"), Some(DiscImageKind::Vhd));
        assert_eq!(disc_image_kind_name("vm.vhdx"), Some(DiscImageKind::Vhdx));
        assert_eq!(disc_image_kind_name("archive.zip"), None);
        assert_eq!(disc_image_kind_name("readme.txt"), None);
        assert_eq!(disc_image_kind_name("noext"), None);
        assert!(is_disc_image(Path::new(r"C:\Downloads\game.iso")));
        assert!(is_disc_image(Path::new(r"D:\Images\boot.IMG")));
        assert!(!is_disc_image(Path::new(r"C:\Downloads\archive.7z")));
    }

    #[test]
    fn newly_mounted_drive_from_masks_finds_new_letter() {
        // C (bit 2), D (bit 3) -> C, D, F (bit 5)
        let before = (1 << 2) | (1 << 3);
        let after = before | (1 << 5);
        assert_eq!(newly_mounted_drive_from_masks(before, after), Some(PathBuf::from(r"F:\")));
        assert_eq!(newly_mounted_drive_from_masks(before, before), None);
        // Removing a drive must not report a newly mounted one.
        assert_eq!(newly_mounted_drive_from_masks(after, before), None);
    }

    #[test]
    fn parse_physical_device_index_handles_cdrom_and_disk() {
        assert_eq!(parse_physical_device_index(r"\\.\CDROM0"), Some((true, 0)));
        assert_eq!(parse_physical_device_index(r"\\.\CdRom2"), Some((true, 2)));
        assert_eq!(parse_physical_device_index(r"\\.\PHYSICALDRIVE4"), Some((false, 4)));
        assert_eq!(parse_physical_device_index(r"C:\test.iso"), None);
    }

    #[test]
    fn virtdisk_dll_loads_and_exports_all_functions() {
        assert!(api().is_ok(), "System32\\virtdisk.dll must load and export Open/Attach/Detach/GetPhysicalPath");
    }

    #[test]
    fn reject_invalid_paths_and_non_optical_eject() {
        assert!(mount_disc_image(Path::new(r"C:\nonexistent\test.zip")).is_err());
        assert!(mount_disc_image(Path::new(r"C:\nonexistent\test.iso")).is_err());
        assert!(eject_optical_drive('C').is_err());
    }

    #[test]
    fn combine_host_volume_path_joins_volume_guid_and_relative_iso_path() {
        assert_eq!(
            combine_host_volume_path(r"\\?\Volume{1481952c-2283-4bc0-a6f6-6b74335b6108}\", r"\Downloads\ubuntu.iso"),
            Some(r"\\?\Volume{1481952c-2283-4bc0-a6f6-6b74335b6108}\Downloads\ubuntu.iso".to_string())
        );
        assert_eq!(
            combine_host_volume_path(r"\\?\Volume{abc}", r"Images\disc.img"),
            Some(r"\\?\Volume{abc}\Images\disc.img".to_string())
        );
        assert_eq!(combine_host_volume_path("", r"\a.iso"), None);
    }
}
