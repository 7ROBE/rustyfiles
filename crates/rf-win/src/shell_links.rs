//! Explorer-free resolver for legacy `shell:::{CLSID}`, `::{CLSID}`, `shell:<KnownFolder>`, and
//! Control Panel shortcuts (`rf-win`, Milestone 7).
//!
//! When `explorer.exe` is not the Windows shell, passing `shell:::{CLSID}` links (Fonts, Printers,
//! Network Connections, Programs & Features, Control Panel, Administrative Tools, etc.) to
//! `ShellExecuteExW` either silently fails or relies on Explorer's namespace host. This module
//! resolves those CLSIDs purely in Rust into:
//! - direct filesystem folders opened inside RustyFiles (`%WINDIR%\Fonts`, `Administrative Tools`,
//!   `Startup`, etc.), or
//! - modern `ms-settings:` URIs (default, matching Windows 11) vs classic `control.exe <applet>.cpl`
//!   commands (controlled by `Settings::shell_cpl_mode`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static PREFER_CLASSIC: AtomicBool = AtomicBool::new(false);

/// Updates whether Control Panel / `shell:::{CLSID}` links prefer classic `.cpl` applets (`true`)
/// or modern `ms-settings:` pages (`false`, default).
pub fn set_prefer_classic(classic: bool) {
    PREFER_CLASSIC.store(classic, Ordering::Relaxed);
}

/// Whether classic Control Panel `.cpl` applets are currently preferred over `ms-settings:`.
pub fn prefer_classic() -> bool {
    PREFER_CLASSIC.load(Ordering::Relaxed)
}

