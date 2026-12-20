use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{Local, TimeZone};

use crate::db::ShioriDb;
use crate::types::ImageRow;

pub const MAX_DRAG_FILES: usize = 50;
pub const MAX_DRAG_BYTES: u64 = 100 * 1024 * 1024;
const DRAG_PREVIEW_HEIGHT: u32 = 96;

/// Pre-decoded, resized premultiplied-BGRA drag preview prepared off the main UI thread.
pub struct DragPreviewBitmap {
    pub width: u32,
    pub height: u32,
    pub premul_bgra: Vec<u8>,
}

pub struct StagedDrag {
    pub temp_dir: PathBuf,
    pub files: Vec<PathBuf>,
    pub preview_bitmap: Option<DragPreviewBitmap>,
    pub requested: i32,
    pub copied: i32,
}

fn build_drag_preview_bitmap(preview: &Path) -> Option<DragPreviewBitmap> {
    use image::imageops::FilterType;
    let img = image::open(preview).ok()?;
    let (orig_w, orig_h) = (img.width(), img.height());
    if orig_w == 0 || orig_h == 0 {
        return None;
    }
    let target_h = DRAG_PREVIEW_HEIGHT.min(orig_h).max(16);
    let target_w = ((u64::from(orig_w) * u64::from(target_h)) / u64::from(orig_h))
        .clamp(16, 256) as u32;
    let resized = img
        .resize_exact(target_w, target_h, FilterType::Triangle)
        .to_rgba8();
    let pixel_count = (target_w as usize) * (target_h as usize);
    let mut premul_bgra = vec![0u8; pixel_count * 4];
    let src = resized.as_raw();
    for i in 0..pixel_count {
        let base = i * 4;
        let a = u16::from(src[base + 3]);
        premul_bgra[base] = ((u16::from(src[base + 2]) * a) / 255) as u8;
        premul_bgra[base + 1] = ((u16::from(src[base + 1]) * a) / 255) as u8;
        premul_bgra[base + 2] = ((u16::from(src[base]) * a) / 255) as u8;
        premul_bgra[base + 3] = a as u8;
    }
    Some(DragPreviewBitmap {
        width: target_w,
        height: target_h,
        premul_bgra,
    })
}

pub fn drag_temp_dir() -> PathBuf {
    std::env::temp_dir().join("shiori-drag")
}

/// Returns true if `candidate` resides inside Shiori's drag temp directory (`%TEMP%\shiori-drag`),
/// used by M4 file import to prevent dropping a dragged copy back into the library as a duplicate.
pub fn is_drag_temp_path(candidate: &Path) -> bool {
    let base = crate::system::paths::normalized_path_key(&drag_temp_dir());
    let target = crate::system::paths::normalized_path_key(candidate);
    target == base || target.starts_with(&format!("{base}\\"))
}

// A shared temp root can also contain another running instance's files.
static STAGED_FILES: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn cleanup_files(files: &mut Vec<PathBuf>) {
    files.retain(|file| {
        if let Err(e) = std::fs::remove_file(file) {
            if e.kind() != std::io::ErrorKind::NotFound { return true; }
        }
        if let Some(batch) = file.parent() {
            let _ = std::fs::remove_dir(batch); // empty batches only
        }
        false
    });
}

