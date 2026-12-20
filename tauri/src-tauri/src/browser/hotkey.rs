/// Normalizes a hotkey string (e.g. `"ctrl+alt+s"` -> `"Ctrl+Alt+S"`) with 100% parity
/// to `app/src/shared/hotkey.ts`.
pub fn normalize_capture_hotkey(raw: &str) -> Option<String> {
    let parts: Vec<&str> = raw
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() < 2 || parts.len() > 5 {
        return None;
    }

    let mut modifiers: Vec<&'static str> = Vec::new();
    let mut main_key: Option<String> = None;

    for part in parts {
        if part.eq_ignore_ascii_case("plus") || part == "+" {
            return None;
        }
        if let Some(m) = normalize_modifier(part) {
            if !modifiers.contains(&m) {
                modifiers.push(m);
            }
            continue;
        }
        if main_key.is_some() {
            return None;
        }
        let key = normalize_main_key(part)?;
        main_key = Some(key);
    }

    let key = main_key?;
    if modifiers.is_empty() {
        return None;
    }
    let mut all: Vec<String> = modifiers.into_iter().map(str::to_string).collect();
    all.push(key);
    Some(all.join("+"))
}

/// Extracts the main key from a normalized hotkey string (e.g. `"Alt+S"` -> `"S"`).
pub fn capture_hotkey_main_key(hotkey: &str) -> String {
    hotkey
        .split('+')
        .next_back()
        .filter(|s| !s.is_empty())
        .unwrap_or("S")
        .to_string()
}

/// Converts a Shiori normalized hotkey string to the format expected by `tauri-plugin-global-shortcut`.
pub fn to_tauri_shortcut(hotkey: &str) -> String {
    hotkey
        .split('+')
        .map(|part| match part {
            "Ctrl" | "CommandOrControl" => "Control",
            "Command" | "Meta" => "Super",
            "Up" => "ArrowUp",
            "Down" => "ArrowDown",
            "Left" => "ArrowLeft",
            "Right" => "ArrowRight",
            "Return" => "Enter",
            other => other,
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn normalize_modifier(raw: &str) -> Option<&'static str> {
    match raw.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some("Ctrl"),
        "alt" | "option" => Some("Alt"),
        "shift" => Some("Shift"),
        "cmd" | "command" => Some("Command"),
        "meta" => Some("Meta"),
        "super" => Some("Super"),
        "cmdorctrl" | "commandorcontrol" => Some("CommandOrControl"),
        _ => None,
    }
}

fn normalize_main_key(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() == 1 && bytes[0].is_ascii_alphabetic() {
        return Some(raw.to_ascii_uppercase());
    }
    if bytes.len() == 1 && bytes[0].is_ascii_digit() {
        return Some(raw.to_string());
    }
    if (bytes.len() == 2 || bytes.len() == 3)
        && (bytes[0] == b'f' || bytes[0] == b'F')
        && raw[1..].bytes().all(|b| b.is_ascii_digit())
        && !raw[1..].starts_with('0')
    {
        if let Ok(num) = raw[1..].parse::<u8>() {
            if (1..=24).contains(&num) {
                return Some(format!("F{num}"));
            }
        }
    }
    let named = match raw.to_ascii_lowercase().as_str() {
        "space" => "Space",
        "tab" => "Tab",
        "enter" => "Enter",
        "return" => "Return",
        "escape" | "esc" => "Escape",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "up" | "arrowup" => "Up",
        "down" | "arrowdown" => "Down",
        "left" | "arrowleft" => "Left",
        "right" | "arrowright" => "Right",
        _ => return None,
    };
    Some(named.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_key_from_renderer_parses_as_super() {
        use tauri_plugin_global_shortcut::Shortcut;
        let key = normalize_capture_hotkey("Shift+Meta+F9").unwrap();
        assert_eq!(
            to_tauri_shortcut(&key).parse::<Shortcut>().unwrap(),
            "Shift+Super+F9".parse::<Shortcut>().unwrap()
        );
    }

    #[test]
    fn normalizes_hotkeys_identically_to_shared_ts() {
        assert_eq!(normalize_capture_hotkey("alt+s").as_deref(), Some("Alt+S"));
        assert_eq!(
            normalize_capture_hotkey("control + shift + f12").as_deref(),
            Some("Ctrl+Shift+F12")
        );
        assert_eq!(
            normalize_capture_hotkey("ctrl+arrowup").as_deref(),
            Some("Ctrl+Up")
        );
        assert_eq!(normalize_capture_hotkey("S"), None);
        assert_eq!(normalize_capture_hotkey("Ctrl+Alt"), None);
        assert_eq!(normalize_capture_hotkey("Alt+F01"), None);
        assert_eq!(normalize_capture_hotkey("Alt+Plus"), None);
        assert_eq!(normalize_capture_hotkey("Alt+Alt+S").as_deref(), Some("Alt+S"));
        assert_eq!(capture_hotkey_main_key("Alt+S"), "S");
        assert_eq!(to_tauri_shortcut("Ctrl+Up"), "Control+ArrowUp");
        assert_eq!(to_tauri_shortcut("CommandOrControl+S"), "Control+S");
    }
}
