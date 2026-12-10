use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{Local, TimeZone};

use crate::db::ShioriDb;
use crate::types::ImageRow;

pub const MAX_DRAG_FILES: usize = 50;
pub const MAX_DRAG_BYTES: u64 = 100 * 1024 * 1024;

pub struct StagedDrag {
    pub temp_dir: PathBuf,
    pub files: Vec<PathBuf>,
    pub requested: i32,
    pub copied: i32,
}

pub fn drag_temp_dir() -> PathBuf {
    std::env::temp_dir().join("shiori-drag")
}

pub fn sanitize_filename(raw: &str) -> String {
    let mut replaced = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let is_bad = matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            || (ch as u32) < 0x20;
        if is_bad {
            replaced.push('_');
        } else {
            replaced.push(ch);
        }
    }
    let collapsed = replaced
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = collapsed.trim().trim_end_matches(['.', ' ']);
    let base = if trimmed.is_empty() {
        "capture"
    } else {
        trimmed
    };
    base.chars().take(120).collect()
}

pub fn format_date_for_filename(epoch_ms: i64) -> String {
    match Local.timestamp_millis_opt(epoch_ms).single() {
        Some(dt) => dt.format("%Y%m%d_%H%M%S").to_string(),
        None => "00000000_000000".to_string(),
    }
}

pub fn format_timecode_for_filename(seconds: Option<f64>) -> String {
    let Some(v) = seconds.filter(|v| v.is_finite()) else {
        return String::new();
    };
    let total = v.max(0.0).floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}{m:02}{s:02}")
    } else {
        format!("{m:02}{s:02}")
    }
}

fn drag_file_name(image: &ImageRow, src: &Path) -> String {
    let base_title = sanitize_filename(image.title.as_deref().unwrap_or("capture"));
    let date_part = format_date_for_filename(image.captured_at.0);
    let time_part = format_timecode_for_filename(image.current_time.map(|f| f.0));
    let ext = src
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| format!(".{s}"))
        .unwrap_or_else(|| ".png".to_string());
    if time_part.is_empty() {
        format!("{base_title}_{date_part}{ext}")
    } else {
        format!("{base_title}_{date_part}_t{time_part}{ext}")
    }
}

fn unique_name(used: &mut HashSet<String>, preferred: &str) -> String {
    let (base, ext) = match preferred.rfind('.') {
        Some(dot) => (&preferred[..dot], &preferred[dot..]),
        None => (preferred, ""),
    };
    for i in 1u32.. {
        let candidate = if i == 1 {
            format!("{base}{ext}")
        } else {
            format!("{base} ({i}){ext}")
        };
        if used.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    unreachable!()
}

/// Copies selected media files into `%TEMP%\shiori-drag` with human-readable filenames.
/// Dragging copies (never originals) prevents Explorer same-drive MOVE from deleting library files.
pub fn stage_drag_files(
    db: &ShioriDb,
    raw_ids: &[i64],
    allowed_bases: &[PathBuf],
) -> Result<StagedDrag, String> {
    let mut seen_ids = HashSet::new();
    let unique_ids: Vec<i64> = raw_ids
        .iter()
        .copied()
        .filter(|&id| id > 0 && seen_ids.insert(id))
        .collect();
    let requested = unique_ids.len().min(i32::MAX as usize) as i32;

    let temp_dir = drag_temp_dir();
    if unique_ids.is_empty() {
        return Ok(StagedDrag {
            temp_dir,
            files: Vec::new(),
            requested: 0,
            copied: 0,
        });
    }

    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Failed to prepare drag temp dir: {e}"))?;

    let mut files = Vec::new();
    let mut used_names = HashSet::new();
    let mut total_bytes: u64 = 0;

    for id in unique_ids.into_iter().take(MAX_DRAG_FILES) {
        let Ok(Some(image)) = db.get_image(id) else {
            continue;
        };
        let Some(src) = db.resolve_media_path(id, "media", allowed_bases) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&src) else {
            continue;
        };
        let size = meta.len();
        if !files.is_empty() && total_bytes.saturating_add(size) > MAX_DRAG_BYTES {
            break;
        }
        let dest = temp_dir.join(unique_name(&mut used_names, &drag_file_name(&image, &src)));
        if std::fs::copy(&src, &dest).is_ok() {
            total_bytes = total_bytes.saturating_add(size);
            files.push(dest);
        }
    }

    let copied = files.len().min(i32::MAX as usize) as i32;
    Ok(StagedDrag {
        temp_dir,
        files,
        requested,
        copied,
    })
}

