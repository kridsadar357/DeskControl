//! "Start DeskControl when I sign in".
//!
//! * Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\DeskControl`
//! * macOS:   `~/Library/LaunchAgents/tech.tardev.deskcontrol.plist` (RunAtLoad)
//!
//! Both launch the current executable with `--background`. On Windows that
//! starts hidden in the tray; on macOS (no tray icon) the window opens.

use anyhow::Result;

pub const BACKGROUND_FLAG: &str = "--background";

/// Whether this platform supports autostart at all.
pub fn supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

#[cfg(windows)]
mod imp {
    use super::BACKGROUND_FLAG;
    use anyhow::{bail, Result};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
    };

    const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    const VALUE: PCWSTR = w!("DeskControl");

    fn command() -> Result<String> {
        let exe = std::env::current_exe()?;
        Ok(format!("\"{}\" {BACKGROUND_FLAG}", exe.display()))
    }

    fn current_value() -> Option<String> {
        let mut buf = vec![0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                VALUE,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut size),
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    pub fn is_enabled() -> bool {
        current_value().is_some()
    }

    /// True when the Run entry exists but points at another rdesk.exe
    /// (e.g. an old portable copy); `set_enabled(true)` repairs it.
    pub fn points_elsewhere() -> bool {
        match (current_value(), command()) {
            (Some(v), Ok(c)) => !v.eq_ignore_ascii_case(&c),
            _ => false,
        }
    }

    pub fn set_enabled(enabled: bool) -> Result<()> {
        if enabled {
            let cmd: Vec<u16> = command()?.encode_utf16().chain(std::iter::once(0)).collect();
            let rc = unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    RUN_KEY,
                    VALUE,
                    REG_SZ.0,
                    Some(cmd.as_ptr() as *const _),
                    (cmd.len() * 2) as u32,
                )
            };
            if rc != ERROR_SUCCESS {
                bail!("could not write the Run registry value ({rc:?})");
            }
        } else if is_enabled() {
            let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE) };
            if rc != ERROR_SUCCESS {
                bail!("could not remove the Run registry value ({rc:?})");
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::BACKGROUND_FLAG;
    use anyhow::{bail, Context, Result};
    use std::path::PathBuf;

    const LABEL: &str = "tech.tardev.deskcontrol";

    fn plist_path() -> Result<PathBuf> {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(home)
            .join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist")))
    }

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    }

    fn exe_path() -> Result<String> {
        let exe = std::env::current_exe()?.display().to_string();
        // Running straight from the mounted DMG or a translocated copy: the
        // path disappears after reboot, so a login item would point nowhere.
        if exe.starts_with("/Volumes/") || exe.contains("/AppTranslocation/") {
            bail!("move DeskControl to the Applications folder first");
        }
        Ok(exe)
    }

    pub fn is_enabled() -> bool {
        plist_path().map(|p| p.exists()).unwrap_or(false)
    }

    pub fn points_elsewhere() -> bool {
        let (Ok(p), Ok(exe)) = (plist_path(), exe_path()) else {
            return false;
        };
        match std::fs::read_to_string(p) {
            Ok(body) => !body.contains(&xml_escape(&exe)),
            Err(_) => false,
        }
    }

    pub fn set_enabled(enabled: bool) -> Result<()> {
        let path = plist_path()?;
        if enabled {
            let exe = xml_escape(&exe_path()?);
            let plist = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>{BACKGROUND_FLAG}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#
            );
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, plist).context("writing LaunchAgent plist")?;
        } else if path.exists() {
            std::fs::remove_file(&path).context("removing LaunchAgent plist")?;
        }
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use anyhow::{bail, Result};
    pub fn is_enabled() -> bool {
        false
    }
    pub fn points_elsewhere() -> bool {
        false
    }
    pub fn set_enabled(_enabled: bool) -> Result<()> {
        bail!("autostart is not supported on this platform")
    }
}

pub fn is_enabled() -> bool {
    imp::is_enabled()
}

pub fn set_enabled(enabled: bool) -> Result<()> {
    imp::set_enabled(enabled)
}

/// Called on every GUI start. First run: turn autostart on (a remote-desktop
/// host is only useful while it is running). Later runs: if the user kept it
/// on but the entry points at an older copy of the app, re-point it here.
/// Returns true when `config.autostart_initialized` changed and must be saved.
pub fn reconcile_on_startup(config: &mut rdesk_core::config::AppConfig) -> bool {
    if !supported() {
        return false;
    }
    if !config.autostart_initialized {
        if let Err(e) = set_enabled(true) {
            tracing::warn!("could not enable start at sign-in: {e:#}");
            return false;
        }
        tracing::info!("enabled start at sign-in (first run)");
        config.autostart_initialized = true;
        return true;
    }
    if is_enabled() && imp::points_elsewhere() {
        if let Err(e) = set_enabled(true) {
            tracing::warn!("could not update start-at-sign-in entry: {e:#}");
        }
    }
    false
}