pub fn cleanup_drag_temp_dir() {
    if let Ok(mut files) = STAGED_FILES.lock() {
        cleanup_files(&mut files);
    }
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
        if used.insert(candidate.to_lowercase()) {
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

    let root_temp = drag_temp_dir();
    if unique_ids.is_empty() {
        return Ok(StagedDrag {
            temp_dir: root_temp,
            files: Vec::new(),
            preview_bitmap: None,
            requested: 0,
            copied: 0,
        });
    }

    cleanup_drag_temp_dir();

    // Stage each drag in its own subfolder so filenames never collide with locked stale files.
    let temp_dir = root_temp.join(uuid::Uuid::new_v4().simple().to_string());
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Failed to prepare drag temp dir: {e}"))?;

    let canonical_bases = db.paths.canonicalize_allowed_bases(allowed_bases);
    let mut files = Vec::new();
    let mut preview_path: Option<PathBuf> = None;
    let mut used_names = HashSet::new();
    let mut total_bytes: u64 = 0;

    for id in unique_ids.into_iter().take(MAX_DRAG_FILES) {
        let Ok(Some(image)) = db.get_image(id) else {
            continue;
        };
        let Some(src) = db
            .paths
            .resolve_safe_media_path_canonical(Path::new(&image.filepath), &canonical_bases)
        else {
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
            if preview_path.is_none() {
                preview_path = image
                    .thumb_path
                    .as_deref()
                    .and_then(|tp| {
                        db.paths
                            .resolve_safe_media_path_canonical(Path::new(tp), &canonical_bases)
                    })
                    .or_else(|| Some(src.clone()));
            }
        }
    }

    // Decode and resize preview off the main UI thread so run_win32_file_drag starts instantly.
    let preview_bitmap = preview_path.as_deref().and_then(build_drag_preview_bitmap);

    if let Ok(mut staged) = STAGED_FILES.lock() {
        staged.extend(files.iter().cloned());
    }
    if files.is_empty() { let _ = std::fs::remove_dir(&temp_dir); }
    let copied = files.len().min(i32::MAX as usize) as i32;
    Ok(StagedDrag {
        temp_dir,
        files,
        preview_bitmap,
        requested,
        copied,
    })
}

/// Validates and sanitizes an external `http:`/`https:` URL (max 2048 chars, strips embedded
/// username/password credentials to prevent NTLM/credential leaks), matching `safeExternalUrl`
/// in `app/src/main/system/windows.ts`.
pub fn safe_external_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 2048 {
        return None;
    }
    let mut parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    Some(parsed.to_string())
}

