//! Windows' dialogs for picking a file. Each runs on a thread of its own, as it keeps the thread until it is closed.

use std::io;
use std::path::PathBuf;

use super::super::dialog::Pick;
use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOLDERID_Pictures, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FileOpenDialog, FileSaveDialog, IFileDialog, IShellItem, KF_FLAG_DEFAULT,
    SHGetKnownFolderItem, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::{GUID, HRESULT, HSTRING, PCWSTR};

/// The name under which Windows keeps where pictures were picked last. Any will do, as long as it stays the same.
const PICTURES: GUID = GUID::from_u128(0x6f0c2b1e_4b7d_4c0e_9a53_2d1f8e5a7c94);

pub async fn open(what: Pick) -> io::Result<Option<PathBuf>> {
    let patterns = what.ends().iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(";");
    show(what.title().into(), None, what.kind(), patterns, String::new(), what == Pick::Picture).await
}

pub async fn save(title: &str, name: &str, end: &str) -> io::Result<Option<PathBuf>> {
    show(title.into(), Some(name.into()), "Theme", format!("*.{end}"), end.into(), false).await
}

async fn show(title: String, name: Option<String>, kind: &'static str, patterns: String, end: String, pictures: bool) -> io::Result<Option<PathBuf>> {
    let (tell, told) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        // SAFETY: plain calls on a thread of its own, which is left as it was found.
        let done = unsafe {
            let began = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let done = picked(&title, name.as_deref(), kind, &patterns, &end, pictures);
            if began.is_ok() {
                CoUninitialize();
            }
            done
        };
        let _ = tell.send(done);
    });
    match told.await.map_err(|_| io::ErrorKind::BrokenPipe)? {
        Ok(path) => Ok(Some(path)),
        Err(e) if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(None),
        Err(e) => Err(io::Error::other(e)),
    }
}

unsafe fn picked(title: &str, name: Option<&str>, kind: &str, patterns: &str, end: &str, pictures: bool) -> windows::core::Result<PathBuf> {
    let (title, kind, patterns, end) = (HSTRING::from(title), HSTRING::from(kind), HSTRING::from(patterns), HSTRING::from(end));
    // SAFETY: every string lives until the dialog is closed, and what Windows hands over is freed once.
    unsafe {
        let dialog: IFileDialog = CoCreateInstance(if name.is_some() { &FileSaveDialog } else { &FileOpenDialog }, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(&title)?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(kind.as_ptr()), pszSpec: PCWSTR(patterns.as_ptr()) }])?;
        if let Some(name) = name {
            dialog.SetFileName(&HSTRING::from(name))?;
            dialog.SetDefaultExtension(&end)?;
        }
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | if name.is_some() { FOS_OVERWRITEPROMPT } else { FOS_FILEMUSTEXIST })?;
        if pictures {
            // Windows remembers one folder for a whole program, and themes come from elsewhere than pictures.
            dialog.SetClientGuid(&PICTURES)?;
            if let Ok(folder) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None) {
                dialog.SetDefaultFolder(&folder)?;
            }
        }
        // Over Sanguine's window, which was just clicked.
        dialog.Show(Some(GetForegroundWindow()))?;
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        text.map(PathBuf::from).map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
    }
}
