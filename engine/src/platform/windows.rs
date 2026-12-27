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
