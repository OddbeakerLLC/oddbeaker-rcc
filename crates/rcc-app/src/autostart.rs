//! Launch-at-login (autostart) support for the RCC desktop app.
//!
//! Windows: the standard per-user HKCU Run key
//! (`Software\Microsoft\Windows\CurrentVersion\Run`, value name `RCC`) — no
//! admin rights needed, applies to the installing user only. The Inno Setup
//! installer pre-sets this key (autostart ON is the operator-approved
//! default); the app's "Launch at login" toggle reads and edits the same key,
//! so installer and app always agree.
//!
//! Linux: the XDG autostart desktop entry. The `.deb` ships a system-wide
//! `/etc/xdg/autostart/rcc.desktop` (autostart ON for every user by default,
//! same operator decision); the app toggle manages the user-level
//! `~/.config/autostart/rcc.desktop`, which per the XDG autostart spec
//! overrides the system entry by filename — enabling writes a plain entry,
//! disabling writes one with `Hidden=true` (or deletes the user file when no
//! system entry exists).
//!
//! macOS: not implemented yet (G3, parked) — the toggle reports `Unsupported`
//! there and is hidden in the UI.

/// Why an autostart operation failed.
#[derive(Debug)]
pub enum AutostartError {
    /// No autostart mechanism on this platform yet (constructed only by the
    /// macOS stub until G3 lands its real backend).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Unsupported,
    /// The OS call failed (constructed only on Windows today; the macOS stub
    /// reports `Unsupported` until G3 lands its real backend).
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Os(String),
}

impl std::fmt::Display for AutostartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AutostartError::Unsupported => {
                write!(f, "launch-at-login is not supported on this platform yet")
            }
            AutostartError::Os(e) => write!(f, "autostart registry error: {e}"),
        }
    }
}

/// The Run-key value data for `exe` (quoted, so paths with spaces survive).
#[cfg(target_os = "windows")]
fn run_value_data(exe: &std::path::Path) -> String {
    format!("\"{}\"", exe.display())
}

/// The XDG autostart desktop entry for `exe`. With `hidden = true` the entry
/// hides/disables the (system-wide) entry of the same name at the user level,
/// per the XDG autostart spec.
#[cfg(target_os = "linux")]
fn desktop_entry(exe: &std::path::Path, hidden: bool) -> String {
    let mut s = String::from(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName=RCC\nComment=Remote Computer Control\n",
    );
    s.push_str(&format!("Exec={}\n", exe.display()));
    s.push_str("Terminal=false\n");
    if hidden {
        s.push_str("Hidden=true\n");
    }
    s
}

/// Whether desktop-entry content hides the application (`Hidden=true`).
#[cfg(target_os = "linux")]
fn desktop_entry_is_hidden(content: &str) -> bool {
    content
        .lines()
        .any(|l| l.trim().eq_ignore_ascii_case("hidden=true"))
}

/// Whether RCC is currently set to launch at login.
pub fn is_enabled() -> Result<bool, AutostartError> {
    imp::is_enabled()
}

