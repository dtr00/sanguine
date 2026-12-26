//! macOS. Written from Apple's and Spotify's documentation and built by the project's checks, but
//! not yet run on a Mac.

use std::path::{Path, PathBuf};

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

/// Media keys and the now-playing panel are not hooked up on macOS yet.
pub mod media {
    use tokio::sync::{mpsc::UnboundedSender, watch};

    use crate::protocol::{Ask, Player};

    pub fn start(_news: watch::Receiver<Player>, _keys: UnboundedSender<Ask>) {}
}
