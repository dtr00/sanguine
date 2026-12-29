//! Windows. Written from Microsoft's and Spotify's documentation and built by the project's checks,
//! but not yet run on Windows.

use std::path::{Path, PathBuf};

pub mod dialog;
pub mod media;

fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default().join("AppData").join("Local"))
}

pub fn data_home() -> PathBuf {
    local_app_data().join("Sanguine")
}

pub fn cache_home() -> PathBuf {
    data_home().join("cache")
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetProcessHeap() -> *mut std::ffi::c_void;
    fn HeapCompact(heap: *mut std::ffi::c_void, flags: u32) -> usize;
    fn SetHandleInformation(object: *mut std::ffi::c_void, which: u32, flags: u32) -> i32;
}

/// Runs the whole engine, once no other program can hold its pipes.
pub fn run(engine: fn()) {
    keep_pipes();
    engine();
}

/// Keeps the pipes to the window from every program the engine starts. Windows passes them on to each otherwise, and the window
/// learns that the engine ended only when nobody holds them any more: a player that outlived it kept the window from starting
/// another one.
fn keep_pipes() {
    use std::os::windows::io::AsRawHandle as _;
    const HANDLE_FLAG_INHERIT: u32 = 1;
    for pipe in [std::io::stdin().as_raw_handle(), std::io::stdout().as_raw_handle()] {
        // SAFETY: a plain call on the program's own handles, which fails harmlessly for one that isn't there.
        unsafe { SetHandleInformation(pipe, HANDLE_FLAG_INHERIT, 0) };
    }
}

/// Hands the memory the allocator holds but nothing uses back to the system: Rust allocates from the
/// process's own heap, which gives up its large free blocks when asked.
pub fn give_memory_back() {
    unsafe {
        HeapCompact(GetProcessHeap(), 0);
    }
}

/// The command that opens `url` in the person's browser. Handed to Windows itself rather than to a shell, so
/// nothing in the address is read as a command.
pub fn browser(url: &str) -> tokio::process::Command {
    let mut command = super::quiet("rundll32");
    command.args(["url.dll,FileProtocolHandler", url]);
    command
}

/// "Animation effects" under Accessibility, turned off.
pub async fn less_motion() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut on = windows::core::BOOL(1);
    // SAFETY: Windows writes one BOOL to the place it is given.
    let asked = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&raw mut on).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    asked.is_ok() && !on.as_bool()
}

/// The command that opens `file` in the editor every Windows has. What opens CSS is often the browser.
pub async fn editor(file: &Path) -> tokio::process::Command {
    let mut command = super::quiet("notepad.exe");
    command.arg(file);
    command
}

/// Started out of sight. Windows can tie a program's life to ours with a job object, which isn't
/// done yet, so one left behind is stopped at the next start (`stop_left_over`).
pub fn tied_to_us(program: &Path) -> tokio::process::Command {
    super::quiet(program)
}

/// Stops a player that outlived a crashed engine. Another program may have its number by now, so
/// the name behind it is checked first.
pub async fn stop_left_over(data: &Path) {
    let Some(pid) = super::last_player(data) else { return };
    let filter = format!("PID eq {pid}");
    let found = super::quiet("tasklist").args(["/FI", &filter, "/FO", "CSV", "/NH"]).output().await;
    if found.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).to_lowercase().contains("soloist.exe")) {
        let _ = super::quiet("taskkill").args(["/PID", &pid.to_string(), "/F"]).status().await;
    }
}

pub async fn pairing_port(pid: u32) -> Option<u16> {
    let list = super::quiet("netstat").args(["-ano", "-p", "TCP"]).output().await.ok()?;
    super::port_from_netstat(&String::from_utf8_lossy(&list.stdout), pid)
}

/// This system's name in the notice of a release, and its download there: the installer.
pub const SYSTEM: &str = "windows-x64";
pub const DOWNLOAD: &str = "sanguine-windows-x64-setup.exe";
/// What the old version is called until the new one has started. The installer has a use of its own for `.old`.
pub const OLD: &str = ".before";
/// What the engine needs in its own folder to run.
pub const NEEDED_BESIDE: [&str; 1] = ["vcruntime140.dll"];

const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// The folder of the copy that `exe` belongs to, if the installer put it there.
pub fn updatable(exe: &Path) -> Option<PathBuf> {
    let app = local_app_data().join("Programs").join("Sanguine");
    (super::same_folder(exe.parent()?, &app) && app.join("uninstall.exe").exists()).then_some(app)
}

pub fn window_in(app: &Path) -> PathBuf {
    app.join("sanguine.exe")
}

/// The installer unpacks what is in it by itself.
pub async fn prepare(_place: &crate::update::Place, _file: &Path) -> Result<(), crate::update::Fault> {
    Ok(())
}

/// Windows can't have two folders change places in one step.
pub fn exchange(_a: &Path, _b: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// A command for a program that goes on by itself when this one ends, without a terminal.
pub fn apart(program: &Path) -> tokio::process::Command {
    let mut command = super::quiet(program);
    command.creation_flags(super::CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    command
}

/// How long the installer may take. It needs about a second.
const INSTALLER_PATIENCE: std::time::Duration = std::time::Duration::from_secs(60);

/// Keeps a copy of the old version and runs the installer unseen, which closes what is still open of it.
pub async fn replace(place: &crate::update::Place, download: &Path) -> Result<(), crate::update::Fault> {
    place.keep()?;
    let ended = tokio::time::timeout(INSTALLER_PATIENCE, super::quiet(download).arg("/S").kill_on_drop(true).status()).await;
    match ended {
        Ok(Ok(code)) if code.success() => Ok(()),
        ended => {
            log::warn!("update: the installer gave up: {ended:?}");
            place.untouched()?;
            Err(crate::update::Fault::Installer)
        }
    }
}

/// As long as the installer waits for Sanguine to end.
const RESTORE_TRIES: u32 = 60;

/// Puts the old version back, and says so under Installed apps, too.
pub async fn restore(place: &crate::update::Place) -> Result<(), crate::update::Fault> {
    // Windows moves no folder in use, and the new version's engine may still be ending.
    let mut tries = 0;
    while let Err(fault) = place.back() {
        tries += 1;
        if tries == RESTORE_TRIES {
            return Err(fault);
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let version = crate::update::ours().to_string();
    let entry = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Sanguine";
    let _ = super::quiet("reg").args(["add", entry, "/v", "DisplayVersion", "/d", &version, "/f"]).status().await;
    Ok(())
}
