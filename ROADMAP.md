# 7ROBE/rustyfiles — Master Plan to 100% Pure-Rust Windows Shell & Explorer Replacement

This fork started from upstream `gelenmedya/rustyfiles` (`54183c4d4`) and is maintained independently on `7ROBE/rustyfiles` (`main`). Auto-updates (`crates/rf-app/src/installer.rs`) point to `7ROBE/rustyfiles` so upstream releases never overwrite fork features, while add-on/theme catalogs remain compatible.

## Core Design Principles
- **Targets:** Full **Windows 10 + Windows 11** parity across **64-bit and 32-bit (WOW64)** applications.
- **Performance & Memory:** Pure Rust, zero WebView/Electron, **zero-idle-overhead** (every flyout spawns lazily on demand and drops transient textures/buffers when hidden; disk/Win32/COM never run on the UI thread), backed by dedicated RAM/CPU profiling passes.
- **Visual Polish:** Full native Fluent / Mica / Acrylic / **HyperGlass** visuals with smooth hardware-accelerated animations.
- **User Choice in Settings:** Whenever a feature has behavioral alternatives (e.g., Windows Explorer-style default vs power-user mode, per-operation UAC vs session reuse, native flyout vs Windows fallback), default to Windows-familiar behavior and **always expose a clear choice in Settings** across all milestones.
- **Scope Discipline:** Reach **100% Windows Shell & File Explorer parity first**, ordered strictly **closest-to-done first**, before evaluating standalone Windows system applets.

---

## Progress Tracker (~98% Overall)
- **File Explorer:** ~98% (fast listing, tabs/panes, Zero-Explorer pure-Rust file operations engine + `rf-elevate` v12, shellless same-folder copy, **built-in 9-tab editable Properties — Security ACL/owner, SMB Sharing, Details/Rating/Remove personal properties, native HyperGlass Icon Picker**, archives, DirectLook, HyperSearch + Command Palette, **64-bit & 32-bit (`WOW6432Node`) Open/Save dialogs**)
- **Desktop Shell:** ~90% (Desktop cover + shortcut/UAC/cloud overlays, Dock/Taskbar, Start menu, **Control Centre w/ Wi-Fi password prompt, Night Light warmth slider, inline Bluetooth pairing, Volume Mixer, DND, HyperGlass Project & HyperGlass Cast quick tiles**, Notification Center panel w/ inline image previews & action buttons, Native Fluent/HyperGlass Toast Banners & Tray Balloons, Tray host + AppBar server, Alt+Tab / Win+Tab switcher, Modern `Win+R`, `Win+P` Display Switcher flyout, **HyperGlass `Win+K` Cast flyout**, `Win+Arrows` Aero Snap, `Win+M`/`Win+Shift+M`, `Win+Ctrl+V`/`Win+Alt+D`, `Win+Shift+S` Snip & `Win+PrtScn`, Emoji/Clipboard panel w/ persistent Windows Clipboard History backend)

### Completed in This Fork
- [x] **Independent Fork Setup & Auto-Update Isolation** (`installer.rs`, `settings_view.rs`, `whats_new.rs`, local `update-custom-nightly.ps1`)
- [x] **Modern `Win+R` Run Dialog + Resizable Scale (70–150%)** (`rf-core/src/rundlg.rs`, `rf-win/src/rundlg.rs`, `rf-app/src/run_dialog.rs`)
- [x] **HyperSearch Command Palette Extensions & Customizable Aliases** (`rf-core/src/cmdpal.rs`, `rf-win/src/cmdpal.rs`, `rf-app/src/quick_search/cmdpal.rs`)
- [x] **Window Snapping & Multi-Monitor Movement (`Win+Arrows`, `Win+Shift+Left/Right`)** (`rf-core/src/winsnap.rs`, `rf-win/src/winsnap.rs`)
- [x] **Shell Keyboard Shortcuts (`Win+M`, `Win+Shift+M`, `Win+PrtScn`)** (`rf-win/src/winkey/*`, `rf-app/src/shell/keylayer.rs`, `rf-app/src/snip/mod.rs`)
- [x] **Native Fluent / HyperGlass `Win+P` Display Switcher Flyout (`--project`)** (`rf-win/src/display_proj.rs`, `rf-app/src/display_flyout.rs`)
- [x] **Explorer-Free Recycle Bin Restore, Drop-Out & Permanent Delete** (`rf-win/src/recycle.rs`, `rf-win/src/engine_guard.rs`)
- [x] **Explorer-Free Same-Folder Copy & Paste** (`rf-core/src/copy_name.rs`, `rf-win/src/fastcopy.rs`)
- [x] **Desktop Shortcut Arrow, UAC Admin Shield (`SLDF_RUNAS_USER`) & Cloud Placeholder Overlays** (`rf-win/src/shortcut.rs`, `rf-win/src/desktop/items.rs`, `rf-app/src/shell/desktop/view.rs`)