/// Enable or disable launch-at-login. Enabling always (re)writes the entry
/// with the current executable path, so a moved/reinstalled exe self-heals.
pub fn set_enabled(on: bool) -> Result<(), AutostartError> {
    imp::set_enabled(on)
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{run_value_data, AutostartError};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegSetValueExW, HKEY,
        HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
    };

    /// HKCU per-user Run key (checked at every logon for this user only).
    const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    /// Value name inside the Run key (shows up as "RCC" in Task Manager's
    /// startup list).
    const VALUE_NAME: &str = "RCC";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn is_enabled() -> Result<bool, AutostartError> {
        let subkey = wide(RUN_SUBKEY);
        let value = wide(VALUE_NAME);
        // Enough for any sane path; RegGetValueW truncates (NUL-terminated)
        // rather than failing, and a truncated path would never be our exe.
        let mut buf = [0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let err = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR::from_raw(subkey.as_ptr()),
                PCWSTR::from_raw(value.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if err.is_ok() {
            Ok(true)
        } else if err == ERROR_FILE_NOT_FOUND {
            Ok(false)
        } else {
            Err(AutostartError::Os(format!("RegGetValueW failed: {err:?}")))
        }
    }

    pub fn set_enabled(on: bool) -> Result<(), AutostartError> {
        let value = wide(VALUE_NAME);
        if !on {
            // Deleting a missing value is fine (ERROR_FILE_NOT_FOUND = done).
            let hkey = open_run_key(KEY_SET_VALUE)?;
            let err = unsafe { RegDeleteValueW(hkey, PCWSTR::from_raw(value.as_ptr())) };
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            if err.is_ok() || err == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            return Err(AutostartError::Os(format!(
                "RegDeleteValueW failed: {err:?}"
            )));
        }
        let exe = std::env::current_exe()
            .map_err(|e| AutostartError::Os(format!("current_exe failed: {e}")))?;
        let data = wide(&run_value_data(&exe));
        // REG_SZ payload as little-endian UTF-16 bytes, NUL included.
        let bytes: Vec<u8> = data.iter().flat_map(|w| w.to_le_bytes()).collect();
        let hkey = open_run_key(KEY_SET_VALUE)?;
        let err = unsafe {
            RegSetValueExW(
                hkey,
                PCWSTR::from_raw(value.as_ptr()),
                None,
                REG_SZ,
                Some(bytes.as_slice()),
            )
        };
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if err.is_ok() {
            Ok(())
        } else {
            Err(AutostartError::Os(format!(
                "RegSetValueExW failed: {err:?}"
            )))
        }
    }

    /// Open (creating if missing) the HKCU Run key for writing.
    fn open_run_key(
        sam: windows::Win32::System::Registry::REG_SAM_FLAGS,
    ) -> Result<HKEY, AutostartError> {
        let subkey = wide(RUN_SUBKEY);
        let mut hkey = HKEY::default();
        let mut disposition =
            windows::Win32::System::Registry::REG_CREATE_KEY_DISPOSITION::default();
        let err = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR::from_raw(subkey.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                sam,
                None,
                &mut hkey,
                Some(&mut disposition),
            )
        };
        if err.is_ok() {
            Ok(hkey)
        } else {
            Err(AutostartError::Os(format!(
                "RegCreateKeyExW failed: {err:?}"
            )))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::path::Path;

        #[test]
        fn run_value_data_quotes_the_path() {
            assert_eq!(
                run_value_data(Path::new(r"C:\Users\a b\AppData\Local\RCC\rcc-app.exe")),
                r#""C:\Users\a b\AppData\Local\RCC\rcc-app.exe""#
            );
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{desktop_entry, desktop_entry_is_hidden, AutostartError};
    use std::path::PathBuf;

    /// User-level XDG autostart entry (overrides the system one by filename).
    fn user_autostart_file() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("autostart").join("rcc.desktop"))
    }

    /// System-wide entry the .deb ships (autostart ON by default).
    const SYSTEM_AUTOSTART_FILE: &str = "/etc/xdg/autostart/rcc.desktop";

    pub fn is_enabled() -> Result<bool, AutostartError> {
        let Some(user) = user_autostart_file() else {
            return Err(AutostartError::Os("no XDG config directory".into()));
        };
        match std::fs::read_to_string(&user) {
            Ok(content) => Ok(!desktop_entry_is_hidden(&content)),
            Err(_) => Ok(std::path::Path::new(SYSTEM_AUTOSTART_FILE).exists()),
        }
    }

    pub fn set_enabled(on: bool) -> Result<(), AutostartError> {
        let Some(user) = user_autostart_file() else {
            return Err(AutostartError::Os("no XDG config directory".into()));
        };
        if !on {
            // A system-wide entry (from the .deb) can only be overridden at
            // the user level: write Hidden=true rather than deleting.
            if std::path::Path::new(SYSTEM_AUTOSTART_FILE).exists() {
                return write_user_entry(&user, true);
            }
            return match std::fs::remove_file(&user) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(AutostartError::Os(format!("remove failed: {e}"))),
            };
        }
        write_user_entry(&user, false)
    }

    fn write_user_entry(path: &std::path::Path, hidden: bool) -> Result<(), AutostartError> {
        let exe = std::env::current_exe()
            .map_err(|e| AutostartError::Os(format!("current_exe failed: {e}")))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| AutostartError::Os(format!("create_dir_all failed: {e}")))?;
        }
        std::fs::write(path, desktop_entry(&exe, hidden))
            .map_err(|e| AutostartError::Os(format!("write failed: {e}")))?;
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::path::Path;

        #[test]
        fn desktop_entry_roundtrip() {
            let entry = desktop_entry(Path::new("/usr/bin/rcc-app"), false);
            assert!(entry.contains("Exec=/usr/bin/rcc-app"));
            assert!(entry.starts_with("[Desktop Entry]"));
            assert!(!desktop_entry_is_hidden(&entry));
            let hidden = desktop_entry(Path::new("/usr/bin/rcc-app"), true);
            assert!(desktop_entry_is_hidden(&hidden));
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
mod imp {
    use super::AutostartError;

    pub fn is_enabled() -> Result<bool, AutostartError> {
        Err(AutostartError::Unsupported)
    }

    pub fn set_enabled(_on: bool) -> Result<(), AutostartError> {
        Err(AutostartError::Unsupported)
    }
}
