use std::path::{Path, PathBuf};

/// Launch argument written to Windows `HKCU\...\Run` so auto-started instances stay in the tray
/// without opening the main window (exact parity with `app/src/main/system/startup.ts`).
pub const HIDDEN_FLAG: &str = "--hidden";

#[cfg(windows)]
const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const PRIMARY_VALUE_NAME: &str = "Shiori";
/// Legacy Electron `app.setLoginItemSettings` value names under `HKCU\...\Run`.
const LEGACY_VALUE_NAMES: &[&str] = &["com.shiori.app", "electron.app.Shiori"];

/// Returns true when the current process was started with `--hidden` (OS login auto-start).
pub fn is_startup_launch() -> bool {
    std::env::args().any(|a| a == HIDDEN_FLAG)
}

/// Formats the Windows Run registry command line: `"C:\...\Shiori.exe" --hidden`.
pub fn format_run_command(exe_path: &Path) -> String {
    format!("\"{}\" {HIDDEN_FLAG}", exe_path.to_string_lossy())
}

/// Extracts the executable path from a Windows Run command string (quoted or unquoted).
pub fn parse_run_exe(command: &str) -> Option<&str> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let inner = &rest[..end];
        if inner.is_empty() {
            None
        } else {
            Some(inner)
        }
    } else {
        trimmed.split_whitespace().next()
    }
}

pub fn command_has_hidden_flag(command: &str) -> bool {
    let trimmed = command.trim();
    let after_exe = if let Some(rest) = trimmed.strip_prefix('"') {
        match rest.find('"') {
            Some(end) => &rest[end + 1..],
            None => "",
        }
    } else {
        match trimmed.find(char::is_whitespace) {
            Some(idx) => &trimmed[idx..],
            None => "",
        }
    };
    after_exe.split_whitespace().any(|tok| tok == HIDDEN_FLAG)
}

fn same_exe_path(command: &str, exe_path: &Path) -> bool {
    let Some(cmd_exe) = parse_run_exe(command) else {
        return false;
    };
    let a = cmd_exe.replace('/', "\\").to_ascii_lowercase();
    let b = exe_path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    a == b
}

#[cfg(test)]
fn command_targets_shiori_exe(command: &str) -> bool {
    let Some(cmd_exe) = parse_run_exe(command) else {
        return false;
    };
    Path::new(cmd_exe)
        .file_name()
        .and_then(|s| s.to_str())
        .map(|n| n.eq_ignore_ascii_case("shiori.exe"))
        .unwrap_or(false)
}

#[cfg(windows)]
fn read_run_value(name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_SZ,
        REG_VALUE_TYPE,
    };
    use windows_core::HSTRING;

    let subkey = HSTRING::from(RUN_SUBKEY);
    let val_name = HSTRING::from(name);
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey, Some(0), KEY_READ, &mut hkey) }.is_err() {
        return None;
    }

    let mut ty = REG_VALUE_TYPE::default();
    let mut byte_len: u32 = 0;
    let size_ok = unsafe {
        RegQueryValueExW(
            hkey,
            &val_name,
            None,
            Some(&mut ty),
            None,
            Some(&mut byte_len),
        )
    }
    .is_ok();
    if !size_ok || byte_len == 0 || ty != REG_SZ {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return None;
    }

    let mut buf = vec![0u8; byte_len as usize];
    let read_ok = unsafe {
        RegQueryValueExW(
            hkey,
            &val_name,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut byte_len),
        )
    }
    .is_ok();
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if !read_ok {
        return None;
    }

    let words: Vec<u16> = buf
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let end = words.iter().position(|&w| w == 0).unwrap_or(words.len());
    Some(String::from_utf16_lossy(&words[..end]))
}

#[cfg(windows)]
fn write_run_value(name: &str, value: &str) -> Result<(), String> {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ,
    };
    use windows_core::HSTRING;

    let subkey = HSTRING::from(RUN_SUBKEY);
    let val_name = HSTRING::from(name);
    let mut hkey = HKEY::default();
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &subkey,
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
    }
    .ok()
    .map_err(|e| format!("Failed to open Windows Run key: {e}"))?;

    let mut wide: Vec<u16> = value.encode_utf16().collect();
    wide.push(0);
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    let res = unsafe { RegSetValueExW(hkey, &val_name, Some(0), REG_SZ, Some(bytes)) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res.ok()
        .map_err(|e| format!("Failed to write Windows Run value: {e}"))
}