---

## Master Roadmap to 100% (Ordered Closest-First)

### Milestone 1 — Native Fluent / HyperGlass Toast Notification Banners *(Completed · Shell +3%)*
> **Done:** Built zero-idle lazy toast banner stack (`rf-core/src/toast_banner.rs`, `rf-win/src/toasts/hint.rs`, `rf-app/src/dock/tray_feed.rs`, `rf-app/src/toast_banners.rs`) wired to both zero-polling WinRT notification arrivals and legacy `NIF_INFO` tray balloons.
- [x] Lazy, zero-idle GPUI Fluent/HyperGlass toast banner stack anchored above the Dock corner (RTL-aware), created only while active banners exist and torn down completely once dismissed.
- [x] Show app icon, app name, title, up to 3 lines of body text, click-to-focus/activate (`toasts::activate`), quick dismiss `×`, right-click dismiss, and hover-to-pause auto-dismiss progress bar.
- [x] Route legacy System Tray balloon tips (`NIF_INFO` from `rf-win/src/trayhost`) through the same native banner stack without waking strip redraws.
- [x] Respect Windows **Do Not Disturb** (`rf-win/src/toasts/mute`), open Notification panel, and exclusive full-screen game suppression, plus `--toast-preview` for live QA.

### Milestone 2 — Control Centre & Shell Flyout Parity *(Completed · Shell +3%)*
> **Done:** Built native Windows CloudStore Night Light toggle + live `1200 K – 6500 K` warmth slider (`rf-win/src/sysstatus/nightlight.rs`), on-demand WinRT Bluetooth nearby discovery/pairing/unpairing (`rf-win/src/sysstatus/btpair.rs` via AEP selectors), native HyperGlass `Win+K` Cast flyout + zero-idle Wi-Fi Direct/Miracast/DLNA/Bluetooth-audio discovery engine (`rf-win/src/cast.rs`, `rf-app/src/cast_flyout.rs`), Settings switches (`dock_own_cast`, `dock_own_project`), wired Control Centre's Project/Cast/Focus tiles, and added `Win+Ctrl+V` (Volume Mixer), `Win+Alt+D` (Calendar), and `Win+K` (Cast) to `winkey` + `keylayer`.
- [x] **In-Flyout Wi-Fi Password Prompt:** Enter WPA2/WPA3 credentials and connect to new networks directly via `WlanSetProfile` + `WlanConnect` without leaving the Control Centre.
- [x] **Native Night Light / Color Temperature:** 1-click warm-tint toggle, inline & detail `1200 K – 6500 K` color-temperature slider, and warmth presets directly in Control Centre.
- [x] **Inline Bluetooth Discovery & Pairing:** On-demand nearby device scanning and inline pair/unpair inside the Bluetooth detail view (WinRT Association Endpoint `DeviceInformation` / `DeviceInformationCustomPairing`).
- [x] **Native HyperGlass Cast (`Win+K`) & Project (`Win+P`) Flyouts + Settings Choices:** Pure-Rust zero-idle Miracast/DLNA/Bluetooth-audio Cast flyout (`--cast`) and Display Switcher (`--project`) wired to Control Centre & keyboard shortcuts, with Settings switches (`dock_own_cast`, `dock_own_project`) to choose between rustyfiles' HyperGlass flyouts and Windows' panels.
- [x] **Control Centre Quick Tiles & Missing Shell Flyout Shortcuts:** Wired **Do Not Disturb** to Milestone 1's Toast Banner engine, plus `Win+Ctrl+V` (Volume Mixer), `Win+Alt+D` (Calendar/Clock), and `Win+K` (Cast).

