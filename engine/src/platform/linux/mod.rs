mod dbus;
pub mod desktop;
pub mod dialog;
pub mod media;
mod memory;

use std::path::{Path, PathBuf};

pub use memory::give_back as give_memory_back;

/// Sanguine's folder for what must last: the sign-in, the saved library, the player.
pub fn data_home() -> PathBuf {
    super::home().join(".local/share/sanguine")
}

/// Sanguine's folder for what can be fetched again.
pub fn cache_home() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| super::home().join(".cache")).join("sanguine")
}

/// The command that opens `url` in the person's browser.
pub fn browser(url: &str) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("xdg-open");
    command.arg(url);
    memory::as_set_by_the_computer(&mut command);
    command
}

/// GNOME turns its animations off, and KDE gives them no time.
pub async fn less_motion() -> bool {
    desktop::less_motion().await
}

/// The command that opens `file` in the editor for plain text: what opens CSS is often the browser.
pub async fn editor(file: &Path) -> tokio::process::Command {
    let asked = tokio::process::Command::new("xdg-mime").args(["query", "default", "text/plain"]).stderr(std::process::Stdio::null()).output().await;
    let entry = asked.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let there = |program: &str| std::env::var_os("PATH").is_some_and(|all| std::env::split_paths(&all).any(|dir| dir.join(program).is_file()));
    let mut command = if !entry.is_empty() && there("gtk-launch") {
        let mut c = tokio::process::Command::new("gtk-launch");
        c.arg(entry);
        c
    } else {
        tokio::process::Command::new("xdg-open")
    };
    command.arg(file);
    memory::as_set_by_the_computer(&mut command);
    command
}

/// A command that runs `program` so that the kernel stops it if this program dies.
pub fn tied_to_us(program: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("setpriv");
    command.args(["--pdeathsig", "TERM"]).arg(program);
    command
}

/// Nothing to do: the kernel never leaves the player running without us.
pub async fn stop_left_over(_data: &Path) {}

/// The port the program `pid` listens on for anyone. The player's control socket is for this
/// computer only and is passed over.
pub async fn pairing_port(pid: u32) -> Option<u16> {
    let mine: std::collections::HashSet<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .ok()?
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter_map(|l| l.to_str()?.strip_prefix("socket:[")?.strip_suffix(']').map(String::from))
        .collect();
    listening(&std::fs::read_to_string("/proc/net/tcp").ok()?, &mine)
}

/// The first socket in the kernel's table that listens on every address and is one of `mine`.
fn listening(table: &str, mine: &std::collections::HashSet<String>) -> Option<u16> {
    table.lines().skip(1).find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (ip, port) = f.get(1)?.split_once(':')?;
        (*f.get(3)? == "0A" && ip == "00000000" && mine.contains(*f.get(9)?)).then(|| u16::from_str_radix(port, 16).ok()).flatten()
    })
}

/// This system's name in the notice of a release, its download there, the folder in that, and the programs in the folder.
pub const SYSTEM: &str = "linux-x64";
pub const DOWNLOAD: &str = "sanguine-linux-x64.tar.gz";
/// What the old version is called until the new one has started.
pub const OLD: &str = ".old";
pub const UNPACKED: &str = "Sanguine";
pub const PROGRAMS: [&str; 2] = ["sanguine", "sanguine-engine"];
/// What the engine needs in its own folder to run.
pub const NEEDED_BESIDE: [&str; 0] = [];

/// The folder of the copy that `exe` belongs to, if `packaging/linux/install` made it.
pub fn updatable(exe: &Path) -> Option<PathBuf> {
    let app = data_home().join("app");
    (super::same_folder(exe.parent()?, &app) && cfg!(target_arch = "x86_64")).then_some(app)
}

/// As `apart`, in a scope of its own from the person's systemd. Where that started Sanguine as a service, it ends all that is
/// left of it with the window. The program takes systemd-run's place, and so keeps its pipes and its environment.
pub fn in_own_scope(program: &Path) -> Option<tokio::process::Command> {
    let mut command = super::apart(Path::new("systemd-run"));
    // Named as desktops name the scopes of the apps they start.
    command.args(["--user", "--scope", "--quiet", "--collect", "--slice=app.slice"]);
    command.arg(format!("--unit=app-sanguine-{}.scope", std::process::id())).arg("--").arg(program);
    Some(command)
}

pub fn window_in(app: &Path) -> PathBuf {
    app.join("sanguine")
}

pub fn unpacks(file: &Path, into: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("tar");
    command.arg("-xzf").arg(file).arg("-C").arg(into);
    command
}

/// Zero when `a` and `b` have changed places.
pub fn exchange_flagged(a: &std::ffi::CStr, b: &std::ffi::CStr) -> i32 {
    // SAFETY: two strings that end in a zero and outlive the call.
    unsafe { libc::renameat2(libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_EXCHANGE) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_open_port_of_its_own_process_only() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 11 1\n   1: 00000000:1F91 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 99 1\n   2: 00000000:1F92 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 12 1\n";
        assert_eq!(listening(table, &["11".to_string(), "12".to_string()].into()), Some(0x1F92));
        assert_eq!(listening(table, &["11".to_string()].into()), None);
    }
}
