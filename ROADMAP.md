# 7ROBE/rustyfiles — Independent Windows Shell & Explorer Replacement Roadmap

This fork started from upstream `gelenmedya/rustyfiles` (`54183c4d4`) and is maintained independently on `7ROBE/rustyfiles` (`main`). Auto-updates (`crates/rf-app/src/installer.rs`) point to `7ROBE/rustyfiles` so upstream releases never overwrite custom features, while add-on/theme catalogs remain compatible.

---

## Completed in This Fork

### Shell & Launcher Upgrades
- **Modern `Win+R` Run Dialog** (`crates/rf-app/src/run_dialog.rs`, `crates/rf-core/src/rundlg.rs`, `crates/rf-win/src/rundlg.rs`): Windows 11-style translucent Run bar with resizable dialog scale (`70%–150%`), live RunMRU history & executable/URI suggestions, Browse, Run as administrator (`Ctrl+Shift+Enter`), and global `Win+R` hook in both Shell and Beside modes.
- **HyperSearch Command Palette Extensions & Customizable Aliases** (`crates/rf-core/src/cmdpal.rs`, `crates/rf-win/src/cmdpal.rs`, `crates/rf-app/src/quick_search/cmdpal.rs`): PowerToys Command Palette-style built-in providers (`ev` Everything search, `>` Shell/Run, `=` Calculator, `reg` Registry, `guid`, `time`, `color`, `url`, `kill` Process Killer, `svc` Windows Services, `win` Window Switcher, `set` Windows Settings) with customizable prefixes and enable/disable toggles.
- **Native Window Snapping & Multi-Monitor Movement (`Win+Arrows`, `Win+Shift+Left/Right`)** (`crates/rf-core/src/winsnap.rs`, `crates/rf-win/src/winsnap.rs`): Aero Snap left/right halves, quarter tiling, maximize/restore/minimize, DWM invisible border offset compensation, and cross-monitor window movement in Shell mode.
- **Shell Keyboard Shortcuts (`Win+M`, `Win+Shift+M`, `Win+PrtScn`)**: Minimize All / Undo Minimize All wired to `rf_win::desktop::showdesktop::Driver`, plus instant `Win+PrtScn` full-screen capture saved directly to `Pictures\Screenshots` and copied to the clipboard with a HyperGlass notice.
- **Native Fluent / HyperGlass `Win+P` Display Switcher Flyout** (`crates/rf-win/src/display_proj.rs`, `crates/rf-app/src/display_flyout.rs`): Right-side display projection flyout (`PC screen only`, `Duplicate`, `Extend`, `Second screen only`) backed by Win32 `QueryDisplayConfig` / `SetDisplayConfig`, keyboard-driven (`Win+P` cycles, `Enter` applies, `Esc` closes), and `--project` CLI/IPC support.
- **Explorer-Free Recycle Bin Restore & Permanent Delete** (`crates/rf-win/src/recycle.rs`): Native `$I`/`$R` restoration (restores original path, creates missing parent directories, safely handles name collisions) and direct `$R`+`$I` permanent deletion without requiring `explorer.exe`.
- **Explorer-Free Same-Folder Copy & Paste** (`crates/rf-core/src/copy_name.rs`, `crates/rf-win/src/fastcopy.rs`): Automatic unique copy naming (`name - Copy.ext`, `name - Copy (2).ext`, localized `Kopya` in Turkish) routed through `fastcopy` when pasting into the same folder without Explorer.
- **Desktop Icon Overlays** (`crates/rf-win/src/desktop/items.rs`, `crates/rf-app/src/shell/desktop/view.rs`): Shortcut arrow (`↗`), UAC administrator elevation shield badge for `.lnk` shortcuts with `SLDF_RUNAS_USER`, and OneDrive / cloud online-only placeholder status badge.

---

## Remaining Roadmap Toward 100% Windows Shell & File Explorer Independence

### Phase 1 — Core Window Management & Desktop Productivity (Medium Effort)
1. **Virtual Desktops & True Task View (`Win+Ctrl+D`, `Win+Ctrl+Left/Right`, `Win+Ctrl+F4`, `Win+Tab`)**
   - Integrate Windows' COM `IVirtualDesktopManagerInternal` / `IVirtualDesktopManager` (or manage desktop workspaces directly in Shell mode).
   - Add a desktop strip inside `Win+Tab` Task View with create/rename/close/switch desktop controls and drag-window-to-desktop support.
   - Add a Virtual Desktop indicator pill to the Dock.
2. **Snap Assist & Snap Layouts / Custom Tiling Zones**
   - After snapping a window with `Win+Left/Right`, show an optional Snap Assist overlay picking a second window for the opposite half.
   - Hover-on-maximize-button or hotkey Snap Layout picker (halves, thirds, 2×2 quarters, ultrawide 3-column) and customizable PowerToys FancyZones-style layouts.