### Milestone 3 — Zero-Explorer File Operations Engine *(Completed · Explorer +3%)*
> **Done:** Upgraded `crates/rf-elevate` (`HELPER_VERSION = 11`) with scoped `FileOp` (`mkdir`/`mkfile`/`rename`/`delete`/`copy`/`move`) over both per-operation UAC (`run-op <manifest>`) and reusable Admin Helper pipe sessions (`fileop`), bridged via `crates/rf-win/src/elevate_ops.rs` into `fileops`, `fastcopy`, `fastdelete`, `fastrecycle`, and `recycle`. Upgraded `fastrecycle` to cover NTFS, ReFS, FAT32, and exFAT with multi-drive grouping, missing `$Recycle.Bin` auto-creation, oldest-`$I` auto-eviction, and batched protected-file elevation. Replaced Recycle Bin `Ctrl+X` cut, `Ctrl+V` paste (including cross-drive & Desktop Cover), and drag-out with pure-Rust handlers, backed by Settings switches (`fileops_native_engine`, `recycle_auto_evict`, `fileops_elevate_reuse_session`).
- [x] **Elevated Protected-Folder File Ops (`rf-elevate` v11):** Scoped elevated `copy` / `move` / `delete` / `mkdir` / `mkfile` / `rename` via per-operation UAC (`run-op`) or reusable Admin Helper session (`fileops_elevate_reuse_session`), eliminating `IFileOperation` / `NoShellEngine` errors in `Program Files`, `C:\Windows`, and `ProgramData`.
- [x] **Explorer-Free Recycle Bin Cut/Paste (`Ctrl+X`) & Drag-Out:** Native `CF_HDROP` + `DROPEFFECT_MOVE` cut/drag and `$I`/`$R` `drop_into_native` (supporting cross-drive & protected-folder restores) across both file tabs and Desktop Cover.
- [x] **Explorer-Free Empty Recycle Bin:** Direct `$Recycle.Bin` purge (`empty_bin_dirs` / `empty_without_shell`) plus inline HyperGlass Dock confirmation and disabled-when-empty menu rows.
- [x] **Zero-Refusal Delete-to-Bin (`Op::RecycleDelete`):** `Plan::Own` in `engine_guard` + `fastrecycle` covering NTFS, ReFS, FAT32, and exFAT with multi-drive grouping, auto-created `$Recycle.Bin`, and Settings-controlled oldest-item eviction (`recycle_auto_evict`).

### Milestone 4 — 32-Bit Open/Save Dialogs (`WOW6432Node`) & Editable In-App Properties *(Completed · Explorer +4%)*
> **Done:** Built 32-bit `i686-pc-windows-msvc` `rustyfiles_dialog_x86.dll` with undecorated COM exports (`exports_x86.def`) and `HKCU\Software\Classes\WOW6432Node` registration (`dialog_reg.rs`, `installer.rs`, `lib.rs`); upgraded `rf-elevate` (`HELPER_VERSION = 12`) with `SetDacl`, `TakeOwnership`, `ShareAdd`, and `ShareDel`; added pure-Rust NTFS ACL editor (`security.rs`), SMB folder sharing (`smb_share.rs`), extended Details metadata + star rating + personal property stripping (`props.rs`), pure-Rust `PrivateExtractIconsW` enumerator (`icon_extract.rs`), native HyperGlass Icon Picker (`icon_picker.rs`), and Settings switches (`file_dialogs_32bit`, `native_icon_picker`).
- [x] **32-Bit Open/Save Dialog Support (`WOW6432Node`):** Build 32-bit (`i686-pc-windows-msvc`) `rustyfiles_dialog_x86.dll` alongside 64-bit `rustyfiles_dialog.dll`, register it under `HKCU\Software\Classes\WOW6432Node\CLSID` in `rf-win/src/dialog_reg.rs`, and keep both synchronized during installs/updates with Settings switch `file_dialogs_32bit`.
- [x] **Editable NTFS Security / Permissions Tab:** Add/remove principals (with quick-add pills), click-to-toggle Allow/Deny ACEs, toggle inheritance, and Take Ownership (`SetNamedSecurityInfoW` + `rf-elevate` v12 when admin is required).
- [x] **Editable Details / Metadata Tab:** Edit Title, Subject, 5-star Rating, Tags, Comments, Authors, Copyright, plus audio Artist/Album/Year and one-click "Remove personal properties" natively in Rust without `SHObjectProperties`.
- [x] **Editable Sharing Tab:** Create/remove/configure SMB folder shares (`NetShareAdd` / `NetShareDel` + `rf-elevate` v12) with Read-only vs Read & Write choice and copyable UNC paths.
- [x] **Native HyperGlass Icon Picker Dialog:** Built-in `.exe`/`.dll`/`.ico` resource icon browser (`icon_picker.rs`) for Shortcut, Web Shortcut, and Folder Customize tabs, with Settings switch `native_icon_picker` to revert to Windows `PickIconDlg` anytime.