/// Resolved Explorer-free target for a `shell:::{CLSID}` or `shell:<name>` link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellLinkAction {
    /// Open a real folder directly (e.g. `%WINDIR%\Fonts` or Administrative Tools).
    Folder(PathBuf),
    /// Launch a Windows Settings URI (`ms-settings:...`) with PLM wake support.
    Uri(&'static str),
    /// Launch a classic Control Panel applet via `control.exe <args>` (no Explorer required).
    Control(&'static str),
}

struct ClsidRule {
    guid: &'static str,
    modern: &'static str,
    classic: &'static str,
}

/// Canonical Windows 10 & 11 Control Panel / virtual shell folder CLSIDs.
const CLSID_RULES: &[ClsidRule] = &[
    // Control Panel (Category / All Items / Classic)
    ClsidRule { guid: "{26ee0668-a00a-44d7-9371-beb064c98683}", modern: "ms-settings:", classic: "" },
    ClsidRule { guid: "{21ec2020-3aea-1069-a2dd-08002b30309d}", modern: "ms-settings:", classic: "" },
    ClsidRule { guid: "{5399e694-6ce5-4d6c-8fce-1d8870fdcba0}", modern: "ms-settings:", classic: "" },
    // Network Connections
    ClsidRule { guid: "{7007acc7-3202-11d1-aad2-00805fc1270e}", modern: "ms-settings:network", classic: "ncpa.cpl" },
    ClsidRule { guid: "{992cffa0-f557-101a-88ec-00dd010ccc48}", modern: "ms-settings:network", classic: "ncpa.cpl" },
    // Printers / Devices and Printers
    ClsidRule { guid: "{2227a280-3aea-1069-a2de-08002b30309d}", modern: "ms-settings:printers", classic: "printers" },
    ClsidRule { guid: "{a8a91a66-3a7d-4424-8d24-04e180695c7a}", modern: "ms-settings:devices", classic: "printers" },
    // Programs and Features
    ClsidRule { guid: "{7b81be6a-ce2b-4676-a29e-eb907a5126c5}", modern: "ms-settings:appsfeatures", classic: "appwiz.cpl" },
    // System
    ClsidRule { guid: "{bb06c0e4-d293-4f75-8a90-cb05b6477eee}", modern: "ms-settings:about", classic: "sysdm.cpl" },
    // Power Options
    ClsidRule { guid: "{025a5937-a6be-4686-a844-36fe4bec8b6d}", modern: "ms-settings:powersleep", classic: "powercfg.cpl" },
    // Sound
    ClsidRule { guid: "{f2ddfc82-8f12-4cdd-b7dc-d4fe1425aa4d}", modern: "ms-settings:sound", classic: "mmsys.cpl" },
    // Display / Personalization
    ClsidRule { guid: "{c555438b-3c23-4769-a71f-b6d3d9b6053a}", modern: "ms-settings:display", classic: "desk.cpl" },
    ClsidRule { guid: "{ed834ed6-4b5a-4bfe-8f11-a626dcb6a921}", modern: "ms-settings:personalization", classic: "desk.cpl" },
    // User Accounts
    ClsidRule { guid: "{60632754-c523-4b62-b45c-4172da012619}", modern: "ms-settings:yourinfo", classic: "nusrmgr.cpl" },
    // Date and Time
    ClsidRule { guid: "{e2e7934b-dce5-43c4-9576-7fe4f75e7480}", modern: "ms-settings:dateandtime", classic: "timedate.cpl" },
    // Region / Language
    ClsidRule { guid: "{62d8ed13-c9d0-4ce8-a914-47dd628fb1b0}", modern: "ms-settings:regionformatting", classic: "intl.cpl" },
    // Windows Update / Security
    ClsidRule { guid: "{36eef7db-88ad-4e81-ad49-0e313f0c35f8}", modern: "ms-settings:windowsupdate", classic: "/name Microsoft.WindowsUpdate" },
    // Mouse & Keyboard
    ClsidRule { guid: "{6c8eec18-8d75-41b2-a177-8831d59d2d50}", modern: "ms-settings:mousetouchpad", classic: "main.cpl" },
    ClsidRule { guid: "{725be8f7-668e-4c7b-8f90-46bdb0936430}", modern: "ms-settings:typing", classic: "main.cpl keyboard" },
];

/// Fonts virtual folder CLSID (`shell:::{BD84B380-8CA2-1069-AB1D-08000948F534}`).
const FONTS_CLSID: &str = "{bd84b380-8ca2-1069-ab1d-08000948f534}";
/// Administrative Tools virtual folder CLSID.
const ADMIN_TOOLS_CLSID: &str = "{d20ea4e1-3957-11d2-a40b-0c5020524153}";

fn win_dir() -> PathBuf {
    std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

fn program_data_dir() -> PathBuf {
    std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
}

fn appdata_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

/// Normalizes a `shell:::{GUID}`, `::{GUID}`, or `shell:<name>` string into lowercase token form. Pure.
pub fn normalize_shell_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("shell:::") {
        // Strip any trailing sub-path after `\` (e.g. `shell:::{26EE0668-...}\0\::{7007ACC7-...}` -> last CLSID!)
        let last = rest.rsplit('\\').next().unwrap_or(rest);
        let guid = last.strip_prefix("::").unwrap_or(last).trim();
        return (!guid.is_empty()).then(|| guid.to_string());
    }
    if let Some(rest) = lower.strip_prefix("::") {
        let last = rest.rsplit('\\').next().unwrap_or(rest);
        let guid = last.strip_prefix("::").unwrap_or(last).trim();
        return (!guid.is_empty()).then(|| guid.to_string());
    }
    if let Some(name) = lower.strip_prefix("shell:") {
        let n = name.trim();
        return (!n.is_empty()).then(|| format!("shell:{n}"));
    }
    None
}

/// Resolves a legacy `shell:::{CLSID}` or `shell:<name>` link into an Explorer-free action. Pure.
pub fn resolve_shell_link(raw: &str, classic: bool) -> Option<ShellLinkAction> {
    let token = normalize_shell_token(raw)?;

    // Fonts folder: open %WINDIR%\Fonts directly in Classic or ms-settings:fonts in Modern
    if token == FONTS_CLSID || token == "shell:fonts" || token == "fonts" {
        return Some(if classic {
            ShellLinkAction::Folder(win_dir().join("Fonts"))
        } else {
            ShellLinkAction::Uri("ms-settings:fonts")
        });
    }
    // Administrative Tools: real folder of .lnk shortcuts to MMC snap-ins
    if token == ADMIN_TOOLS_CLSID || token == "shell:common administrative tools" || token == "shell:administrative tools" {
        return Some(ShellLinkAction::Folder(
            program_data_dir().join(r"Microsoft\Windows\Start Menu\Programs\Administrative Tools"),
        ));
    }
    // Common `shell:<KnownFolder>` aliases frequently typed in Run / pinned shortcuts
    match token.as_str() {
        "shell:startup" => {
            return appdata_dir().map(|a| ShellLinkAction::Folder(a.join(r"Microsoft\Windows\Start Menu\Programs\Startup")));
        }
        "shell:common startup" => {
            return Some(ShellLinkAction::Folder(
                program_data_dir().join(r"Microsoft\Windows\Start Menu\Programs\Startup"),
            ));
        }
        "shell:sendto" => {
            return appdata_dir().map(|a| ShellLinkAction::Folder(a.join(r"Microsoft\Windows\SendTo")));
        }
        "shell:recent" => {
            return appdata_dir().map(|a| ShellLinkAction::Folder(a.join(r"Microsoft\Windows\Recent")));
        }
        "shell:controlpanelfolder" => {
            return Some(if classic {
                ShellLinkAction::Control("")
            } else {
                ShellLinkAction::Uri("ms-settings:")
            });
        }
        "shell:printersfolder" => {
            return Some(if classic {
                ShellLinkAction::Control("printers")
            } else {
                ShellLinkAction::Uri("ms-settings:printers")
            });
        }
        "shell:connectionsfolder" => {
            return Some(if classic {
                ShellLinkAction::Control("ncpa.cpl")
            } else {
                ShellLinkAction::Uri("ms-settings:network")
            });
        }
        _ => {}
    }

    for rule in CLSID_RULES {
        if token == rule.guid {
            return Some(if classic {
                ShellLinkAction::Control(rule.classic)
            } else {
                ShellLinkAction::Uri(rule.modern)
            });
        }
    }
    None
}

/// Launches `action` without requiring `explorer.exe`.
pub fn execute_action(action: &ShellLinkAction) -> anyhow::Result<()> {
    match action {
        ShellLinkAction::Folder(dir) => {
            // Open directly inside our own RustyFiles binary if possible, falling back to ShellExecute
            if let Ok(exe) = std::env::current_exe() {
                std::process::Command::new(exe).arg(dir).spawn()?;
                return Ok(());
            }
            crate::shell::exec(dir, None, None)
        }
        ShellLinkAction::Uri(uri) => {
            if let Some(family) = crate::plm::family_of_link(uri) {
                crate::plm::after_launch(family);
            }
            crate::shell::exec(Path::new(uri), None, None)
        }
        ShellLinkAction::Control(args) => {
            // Bare `control.exe` invokes `::{26EE0668-...}` via Folder\shell\open, which bounces
            // right back to rustyfiles when we are the default folder handler. Open the classic
            // Control Panel cabinet directly via `opennewwindow` instead so it never loops.
            if args.trim().is_empty() {
                crate::explorer_catch::quiet_for(std::time::Duration::from_secs(5));
                if crate::default_fm::open_place_in_explorer("::{26EE0668-A00A-44D7-9371-BEB064C98683}") {
                    return Ok(());
                }
            }
            let control = win_dir().join(r"System32\control.exe");
            let mut cmd = std::process::Command::new(control);
            for part in args.split_whitespace() {
                cmd.arg(part);
            }
            cmd.spawn()?;
            Ok(())
        }
    }
}

/// Attempts to handle `path` (raw `shell:::{CLSID}`, `shell:<name>`, or a `.lnk` pointing to one)
/// natively without Explorer. Returns `None` if `path` is not a recognized legacy shell link.
pub fn try_open_without_explorer(path: &Path) -> Option<anyhow::Result<()>> {
    let classic = prefer_classic();
    let raw = path.to_string_lossy();
    if let Some(action) = resolve_shell_link(&raw, classic) {
        return Some(execute_action(&action));
    }
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
        if let Some(target) = crate::shortcut::target_parsing_name(path) {
            if let Some(action) = resolve_shell_link(&target, classic) {
                return Some(execute_action(&action));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_control_panel_clsids_in_modern_and_classic_modes() {
        // Network Connections
        let net = "shell:::{7007ACC7-3202-11D1-AAD2-00805FC1270E}";
        assert_eq!(resolve_shell_link(net, false), Some(ShellLinkAction::Uri("ms-settings:network")));
        assert_eq!(resolve_shell_link(net, true), Some(ShellLinkAction::Control("ncpa.cpl")));

        // Nested Control Panel sub-CLSID path
        let nested = r"shell:::{26EE0668-A00A-44D7-9371-BEB064C98683}\0\::{7B81BE6A-CE2B-4676-A29E-EB907A5126C5}";
        assert_eq!(resolve_shell_link(nested, false), Some(ShellLinkAction::Uri("ms-settings:appsfeatures")));
        assert_eq!(resolve_shell_link(nested, true), Some(ShellLinkAction::Control("appwiz.cpl")));

        // Printers
        assert_eq!(resolve_shell_link("::{2227A280-3AEA-1069-A2DE-08002B30309D}", false), Some(ShellLinkAction::Uri("ms-settings:printers")));
        assert_eq!(resolve_shell_link("shell:PrintersFolder", true), Some(ShellLinkAction::Control("printers")));

        // Fonts & Admin Tools
        assert_eq!(resolve_shell_link("shell:Fonts", false), Some(ShellLinkAction::Uri("ms-settings:fonts")));
        assert!(matches!(resolve_shell_link("shell:Fonts", true), Some(ShellLinkAction::Folder(p)) if p.ends_with("Fonts")));
        assert!(matches!(resolve_shell_link("shell:::{D20EA4E1-3957-11d2-A40B-0C5020524153}", false), Some(ShellLinkAction::Folder(_))));

        // Unrelated regular path returns None
        assert_eq!(resolve_shell_link(r"C:\Windows\notepad.exe", false), None);
    }
}
