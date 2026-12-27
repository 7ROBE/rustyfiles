//! Pure-Rust Win32 resource icon enumerator (`PrivateExtractIconsW`) for RustyFiles' native
//! HyperGlass Icon Picker (replacing Windows' legacy `PickIconDlg`). Blocking — call off the UI thread.

use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON, PrivateExtractIconsW};

use crate::thumbs::Bgra;

fn wide_max_path(s: &str) -> Option<[u16; 260]> {
    let mut buf = [0u16; 260];
    let mut i = 0usize;
    for u in s.encode_utf16() {
        if i >= 259 {
            return None;
        }
        buf[i] = u;
        i += 1;
    }
    Some(buf)
}

/// Standard Windows icon library presets shown as quick pills in the Icon Picker.
pub const PRESETS: [(&str, &str); 4] = [
    ("shell32.dll", r"%SystemRoot%\System32\shell32.dll"),
    ("imageres.dll", r"%SystemRoot%\System32\imageres.dll"),
    ("ddores.dll", r"%SystemRoot%\System32\ddores.dll"),
    ("moricons.dll", r"%SystemRoot%\System32\moricons.dll"),
];

/// Resolves `%SystemRoot%` / environment variables in an icon resource path.
pub fn resolve_source(path: &str) -> String {
    let trimmed = path.trim().trim_matches('"');
    if trimmed.is_empty() {
        return crate::localized::expand_env(PRESETS[0].1);
    }
    crate::localized::expand_env(trimmed)
}

/// Total number of icon groups embedded in `file` (`.dll`, `.exe`, or `.ico`).
pub fn icon_count(file: &str) -> usize {
    let expanded = resolve_source(file);
    let Some(w) = wide_max_path(&expanded) else { return 0 };
    let n = unsafe { PrivateExtractIconsW(&w, 0, 0, 0, None, None, 0) };
    if n == u32::MAX { 0 } else { n as usize }
}

/// Extracts up to `count` icons starting at `start` from `file` at `px x px` straight BGRA pixels.
/// Destroys all temporary `HICON` handles before returning so zero GDI objects leak.
pub fn extract_range(file: &str, start: usize, count: usize, px: u32) -> Vec<(usize, Bgra)> {
    if count == 0 || px == 0 {
        return Vec::new();
    }
    let expanded = resolve_source(file);
    let Some(w) = wide_max_path(&expanded) else { return Vec::new() };
    let mut icons = vec![HICON::default(); count];
    let got = unsafe { PrivateExtractIconsW(&w, start as i32, px as i32, px as i32, Some(&mut icons), None, 0) };
    if got == 0 || got == u32::MAX {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(got as usize);
    for (offset, icon) in icons.into_iter().take(got as usize).enumerate() {
        if icon.is_invalid() {
            continue;
        }
        if let Some(bgra) = crate::dock::icons::hicon_to_bgra(icon) {
            out.push((start + offset, bgra));
        }
        unsafe {
            let _ = DestroyIcon(icon);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerates_and_extracts_icons_from_shell32() {
        let total = icon_count(r"%SystemRoot%\System32\shell32.dll");
        assert!(total > 50, "shell32.dll should have many icons, got {total}");
        let page = extract_range(r"%SystemRoot%\System32\shell32.dll", 0, 8, 32);
        assert_eq!(page.len(), 8);
        assert_eq!(page[0].0, 0);
        assert_eq!((page[0].1.width, page[0].1.height), (32, 32));
        assert_eq!(page[0].1.data.len(), 32 * 32 * 4);
    }

    #[test]
    fn missing_file_returns_zero_icons_without_error() {
        assert_eq!(icon_count(r"C:\definitely\not\an\icon\file.dll"), 0);
        assert!(extract_range(r"C:\definitely\not\an\icon\file.dll", 0, 8, 32).is_empty());
    }
}