#[cfg(windows)]
fn delete_run_value(name: &str) -> Result<(), String> {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
    };
    use windows_core::HSTRING;

    let subkey = HSTRING::from(RUN_SUBKEY);
    let val_name = HSTRING::from(name);
    let mut hkey = HKEY::default();
    unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &subkey,
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
    }
    .ok()
    .map_err(|e| format!("Failed to open Windows Run key: {e}"))?;

    let status = unsafe { RegDeleteValueW(hkey, &val_name) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if status.is_ok() || status == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!(
            "Failed to delete Windows Run value '{name}': {status:?}"
        ))
    }
}

fn current_exe_path() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("Failed to resolve executable path: {e}"))
}

fn run_names() -> impl Iterator<Item = &'static str> {
    std::iter::once(PRIMARY_VALUE_NAME).chain(LEGACY_VALUE_NAMES.iter().copied())
}

// Windows keeps the user's Startup Apps switch separately, keyed by value name.
// Only inspect our own Run value. Never write or clear the OS override.
#[cfg(windows)]
fn disabled_by_windows(name: &str) -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY};
    use windows_core::HSTRING;
    let mut bytes = [0u8; 64];
    let mut len = bytes.len() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
            ),
            &HSTRING::from(name),
            RRF_RT_REG_BINARY,
            None,
            Some(bytes.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    status.is_ok() && len >= 4 && matches!(bytes[0], 3 | 7)
}

#[cfg(windows)]
fn registrations(exe: &Path) -> Vec<&'static str> {
    run_names()
        .filter(|name| read_run_value(name).is_some_and(|s| same_exe_path(&s, exe)))
        .collect()
}

#[cfg(windows)]
pub fn is_open_at_login() -> bool {
    current_exe_path().is_ok_and(|exe| {
        registrations(&exe)
            .iter()
            .any(|name| !disabled_by_windows(name))
    })
}

#[cfg(not(windows))]
pub fn is_open_at_login() -> bool {
    false
}

#[cfg(windows)]
pub fn set_open_at_login(enabled: bool) -> Result<(), String> {
    let exe = current_exe_path()?;
    let owned = registrations(&exe);
    if !enabled {
        for name in owned {
            delete_run_value(name)?;
        }
        return Ok(());
    }
    let name = owned
        .iter()
        .copied()
        .find(|n| !disabled_by_windows(n))
        .or_else(|| owned.first().copied())
        .unwrap_or(PRIMARY_VALUE_NAME);
    if disabled_by_windows(name) {
        return Err("Shiori is disabled in Windows Startup Apps".into());
    }
    if read_run_value(name).is_some_and(|s| !same_exe_path(&s, &exe)) {
        return Err("Startup entry belongs to a different executable".into());
    }
    write_run_value(name, &format_run_command(&exe))
}

#[cfg(not(windows))]
pub fn set_open_at_login(_enabled: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
pub fn relocate_startup(old: &Path, new: &Path) -> Result<(), String> {
    for name in registrations(old) {
        write_run_value(name, &format_run_command(new))?;
    }
    Ok(())
}

pub fn migrate_startup_args() {
    #[cfg(all(windows, not(debug_assertions)))]
    if let Ok(exe) = current_exe_path() {
        for name in registrations(&exe) {
            if read_run_value(name)
                .is_some_and(|s| same_exe_path(&s, &exe) && !command_has_hidden_flag(&s))
            {
                let _ = write_run_value(name, &format_run_command(&exe));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_windows_run_commands() {
        let exe = Path::new(r"C:\Program Files\Shiori\Shiori.exe");
        let cmd = format_run_command(exe);
        assert_eq!(cmd, r#""C:\Program Files\Shiori\Shiori.exe" --hidden"#);
        assert_eq!(
            parse_run_exe(&cmd),
            Some(r"C:\Program Files\Shiori\Shiori.exe")
        );
        assert!(command_has_hidden_flag(&cmd));
        assert!(same_exe_path(&cmd, exe));
        assert!(!same_exe_path(&cmd, Path::new(r"D:\Other\Shiori.exe")));
        assert_eq!(run_names().count(), 3);
        assert!(command_targets_shiori_exe(&cmd));

        let legacy_no_flag = r#""C:\Program Files\Shiori\Shiori.exe""#;
        assert!(same_exe_path(legacy_no_flag, exe));
        assert!(!command_has_hidden_flag(legacy_no_flag));

        let unquoted = r"C:\Shiori\Shiori.exe --hidden";
        assert_eq!(parse_run_exe(unquoted), Some(r"C:\Shiori\Shiori.exe"));
        assert!(command_has_hidden_flag(unquoted));
        assert!(command_targets_shiori_exe(unquoted));
    }
}