### Milestone 5 — Virtual Desktops, True Task View (`Win+Tab`), Windhawk Shell Enhancements & Hybrid Window Tiling Manager *(Completed · Drop 5A + Drop 5B · Shell +6%)*
- [x] **Virtual Desktops (`Win+Ctrl+D`, `Win+Ctrl+Left/Right`, `Win+Ctrl+F4`) & True Task View (`Win+Tab` Desktop Strip + Dock Pill):** *(Drop 5A + 5B Polish)*
  - Pure-Rust Explorer-free Virtual Desktops engine (`rf-core/src/vdesktop.rs`, `rf-win/src/vdesktop.rs`) with per-desktop focus restoration, window pinning, safe neighbor window migration on close, and crash-safe hidden-HWND recovery journal.
  - Interactive HyperGlass **Desktop Strip** inside `Win+Tab` Task View (switch, `Ctrl+Left/Right`, `1`–`9`, drag-card-to-desktop, `+ New desktop`, close desktop, right-click `Move to desktop` & `Show on all desktops`) plus a clickable/scrollable **Dock Virtual Desktop pill** (`dock_vdesktop_pill`, `shell_virtual_desktops`).
- [x] **Alt+Tab Per-Monitor (`alt-tab-per-monitor` parity):** *(Drop 5A)* Independent display location (`Cursor` / `Primary` / `Active`) and window scope (`Cursor monitor` / `Cursor except primary` / `All monitors`) preferences for both `Alt+Tab` and sticky `Win+Alt+Tab`.
- [x] **Invisible Window Borders (`invisible-borders` parity):** *(Drop 5A)* Pure-Rust zero-injection `DWMWA_BORDER_COLOR = DWMWA_COLOR_NONE` service (`rf-win/src/winborders.rs`) driven by `SetWinEventHook` preserving Windows 11 rounded corners, with customizable app exclusions (`devenv.exe` default), active-window border override hook for tiling, and clean restore on disable/exit.
- [x] **Hybrid Native Rust Window Tiling Manager (`rf-core/src/tiling.rs`, `rf-win/src/tiling.rs`, `rf-app/src/tiling.rs`):** *(Drop 5B)*
  - **Dynamic Auto-Tiling Mode (toggleable per workspace/monitor):** Automatic BSP, Columns, Master-Stack, and Monocle tiling via `SetWinEventHook` with DWM `DWMWA_EXTENDED_FRAME_BOUNDS` border compensation — zero polling, zero idle CPU.
  - **Manual Snap Layouts & FancyZones-Style Zones:** HyperGlass `Win+Z` Snap Layout picker (`50/50`, `68/32`, `3-Col`, `25/50/25`, `2×2`, Custom), optional **Snap Assist** after `Win+Left/Right` or half-snap, and **Shift-drag** visual drop-zone overlays.
  - **Keyboard-Driven Control:** `Win+Alt+Arrows` (focus), `Win+Alt+Shift+Arrows` (swap), `Win+Alt+Plus/Minus` (resize split), `Win+Alt+T` (cycle mode), `Win+Alt+F` (toggle float), `Win+Alt+M` (Monocle), plus optional `HJKL` toggle in Settings.
  - **Gaps, Active Border & Floating Rules:** Configurable pixel gaps, crisp native DWM active-window accent border highlight (coordinated with `winborders.rs`), and automatic + custom per-app floating/exclusion rules.
  - **Per-Monitor & Per-Desktop Persistence + Visual Zone Editor & Dock Pill:** Interactive on-screen split/delete Zone Editor and a compact clickable Dock pill (`FLT`/`BSP`/`STK`/`COL`/`MON`).
- [x] **GPU Window Animations Engine (`rf-win/src/winanim.rs`, `rf-app/src/winanim_overlay.rs` — `windows-animations` parity, pure Rust, zero DLL injection):** *(Drop 5B)*
  - Hardware-accelerated transparent click-through GPU overlay transitions for Minimize/Restore (macOS Genie to Dock, Scale, Slide, Swell), Open/Close & Hide-to-Tray (Scale+Fade, Slide, Square Shatter, Thanos Dissolve, Retro TV Off, Cyber Glitch, Pixel Melt), and Workspace Slide/Fade — with Settings dropdowns per action, playback speed, hide-to-tray toggle, and fullscreen game auto-pause.