/// Starts a native Windows OLE file drag-and-drop operation (`DROPEFFECT_COPY` only).
/// MUST be invoked on an STA thread (e.g. Tauri's main window thread via `run_on_main_thread`).
#[cfg(windows)]
pub fn run_win32_file_drag(temp_dir: &Path, files: &[PathBuf]) -> Result<(), String> {
    use windows::Win32::Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, S_OK};
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::{
        DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, OleUninitialize, DROPEFFECT,
        DROPEFFECT_COPY,
    };
    use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFindLastID, ILFree, SHCreateDataObject};
    use windows_core::{implement, BOOL, HRESULT, HSTRING};

    if files.is_empty() {
        return Ok(());
    }

    #[implement(IDropSource)]
    struct CopyDropSource;

    impl IDropSource_Impl for CopyDropSource_Impl {
        fn QueryContinueDrag(
            &self,
            fescapepressed: BOOL,
            grfkeystate: MODIFIERKEYS_FLAGS,
        ) -> HRESULT {
            if fescapepressed.as_bool() {
                DRAGDROP_S_CANCEL
            } else if (grfkeystate & MK_LBUTTON).0 == 0 {
                DRAGDROP_S_DROP
            } else {
                S_OK
            }
        }

        fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> HRESULT {
            DRAGDROP_S_USEDEFAULTCURSORS
        }
    }

    struct PidlList(Vec<*mut ITEMIDLIST>);
    impl Drop for PidlList {
        fn drop(&mut self) {
            for ptr in self.0.drain(..) {
                if !ptr.is_null() {
                    unsafe {
                        ILFree(Some(ptr as *const ITEMIDLIST));
                    }
                }
            }
        }
    }

    struct OleGuard(bool);
    impl Drop for OleGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    OleUninitialize();
                }
            }
        }
    }

    unsafe {
        let _ole = OleGuard(OleInitialize(None).is_ok());

        let mut owned_pidls = PidlList(Vec::with_capacity(files.len() + 1));

        let parent_w = HSTRING::from(temp_dir.as_os_str());
        let parent_pidl = ILCreateFromPathW(&parent_w);
        if parent_pidl.is_null() {
            return Err("ILCreateFromPathW failed for drag temp dir".to_string());
        }
        owned_pidls.0.push(parent_pidl);

        let mut child_pidls: Vec<*const ITEMIDLIST> = Vec::with_capacity(files.len());
        for path in files {
            let file_w = HSTRING::from(path.as_os_str());
            let full_pidl = ILCreateFromPathW(&file_w);
            if full_pidl.is_null() {
                continue;
            }
            let child = ILFindLastID(full_pidl) as *const ITEMIDLIST;
            owned_pidls.0.push(full_pidl);
            if !child.is_null() {
                child_pidls.push(child);
            }
        }

        if child_pidls.is_empty() {
            return Err("No valid PIDLs built for drag files".to_string());
        }

        let data_object: IDataObject =
            SHCreateDataObject(Some(parent_pidl as *const ITEMIDLIST), Some(&child_pidls), None)
                .map_err(|e| format!("SHCreateDataObject failed: {e}"))?;

        let drop_source: IDropSource = CopyDropSource.into();
        let mut effect = DROPEFFECT(0);
        let hr = DoDragDrop(&data_object, &drop_source, DROPEFFECT_COPY, &mut effect);

        drop(data_object);
        drop(drop_source);
        drop(owned_pidls);

        if hr == DRAGDROP_S_DROP || hr == DRAGDROP_S_CANCEL || hr == S_OK {
            Ok(())
        } else {
            Err(format!("DoDragDrop returned HRESULT 0x{:08X}", hr.0 as u32))
        }
    }
}

#[cfg(not(windows))]
pub fn run_win32_file_drag(_temp_dir: &Path, _files: &[PathBuf]) -> Result<(), String> {
    Err("Native Win32 drag-and-drop is only supported on Windows".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_filenames_and_formats_timecodes() {
        assert_eq!(sanitize_filename("Re:ゼロ / 第1話?  "), "Re_ゼロ _ 第1話_");
        assert_eq!(sanitize_filename("..."), "capture");
        assert_eq!(format_timecode_for_filename(Some(65.9)), "0105");
        assert_eq!(format_timecode_for_filename(Some(3665.0)), "10105");
        assert_eq!(format_timecode_for_filename(None), "");
    }

    #[test]
    fn generates_case_insensitive_unique_names() {
        let mut used = HashSet::new();
        assert_eq!(unique_name(&mut used, "Clip.mp4"), "Clip.mp4");
        assert_eq!(unique_name(&mut used, "clip.mp4"), "clip (2).mp4");
        assert_eq!(unique_name(&mut used, "CLIP.mp4"), "CLIP (3).mp4");
    }
}
