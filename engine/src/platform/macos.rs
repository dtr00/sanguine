//! macOS. Written from Apple's and Spotify's documentation and built by the project's checks, but
//! not yet run on a Mac.

use std::path::{Path, PathBuf};

pub mod dialog;
pub mod media;

pub fn data_home() -> PathBuf {
    super::home().join("Library/Application Support/Sanguine")
}

pub fn cache_home() -> PathBuf {
    super::home().join("Library/Caches/Sanguine")
}

unsafe extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
}

/// Hands the memory the allocator holds but nothing uses back to the system: every zone, as much as there is.
pub fn give_memory_back() {
    unsafe {
        malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
    }
}

/// The command that opens `url` in the person's browser.
pub fn browser(url: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("open");
    command.arg(url);
    command
}

/// "Reduce motion" under Accessibility.
pub async fn less_motion() -> bool {
    let said = super::quiet("defaults")
        .args(["read", "com.apple.universalaccess", "reduceMotion"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .await;
    said.is_ok_and(|o| o.stdout.trim_ascii() == b"1")
}

/// The command that opens `file` in the editor for plain text.
pub async fn editor(file: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("open");
    command.arg("-t").arg(file);
    command
}

/// macOS has no way to tie a program's life to ours, so one left behind is stopped at the next
/// start (`stop_left_over`).
pub fn tied_to_us(program: &Path) -> tokio::process::Command {
    tokio::process::Command::new(program)
}

/// Stops a player that outlived a crashed engine. Another program may have its number by now, so
/// the name behind it is checked first.
pub async fn stop_left_over(data: &Path) {
    let Some(pid) = super::last_player(data) else { return };
    let name = super::quiet("ps").args(["-p", &pid.to_string(), "-o", "comm="]).output().await;
    if name.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim().ends_with("soloist")) {
        super::ask_to_stop(pid);
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

pub async fn pairing_port(pid: u32) -> Option<u16> {
    let list = super::quiet("lsof").args(["-nP", "-a", "-p", &pid.to_string(), "-iTCP", "-sTCP:LISTEN"]).output().await.ok()?;
    super::port_from_lsof(&String::from_utf8_lossy(&list.stdout))
}

/// This system's name in the notice of a release, its download there, the app in that, and the programs in the app.
pub const SYSTEM: &str = "macos-arm64";
pub const DOWNLOAD: &str = "sanguine-macos-arm64.zip";
/// What the old version is called until the new one has started.
pub const OLD: &str = ".old";
pub const UNPACKED: &str = "Sanguine/Sanguine.app";
pub const PROGRAMS: [&str; 2] = ["Contents/MacOS/sanguine", "Contents/MacOS/sanguine-engine"];
/// What the engine needs in its own folder to run.
pub const NEEDED_BESIDE: [&str; 0] = [];

/// The app that `exe` belongs to, where it can be replaced. One opened straight from a download runs from a hidden copy that
/// can't be.
pub fn updatable(exe: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt as _;
    let app = exe.parent()?.parent()?.parent()?;
    let is_app = app.extension().is_some_and(|e| e == "app") && exe.starts_with(app.join("Contents/MacOS"));
    if !is_app || !cfg!(target_arch = "aarch64") || app.components().any(|c| c.as_os_str() == "AppTranslocation") {
        return None;
    }
    let folder = std::ffi::CString::new(app.parent()?.as_os_str().as_bytes()).ok()?;
    // SAFETY: a string that ends in a zero and outlives the call.
    let ours = unsafe { libc::access(folder.as_ptr(), libc::W_OK) } == 0;
    ours.then(|| app.to_owned())
}

pub fn window_in(app: &Path) -> PathBuf {
    app.join("Contents/MacOS/sanguine")
}

pub fn unpacks(file: &Path, into: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("ditto");
    command.arg("-xk").arg(file).arg(into);
    command
}

/// Zero when `a` and `b` have changed places.
pub fn exchange_flagged(a: &std::ffi::CStr, b: &std::ffi::CStr) -> i32 {
    // SAFETY: two strings that end in a zero and outlive the call.
    unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) }
}