### Milestone 6 — Direct MTP/Network Browsing, Desktop Polish & Full Tray/AppBar Parity *(Completed · Explorer +2%, Shell +3%)*
> **Done:** Built Explorer-free Windows Portable Devices engine (`rf-win/src/mtp.rs` via `IPortableDeviceManager`/`IPortableDeviceContent`/`IPortableDeviceResources`, integrated into `shellfolder.rs` & `fileops.rs` for listing, copy-in/out, mkdir, and delete), native SMB LAN neighbor discovery (`WNetOpenEnumW` + mDNS `_smb._tcp.local` in `rf-win/src/network.rs` + `shellfolder.rs`), pure-Rust 2×2 Desktop folder thumbnail collage (`rf-win/src/folder_collage.rs`, `image_cache.rs`, `desktop/view.rs`), smooth Desktop wallpaper crossfade + native Windows `slideshow.ini` (`ImagesRootPIDL` / `Desktop Slideshow`) timer without `IDesktopWallpaper` (`themewall.rs`, `shell/theme.rs`, `desktop_page.rs`), and full shell-mode AppBar reservation coordinator (`ABM_NEW` / `ABM_REMOVE` / `ABM_QUERYPOS` / `ABM_SETPOS` / `ABM_GETAUTOHIDEBAR` / `ABM_SETAUTOHIDEBAR` + dead-window pruning + `NOTIFYICONIDENTIFIER` GUID/`(hwnd, uid)` fallback in `rf-win/src/trayhost/`).
- [x] **Explorer-Free MTP (Android/iPhone) & Network Browsing:** Direct Windows Portable Devices (`IPortableDeviceManager`) file browsing/copy/move for phones/cameras, plus native SMB neighbor discovery (`WNetOpenEnumW` / mDNS) independent of Explorer's `IShellFolder`.
- [x] **Desktop Cover Polish:** Background-rendered **2×2 Folder Thumbnail Previews** on desktop folder tiles (`desktop_folder_2x2_previews`), plus native **Wallpaper Slideshow** timer & smooth crossfade (`desktop_wallpaper_fade_ms`) without `IDesktopWallpaper`.
- [x] **Full System Tray & AppBar Parity (`rf-win/src/trayhost`):**
  - DPI-accurate `NOTIFYICONIDENTIFIER` (`Shell_NotifyIconGetRect`) replies with GUID + `(hwnd, uid)` fallback and left/right chevron geometry parity so third-party tray popups anchor accurately over Dock icons.
  - Full `ABM_NEW` / `ABM_REMOVE` / `ABM_QUERYPOS` / `ABM_SETPOS` / `ABM_GETTASKBARPOS` AppBar reservation coordination in `appbar_server.rs`.

### Milestone 7 — Windows 10 + 11 Parity, Legacy Shell Links, Performance/RAM Audit & Fork Releases *(Reaches 100%)*
- [ ] **Windows 10 Shell Mode Parity:** Harden Windows 10 `ShellAppRuntime` / `ShellExperienceHost` gaps (Acrylic fallback, PLM UWP activation, `Win+X`, `Win+Space`, native `Win+.`/`Win+V` defaults) and clean handling of `shell:::{CLSID}` / Control Panel links (`Fonts`, `Printers`, `Network Connections`, `Programs`) without Explorer.
- [ ] **Performance & Memory Profiling Audit:** Measure and optimize idle/active working set & GPU atlas memory across `--shell`, `--background`, and browser windows; verify strict zero-idle teardown for every flyout and smooth 60–144Hz HyperGlass rendering.
- [ ] **Self-Hosted GitHub Actions Releases (`7ROBE/rustyfiles`):** Automated Velopack release workflow packaging `rustyfiles.exe`, `rustyfiles-elevated.exe`, 64-bit & 32-bit `rf-dialog` DLLs, and `releases.win.json` directly on `7ROBE/rustyfiles`.

---

## Backlog — Beyond 100% Shell & Explorer Parity (Evaluated After Milestone 7)
- Deeper Startup Manager & Windows Services Manager UI *(Task Manager is already covered by the HyperTask add-on)*
- Native Rust Settings / Control Panel applets (Apps, Display/Color, Storage, Power Plans)
- Legacy `comdlg32` (`GetOpenFileNameW` / `GetSaveFileNameW`) optional hook for pre-Vista 32-bit apps
