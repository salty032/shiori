use std::path::{Path, PathBuf};

/// Opens a native Windows folder-picker dialog (`IFileOpenDialog` with `FOS_PICKFOLDERS`),
/// optionally parented to `owner_hwnd` so it stays cleanly above the Shiori main window
/// (matching `app/src/main/system/dialogs.ts` `showOpenDialogOver`).
///
/// Runs on a dedicated, non-pooled OS thread so `CoInitializeEx(COINIT_APARTMENTTHREADED)`
/// always succeeds (Tokio `spawn_blocking` threads may already be initialized as MTA by WGC/WinRT,
/// which would cause `RPC_E_CHANGED_MODE` and break Common Item Dialogs).
#[cfg(windows)]
pub fn pick_folder_dialog(
    title: &str,
    default_dir: Option<&Path>,
    owner_hwnd: Option<isize>,
) -> Option<PathBuf> {
    let title_owned = title.to_string();
    let default_owned = default_dir.map(Path::to_path_buf);
    std::thread::Builder::new()
        .name("shiori-folder-dialog".to_string())
        .spawn(move || pick_folder_dialog_sta(&title_owned, default_owned.as_deref(), owner_hwnd))
        .ok()?
        .join()
        .ok()?
}

#[cfg(windows)]
fn pick_folder_dialog_sta(
    title: &str,
    default_dir: Option<&Path>,
    owner_hwnd: Option<isize>,
) -> Option<PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
        FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
    };
    use windows_core::HSTRING;

    unsafe {
        let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = com_hr.is_ok();

        let result = (|| -> Option<PathBuf> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
            let opts = dialog.GetOptions().ok()?;
            dialog
                .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
                .ok()?;

            let title_w = HSTRING::from(title);
            let _ = dialog.SetTitle(&title_w);

            if let Some(dir) = default_dir {
                if dir.is_dir() {
                    let dir_w = HSTRING::from(dir.as_os_str());
                    if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&dir_w, None) {
                        let _ = dialog.SetDefaultFolder(&item);
                        let _ = dialog.SetFolder(&item);
                    }
                }
            }

            let hwnd = owner_hwnd
                .filter(|&h| h != 0)
                .map(|h| HWND(h as *mut core::ffi::c_void));

            if dialog.Show(hwnd).is_err() {
                return None;
            }
            let item = dialog.GetResult().ok()?;
            let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let path_str = pwstr.to_string().ok();
            CoTaskMemFree(Some(pwstr.0 as *const core::ffi::c_void));
            path_str.map(PathBuf::from)
        })();

        if should_uninit {
            CoUninitialize();
        }
        result
    }
}

#[cfg(not(windows))]
pub fn pick_folder_dialog(
    _title: &str,
    _default_dir: Option<&Path>,
    _owner_hwnd: Option<isize>,
) -> Option<PathBuf> {
    None
}
