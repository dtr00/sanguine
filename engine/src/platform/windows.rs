//! Windows. Written from Microsoft's and Spotify's documentation and built by the project's checks,
//! but not yet run on Windows.

use std::path::{Path, PathBuf};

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

/// Media keys and the now-playing panel are not hooked up on Windows yet.
pub mod media {
    use tokio::sync::{mpsc::UnboundedSender, watch};

    use crate::protocol::{Ask, Player};

    pub fn start(_news: watch::Receiver<Player>, _keys: UnboundedSender<Ask>) {}
}

/// This system's name in the notice of a release, and its download there: the installer.
pub const SYSTEM: &str = "windows-x64";
pub const DOWNLOAD: &str = "sanguine-windows-x64-setup.exe";
/// The installer unpacks what is in it by itself.
pub const UNPACKED: &str = "";
pub const PROGRAMS: [&str; 0] = [];
/// What the engine needs in its own folder to run.
pub const NEEDED_BESIDE: [&str; 1] = ["vcruntime140.dll"];

const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// The folder of the copy that `exe` belongs to, if the installer put it there.
pub fn updatable(exe: &Path) -> Option<PathBuf> {
    let app = local_app_data().join("Programs").join("Sanguine");
    (exe.parent()? == app && app.join("uninstall.exe").exists()).then_some(app)
}

pub fn window_in(app: &Path) -> PathBuf {
    app.join("sanguine.exe")
}

pub fn unpacks(_file: &Path, _into: &Path) -> tokio::process::Command {
    unreachable!("the installer unpacks itself")
}

const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// The part of Windows' `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` that is read here, and the rest of its 144 bytes.
#[repr(C, align(8))]
struct JobLimits {
    times: [i64; 2],
    flags: u32,
    rest: [u8; 124],
}

const EXTENDED_LIMITS: i32 = 9;
const MAY_LEAVE: u32 = 0x800;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryInformationJobObject(job: *mut std::ffi::c_void, what: i32, into: *mut JobLimits, size: u32, got: *mut u32) -> i32;
}

/// The limits of the job this program is in, if it is in one. The window puts the engine in a job that ends with the window,
/// and all that the engine starts is in there, too.
fn job_limits() -> Option<u32> {
    let mut limits = JobLimits { times: [0; 2], flags: 0, rest: [0; 124] };
    // SAFETY: a structure of the size Windows writes, for the job of this program (no handle), and nothing else is kept.
    let ok = unsafe { QueryInformationJobObject(std::ptr::null_mut(), EXTENDED_LIMITS, &mut limits, size_of::<JobLimits>() as u32, std::ptr::null_mut()) };
    (ok != 0).then_some(limits.flags)
}

/// A command for a program that goes on by itself when this one and its window end, without a terminal.
pub fn apart(program: &Path) -> tokio::process::Command {
    let mut command = super::quiet(program);
    let job = job_limits();
    log::info!("the job's limits: {job:x?}");
    let leave = if job.is_some_and(|flags| flags & MAY_LEAVE != 0) { CREATE_BREAKAWAY_FROM_JOB } else { 0 };
    command.creation_flags(super::CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | leave);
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

/// Puts the old version back, and says so under Installed apps, too.
pub async fn restore(place: &crate::update::Place) -> Result<(), crate::update::Fault> {
    place.back()?;
    let version = crate::update::ours().to_string();
    let entry = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Sanguine";
    let _ = super::quiet("reg").args(["add", entry, "/v", "DisplayVersion", "/d", &version, "/f"]).status().await;
    Ok(())
}