/// Opens an `http://` or `https://` URL using Win32 `ShellExecuteW` directly, avoiding
/// `cmd.exe` shell escaping issues (e.g. `&` or `%` in streaming query parameters).
#[cfg(windows)]
pub fn open_external_url(url: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows_core::{w, HSTRING, PCWSTR};

    let Some(clean) = safe_external_url(url) else {
        return Ok(());
    };
    let url_w = HSTRING::from(clean.as_str());
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &url_w,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (res.0 as isize) <= 32 {
        return Err(format!("URL を開けませんでした (code={})", res.0 as isize));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn open_external_url(_url: &str) -> Result<(), String> {
    Err("open_external_url is only supported on Windows".to_string())
}

/// Attaches a pre-decoded preview bitmap to `data_object` via `IDragSourceHelper`
/// so the user sees a 96px-tall preview image next to the cursor while dragging.
#[cfg(windows)]
unsafe fn attach_drag_preview(
    data_object: &windows::Win32::System::Com::IDataObject,
    preview: &DragPreviewBitmap,
) {
    use windows::Win32::Foundation::{COLORREF, POINT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        HBITMAP,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{CLSID_DragDropHelper, IDragSourceHelper, SHDRAGIMAGE};

    let target_w = preview.width;
    let target_h = preview.height;
    let expected_len = (target_w as usize) * (target_h as usize) * 4;
    if target_w == 0 || target_h == 0 || preview.premul_bgra.len() != expected_len {
        return;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: target_w as i32,
            biHeight: -(target_h as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let Ok(hbmp): Result<HBITMAP, _> =
        CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    else {
        return;
    };
    if hbmp.is_invalid() || bits_ptr.is_null() {
        return;
    }

    let dst = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, expected_len);
    dst.copy_from_slice(&preview.premul_bgra);

    let Ok(helper): Result<IDragSourceHelper, _> =
        CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER)
    else {
        let _ = DeleteObject(hbmp.into());
        return;
    };

    let mut shdi = SHDRAGIMAGE {
        sizeDragImage: SIZE {
            cx: target_w as i32,
            cy: target_h as i32,
        },
        ptOffset: POINT {
            x: (target_w / 2) as i32,
            y: (target_h / 2) as i32,
        },
        hbmpDragImage: hbmp,
        crColorKey: COLORREF(0x00FF_00FF),
    };

    // On success, IDragSourceHelper takes ownership of `hbmpDragImage`; on error we must free it.
    if helper.InitializeFromBitmap(&mut shdi, data_object).is_err() {
        let _ = DeleteObject(hbmp.into());
    }
}

/// Starts a native Windows OLE file drag-and-drop operation (`DROPEFFECT_COPY` only).
/// MUST be invoked on an STA thread (e.g. Tauri's main window thread via `run_on_main_thread`).
#[cfg(windows)]
pub fn run_win32_file_drag(
    temp_dir: &Path,
    files: &[PathBuf],
    preview_bitmap: Option<&DragPreviewBitmap>,
) -> Result<(), String> {
    use windows::Win32::Foundation::{
        DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, S_OK,
    };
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

        if let Some(preview) = preview_bitmap {
            attach_drag_preview(&data_object, preview);
        }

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
pub fn run_win32_file_drag(
    _temp_dir: &Path,
    _files: &[PathBuf],
    _preview_bitmap: Option<&DragPreviewBitmap>,
) -> Result<(), String> {
    Err("Native Win32 drag-and-drop is only supported on Windows".to_string())
}

/// Reveals a file or directory in Windows Explorer via `SHOpenFolderAndSelectItems`, which handles
/// spaces, commas, and Unicode paths reliably and reuses an already-open Explorer window (unlike
/// `explorer.exe /select,<path>` which breaks when `Command::arg` quotes the whole flag).
#[cfg(windows)]
pub fn reveal_in_explorer(path: &Path) -> Result<(), String> {
    let target = path.to_path_buf();
    std::thread::Builder::new()
        .name("shiori-reveal-explorer".to_string())
        .spawn(move || reveal_in_explorer_sta(&target))
        .map_err(|e| format!("Failed to spawn Explorer reveal thread: {e}"))?
        .join()
        .map_err(|_| "Explorer reveal thread panicked".to_string())?
}

#[cfg(windows)]
fn reveal_in_explorer_sta(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems};
    use windows_core::PCWSTR;

    // Strip Win32 extended-length prefix (\\?\) if present — ILCreateFromPathW prefers standard paths
    let clean_str = path.to_string_lossy();
    let display_path = clean_str
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| clean_str.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or_else(|| clean_str.into_owned());

    let wide: Vec<u16> = std::ffi::OsStr::new(&display_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let should_uninit = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let pidl = ILCreateFromPathW(PCWSTR(wide.as_ptr()));
        let res = if pidl.is_null() {
            Err(format!("Path could not be resolved in Explorer: {display_path}"))
        } else {
            let r = SHOpenFolderAndSelectItems(pidl, None, 0)
                .map_err(|e| format!("SHOpenFolderAndSelectItems failed: {e}"));
            ILFree(Some(pidl));
            r
        };
        if should_uninit {
            CoUninitialize();
        }
        res
    }
}

#[cfg(not(windows))]
pub fn reveal_in_explorer(_path: &Path) -> Result<(), String> {
    Ok(())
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

    #[test]
    fn drag_cleanup_only_removes_registered_copies() {
        let temp = tempfile::tempdir().unwrap();
        let copy = temp.path().join("copy.png");
        let original = temp.path().join("original.png");
        std::fs::write(&copy, b"copy").unwrap();
        std::fs::write(&original, b"original").unwrap();
        cleanup_files(&mut vec![copy.clone()]);
        assert!(!copy.exists());
        assert_eq!(std::fs::read(original).unwrap(), b"original");
    }

    #[test]
    fn validates_external_urls_and_detects_drag_temp_paths() {
        assert_eq!(
            safe_external_url("HTTPS://user:secret@example.com/watch?a=1&b=2").as_deref(),
            Some("https://example.com/watch?a=1&b=2")
        );
        assert_eq!(safe_external_url("file:///C:/Windows/win.ini"), None);
        assert_eq!(safe_external_url("javascript:alert(1)"), None);
        assert_eq!(
            safe_external_url(&format!("https://example.com/{}", "a".repeat(2100))),
            None
        );

        let inside = drag_temp_dir().join("clip.png");
        let sibling = std::env::temp_dir().join("shiori-drag-other").join("clip.png");
        assert!(is_drag_temp_path(&inside));
        assert!(!is_drag_temp_path(&sibling));
    }
}
