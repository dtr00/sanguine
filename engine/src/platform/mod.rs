//! Everything that differs from one operating system to the next, behind one set of names: where
//! files live, the player's program and download, starting and stopping it, finding its local
//! port, opening a web page, and the desktop's media keys. Each system has a file beside this one.

use std::path::Path;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as os;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as os;

mod input;
#[cfg(any(not(target_os = "linux"), test))]
mod panel;
#[cfg(unix)]
mod unpacked;

pub use input::stdin;
#[cfg(target_os = "linux")]
pub use linux::{desktop, in_own_scope};
#[cfg(target_os = "macos")]
pub use macos::media::run;
pub use os::{DOWNLOAD, NEEDED_BESIDE, OLD, SYSTEM, updatable, window_in};
#[cfg(windows)]
pub use os::{apart, exchange, prepare, replace, restore, run};
pub use os::{cache_home, data_home, give_memory_back, media, pairing_port, stop_left_over, tied_to_us};
#[cfg(unix)]
pub use unpacked::{apart, exchange, prepare, replace, restore};

/// Picking a file, and saying where one goes, with the system's own dialogs.
pub mod dialog {
    use super::os::dialog as own;
    use std::{
        io::Result,
        path::{Path, PathBuf},
    };

    /// Held while one is open. A second would lie over the first, which waits all the same.
    static OPEN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// What a file is picked for.
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Pick {
        Theme,
        Picture,
        Cover,
    }

    impl Pick {
        pub fn title(self) -> &'static str {
            match self {
                Pick::Theme => "Add theme",
                Pick::Picture => "Add picture",
                Pick::Cover => "Change cover",
            }
        }

