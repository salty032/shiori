//! Test metadata only. Query the adapter driving the target display, which
//! need not be the adapter doing the encoding on a hybrid GPU system.
use serde_json::{json, Value};

#[cfg(windows)]
fn adapter(name: &str) -> (Option<u32>, Option<String>) {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS,
    };
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    let mut mode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // Windows reports the nominal integer frequency. 0 and 1 mean default.
    let ok =
        unsafe { EnumDisplaySettingsW(PCWSTR(wide.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode) };
    let hz = (ok.as_bool() && mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency);
    let text =
        |s: &[u16]| String::from_utf16_lossy(s.split(|&v| v == 0).next().unwrap_or_default());
    for i in 0.. {
        let mut dev = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), i, &mut dev, 0) }.as_bool() {
            break;
        }
        if text(&dev.DeviceName).eq_ignore_ascii_case(name) {
            let gpu = text(&dev.DeviceString);
            return (hz, (!gpu.is_empty()).then_some(gpu));
        }
    }
    (hz, None)
}

pub fn snapshot(name: &str, width: u32, height: u32, encoder: &str) -> Value {
    #[cfg(windows)]
    let (hz, gpu) = adapter(name);
    #[cfg(not(windows))]
    let (hz, gpu): (Option<u32>, Option<String>) = (None, None);
    let display = super::display::enumerate_displays()
        .into_iter()
        .find(|d| d.device_name.eq_ignore_ascii_case(name));
    json!({
        "display": name, "nominal_hz": hz, "display_gpu": gpu,
        "scale_percent": display.map(|d| (d.scale_factor * 100.).round() as u32),
        "width": width, "height": height, "encoder": encoder
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "requires connected displays"]
    fn inspect_connected_displays() {
        let monitors = crate::win32::display::enumerate_displays();
        assert!(!monitors.is_empty());
        for monitor in monitors {
            let v = snapshot(&monitor.device_name, 1278, 718, "test");
            println!("{v}");
            assert!(v["nominal_hz"].is_number() && v["display_gpu"].is_string());
            assert!(v["scale_percent"].is_number());
        }
    }

    #[test]
    fn unknown_display_never_defaults_to_the_primary_monitor() {
        let v = snapshot("not-a-monitor", 1278, 718, "test");
        for key in ["nominal_hz", "display_gpu", "scale_percent"] {
            assert_eq!(v.get(key), Some(&Value::Null));
        }
        assert_eq!(
            (v["width"].as_u64(), v["height"].as_u64()),
            (Some(1278), Some(718))
        );
    }
}