3. **Desktop Live Wallpaper & Folder Thumbnail Previews**
   - Render mini 2×2 preview thumbnails inside desktop folder icons (matching file list folder previews) without blocking the UI thread.
   - Expand live wallpaper / animated video wallpaper support natively inside the desktop cover host.
4. **Control Centre & Quick Settings Expansion**
   - Add native Bluetooth device pairing/quick toggle, Wi-Fi network picker flyout (beyond opening `ms-settings:`), Night Light / color temperature slider, Display Brightness (DDC/CI for desktop monitors + WMI for laptops), Audio Output/Input per-app mixer flyout (`Win+Ctrl+V` / volume click), and Calendar/Clock flyout (`Win+Alt+D`) with agenda/timers.

### Phase 2 — Complete Explorer-Free File Operations & Shell Compatibility (Medium–Hard Effort)
5. **32-bit Open/Save File Dialog Hook (`WOW6432Node`) & Legacy `GetOpenFileNameW` Support**
   - Build and register a 32-bit (`i686-pc-windows-msvc`) build of `rf-dialog` under `HKCU\Software\Classes\WOW6432Node\CLSID` so 32-bit Win32 apps use rustyfiles Open/Save dialogs too.
   - Investigate optional hooking / shimming for legacy `comdlg32` `GetOpenFileNameW` / `GetSaveFileNameW` dialogs.
6. **Explorer-Free Recycle Bin Cut/Paste & Drag-Out**
   - Replace remaining `IContextMenu` `"cut"` and `SHBindToObject` drag-out paths in `crates/rf-win/src/recycle.rs` with native `$R`/`$I` move-and-rename handlers when `explorer.exe` is absent.
7. **Explorer-Free UAC Elevation Helper for Protected Folders (`Program Files`, `C:\Windows`)**
   - Today `fastcopy` hands access-denied leftovers to `IFileOperation` (which requires Explorer). Add an on-demand elevated worker (`rustyfiles.exe --elevated-op` via `ShellExecuteExW("runas")`) over a scoped named pipe so copying/moving/deleting in protected directories works seamlessly in Shell mode with a single UAC prompt.
8. **Shell-Independent Network / MTP / Shell Namespace Browsing**
   - Add direct WPD (`IPortableDeviceManager`) browsing for Android/iPhone MTP devices and direct SMB/WebDAV/SFTP providers so phone storage and network shares never depend on Explorer's `IShellFolder` engine.

### Phase 3 — Deep Windows Shell Subsystem Independence (Hard / Research Effort)
9. **Native Toast Notification Banner Renderer & Action Center**
   - `rf-win/src/toasts` already collects notifications via `UserNotificationListener` into the Dock notification panel, but Windows suppresses popup toast banners when Explorer isn't the shell.
   - Render native Fluent/HyperGlass popup toast banners (with title, body, app icon, quick-dismiss, click-to-focus, Do Not Disturb / Focus Assist rules, and optional sound) directly from the Dock host.
10. **Full Explorer-Free System Tray (`Shell_TrayWnd`) & AppBar Server**
    - Expand `rf-win/src/trayhost` to capture legacy `NIM_ADD`/`NIM_MODIFY`/`NIM_DELETE` balloon tips, handle DPI-aware `NOTIFYICONIDENTIFIER` bounds queries, and serve `ABM_NEW`/`ABM_SETPOS` AppBar reservations so third-party docks, sidebars, and tray apps work identically with Explorer completely absent.
11. **In-App File Properties & Shell Extension Compatibility**
    - Expand the built-in Properties dialog (NTFS Security / Permissions editor, Digital Signatures verification, Details / EXIF / media tag editor, Shortcut `.lnk` full editor including target, working dir, icon picker, run-as-admin toggle, and hotkeys) so users rarely need `SHObjectProperties`.
    - Support Windows 11 `IExplorerCommand` sparse-package context menu verbs cleanly alongside classic COM context menus without hanging the shell STA thread.
12. **Native Control Panel / Shell Applets Replacement & Windows 10 Parity**
    - Handle common `shell:::{CLSID}` URIs and Control Panel items (`Fonts`, `Printers`, `Network Connections`, `Programs and Features`) natively or via clean redirects to `ms-settings:` when Explorer is absent.
    - Improve Windows 10 Shell mode compatibility (`ShellAppRuntime` / `ShellExperienceHost` gaps, `Win+X`, `Win+.`, UWP app launch reliability).

### Phase 4 — Fork Infrastructure & Own Release Pipeline
13. **Self-Hosted GitHub Actions Build & Velopack Release Workflow on `7ROBE/rustyfiles`**
    - Add a clean GitHub Actions release workflow building signed/packaged Velopack installers (`Setup.exe` + `releases.win.json` + `.nupkg`) on tagged releases in `7ROBE/rustyfiles` so the built-in auto-updater delivers fork updates seamlessly.
    - Maintain optional selective cherry-pick workflow (`scripts` / local updater `-PullUpstream`) for pulling individual bug fixes from upstream without losing fork features.