        /// What files of its kind are called together.
        #[cfg_attr(target_os = "macos", allow(dead_code))]
        pub fn kind(self) -> &'static str {
            if self == Pick::Theme { "Themes" } else { "Pictures" }
        }

        /// How their names end.
        pub fn ends(self) -> &'static [&'static str] {
            match self {
                Pick::Theme => &["sanguine-theme", "zip", "css"],
                Pick::Picture => &["png", "jpg", "jpeg", "gif"],
                // With all that browsers, and so Spotify's app, take for a JPEG.
                Pick::Cover => &["png", "jpg", "jpeg", "jfif", "pjpeg", "pjp", "webp", "gif"],
            }
        }
    }

    /// Has the person pick a file. Nothing when they think better of it, or pick one already.
    pub async fn open(what: Pick) -> Result<Option<PathBuf>> {
        let Ok(_one) = OPEN.try_lock() else { return Ok(None) };
        own::open(what).await
    }

    /// Has the person say where a file goes, which is called `name` unless they say otherwise. It always ends in `end`.
    pub async fn save(title: &str, name: &str, end: &str) -> Result<Option<PathBuf>> {
        let Ok(_one) = OPEN.try_lock() else { return Ok(None) };
        // The dialog asked about the name that was typed. With its ending added it can be that of a file it didn't ask about.
        Ok(own::save(title, name, end).await?.map(|p| if ends_in(&p, end) { p } else { unused(&p, end) }))
    }

    fn ends_in(path: &Path, end: &str) -> bool {
        path.extension().is_some_and(|e| e.eq_ignore_ascii_case(end))
    }

    /// `path` with `end` after it, and a number before that when there is such a file already.
    fn unused(path: &Path, end: &str) -> PathBuf {
        let named = |n: u32| {
            let mut name = path.as_os_str().to_owned();
            name.push(if n == 1 { format!(".{end}") } else { format!(" {n}.{end}") });
            PathBuf::from(name)
        };
        (1..).map(named).find(|p| !p.exists()).unwrap_or_else(|| named(1))
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn a_file_the_dialog_did_not_ask_about_is_left_alone() {
            let dir = std::env::temp_dir().join(format!("sanguine-dialog-tests-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            assert_eq!(super::unused(&dir.join("Night 1.5"), "sanguine-theme"), dir.join("Night 1.5.sanguine-theme"));
            std::fs::write(dir.join("Night.sanguine-theme"), "mine").unwrap();
            assert_eq!(super::unused(&dir.join("Night"), "sanguine-theme"), dir.join("Night 2.sanguine-theme"));
            assert!(super::ends_in(&dir.join("Night.SANGUINE-theme"), "sanguine-theme"));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

/// The same for a desktop Sanguine can't ask or tell anything yet. The settings leave out what these can't do.
#[cfg(not(target_os = "linux"))]
pub mod desktop {
    use crate::protocol::Device;

    pub async fn devices() -> Vec<Device> {
        Vec::new()
    }

    pub async fn watch_look(_tell: impl Fn(bool)) {}

    pub async fn good_time() -> bool {
        true
    }

    pub async fn announce(_song: &crate::protocol::Song, _picture: Option<std::path::PathBuf>, last: u32) -> u32 {
        last
    }

    pub fn at_login() -> Option<&'static str> {
        None
    }

    pub fn set_at_login(_how: &str) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// `apart` is enough elsewhere: only systemd also ends what has left the program's group.
#[cfg(not(target_os = "linux"))]
pub fn in_own_scope(_program: &Path) -> Option<tokio::process::Command> {
    None
}

/// Runs the whole engine. The others have something to do for it first.
#[cfg(target_os = "linux")]
pub fn run(engine: fn()) {
    engine();
}

/// A network card of this computer: its address, and how much of that is the network's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Card {
    pub address: std::net::Ipv4Addr,
    pub mask: std::net::Ipv4Addr,
}

impl Card {
    /// Whether `other` is on the same network.
    pub fn reaches(&self, other: std::net::Ipv4Addr) -> bool {
        let network = |a: std::net::Ipv4Addr| u32::from(a) & u32::from(self.mask);
        network(self.address) == network(other)
    }
}

/// The network cards that are on and can speak to everyone on their network at once. A tunnel can't.
#[cfg(unix)]
pub fn cards() -> Vec<Card> {
    let address = |at: *const libc::sockaddr| {
        // SAFETY: the system says which kind it is, and only this kind is read as such.
        unsafe {
            (!at.is_null() && i32::from((*at).sa_family) == libc::AF_INET)
                .then(|| std::net::Ipv4Addr::from(u32::from_be((*at.cast::<libc::sockaddr_in>()).sin_addr.s_addr)))
        }
    };
    let (mut out, mut first) = (Vec::new(), std::ptr::null_mut());
    // SAFETY: the list is the system's own, read before it is given back.
    unsafe {
        if libc::getifaddrs(&mut first) != 0 {
            return out;
        }
        let mut one = first;
        while let Some(card) = one.as_ref() {
            let is = |flag: libc::c_int| card.ifa_flags as libc::c_int & flag != 0;
            if is(libc::IFF_UP)
                && is(libc::IFF_MULTICAST)
                && !is(libc::IFF_LOOPBACK)
                && !is(libc::IFF_POINTOPOINT)
                && let (Some(address), Some(mask)) = (address(card.ifa_addr), address(card.ifa_netmask))
            {
                out.push(Card { address, mask });
            }
            one = card.ifa_next;
        }
        libc::freeifaddrs(first);
    }
    out
}

/// Windows gives the addresses of all its cards for its own name, without how large their networks are: any private address
/// counts then.
#[cfg(windows)]
pub fn cards() -> Vec<Card> {
    use std::net::{SocketAddr, ToSocketAddrs};
    let Some(name) = std::env::var_os("COMPUTERNAME").and_then(|n| n.into_string().ok()) else { return Vec::new() };
    let all = (name.as_str(), 0).to_socket_addrs().map(Iterator::collect::<Vec<_>>).unwrap_or_default();
    all.into_iter()
        .filter_map(|a| if let SocketAddr::V4(a) = a { Some(*a.ip()) } else { None })
        .map(|address| {
            let mask = match address.octets() {
                [10, ..] => [255, 0, 0, 0],
                [172, ..] => [255, 240, 0, 0],
                _ => [255, 255, 0, 0],
            };
            Card { address, mask: mask.into() }
        })
        .collect()
}

/// The player's program, as its file is called here.
pub const PLAYER: &str = if cfg!(windows) { "soloist.exe" } else { "soloist" };

/// Where Spotify offers its player for this kind of computer, and the name of the file there.
/// Spotify asks that it be downloaded from them, not passed on.
pub fn player_download() -> Option<(String, &'static str)> {
    let file = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "soloist_release_x86_64.tar.gz",
        ("linux", "aarch64") => "soloist_release_arm64.tar.gz",
        ("linux", "arm") => "soloist_release_arm32.tar.gz",
        ("macos", "aarch64") => "soloist_release_osx_arm64.tar.gz",
        ("windows", "x86_64") => "soloist_release_windows_x86_64.zip",
        _ => return None,
    };
    Some((format!("https://soloist-builds.spotifycdn.com/{file}"), file))
}

/// Lets only this user into `dir`, which holds a sign-in. On Windows a profile's folders already
/// belong to their user alone.
pub fn make_private(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A helper program run out of sight: on Windows it would otherwise flash a console window. It gets no pipe to the window, which
/// would think the engine there for as long as another program held one.
pub fn quiet(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// Whether both are the same folder, however they are written: a home folder may be reached through a link.
#[cfg(not(target_os = "macos"))]
fn same_folder(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Opens a web page. Answers whether that seems to have worked: a command still running after a few
/// seconds has become the browser itself.
pub async fn open_in_browser(url: &str) -> bool {
    use std::process::Stdio;
    let Ok(mut child) = os::browser(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false };
    match tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await {
        Ok(ended) => ended.is_ok_and(|s| s.success()),
        Err(_) => true,
    }
}

/// Opens a file in the program the person writes text with. Answers whether one was found.
pub async fn edit_text(file: &Path) -> bool {
    use std::process::Stdio;
    let Ok(mut child) = os::editor(file).await.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false };
    match tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await {
        Ok(ended) => ended.is_ok_and(|s| s.success()),
        // It is the editor itself.
        Err(_) => true,
    }
}

/// Whether the person has asked their desktop for less motion. Where it doesn't say, they haven't.
pub async fn less_motion() -> bool {
    let asked = tokio::time::timeout(std::time::Duration::from_secs(3), os::less_motion());
    asked.await.unwrap_or(false)
}

/// Stops a running player. Where a program can be asked, it gets a moment to save what it wants to
/// first; Windows has no such way for one without a window.
pub async fn stop(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        ask_to_stop(pid);
        if tokio::time::timeout(std::time::Duration::from_secs(3), child.wait()).await.is_ok() {
            return;
        }
    }
    let _ = child.kill().await;
}

#[cfg(unix)]
fn ask_to_stop(pid: u32) {
    let _ = std::process::Command::new("kill").args(["-TERM", &pid.to_string()]).status();
}

/// The process number the player last wrote in its folder.
#[cfg(any(target_os = "macos", windows))]
fn last_player(data: &Path) -> Option<u32> {
    std::fs::read_to_string(data.join("soloist.pid")).ok()?.trim().parse().ok()
}

#[cfg(unix)]
fn home() -> std::path::PathBuf {
    std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default()
}

/// The port a program listens on for anyone, from the list `lsof -nP -a -p <pid> -iTCP
/// -sTCP:LISTEN` prints on macOS. The player's control socket is for this computer only and is
/// passed over.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn port_from_lsof(list: &str) -> Option<u16> {
    list.lines().filter(|l| l.contains("(LISTEN)")).find_map(|line| {
        let name = line.split_whitespace().rev().nth(1)?;
        let (host, port) = name.rsplit_once(':')?;
        (host == "*").then(|| port.parse().ok()).flatten()
    })
}

/// The same from the list `netstat -ano -p TCP` prints on Windows, for the program `pid`. Windows
/// translates the state column, so a listening socket is known by having nobody at the other end.
#[cfg_attr(not(windows), allow(dead_code))]
fn port_from_netstat(list: &str, pid: u32) -> Option<u16> {
    list.lines().find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        let [proto, local, remote, _, owner] = f[..] else { return None };
        let (host, port) = local.rsplit_once(':')?;
        (proto == "TCP" && host == "0.0.0.0" && remote == "0.0.0.0:0" && owner.parse() == Ok(pid)).then(|| port.parse().ok()).flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On Windows a program started any other way than by `quiet` flashes a terminal.
    #[test]
    fn every_program_is_started_out_of_sight() {
        fn look(folder: &Path, loud: &mut Vec<String>) {
            for file in std::fs::read_dir(folder).unwrap().map(|f| f.unwrap().path()) {
                let name = file.file_name().unwrap().to_string_lossy().into_owned();
                if file.is_dir() {
                    if name != "linux" {
                        look(&file, loud);
                    }
                } else if name != "macos.rs" && !file.ends_with("platform/mod.rs") && std::fs::read_to_string(&file).unwrap().contains("Command::new") {
                    loud.push(name);
                }
            }
        }
        let mut loud = Vec::new();
        look(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut loud);
        assert_eq!(loud, Vec::<String>::new());
    }

    #[test]
    fn the_open_port_is_read_from_each_systems_list() {
        let lsof = "COMMAND   PID USER   FD   TYPE DEVICE SIZE/OFF NODE NAME\nsoloist 4242 me   21u  IPv4 0x1 0t0  TCP 127.0.0.1:41369 (LISTEN)\nsoloist 4242 me   23u  IPv4 0x2 0t0  TCP *:53211 (LISTEN)\n";
        assert_eq!(port_from_lsof(lsof), Some(53211));
        assert_eq!(port_from_lsof("COMMAND PID\nsoloist 1 me 2u IPv4 0x1 0t0 TCP 127.0.0.1:9 (LISTEN)\n"), None);
        let netstat = "\nActive Connections\n\n  Proto  Local Address          Foreign Address        State           PID\n  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       1100\n  TCP    127.0.0.1:41369        0.0.0.0:0              LISTENING       4242\n  TCP    0.0.0.0:53211          0.0.0.0:0              LISTENING       4242\n  TCP    10.0.0.2:50000         1.2.3.4:443            ESTABLISHED     4242\n";
        assert_eq!(port_from_netstat(netstat, 4242), Some(53211));
        assert_eq!(port_from_netstat(netstat, 7), None);
        assert_eq!(port_from_netstat(&netstat.replace("LISTENING", "ABHÖREN"), 4242), Some(53211));
    }

    #[test]
    fn there_is_a_player_for_this_computer() {
        let (url, file) = player_download().expect("the tests run where Sanguine is meant to");
        assert!(url.starts_with("https://soloist-builds.spotifycdn.com/") && url.ends_with(file));
        assert_eq!(PLAYER.ends_with(".exe"), cfg!(windows));
    }
}
