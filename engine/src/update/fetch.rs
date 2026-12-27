//! Fetching a file of a release, and proving that it is the one the notice speaks of.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use super::Fault;
use super::notice::Download;

/// Only over a secure line. Tests and rehearsals have a server of their own on this computer.
const LINES: &str = if cfg!(any(test, feature = "update-rehearsal")) { "=http" } else { "=https" };

/// How often the window hears how much has come.
const SAY_EVERY: Duration = Duration::from_millis(100);

fn curl() -> tokio::process::Command {
    let mut curl = crate::platform::quiet("curl");
    curl.args(["-fsS", "--proto", LINES, "--connect-timeout", "15", "-A", "Sanguine"]);
    curl
}

/// Where the server says that `url` really is, if it is somewhere else. It takes a single small request.
pub async fn leads_to(url: &str) -> Result<Option<String>, Fault> {
    let ended = curl().args(["-I", "--max-time", "30", "-w", "\n%{redirect_url}"]).arg(url).stdin(Stdio::null()).kill_on_drop(true).output().await;
    let ended = ended.map_err(|e| {
        log::warn!("update: curl doesn't start: {e}");
        Fault::Unknown
    })?;
    if !ended.status.success() {
        log::info!("update: {url} says nothing: {} {}", ended.status, String::from_utf8_lossy(&ended.stderr).trim());
        return Err(fault_of(ended.status.code(), false, Path::new(url)));
    }
    let said = String::from_utf8_lossy(&ended.stdout);
    Ok(said.lines().last().map(str::trim).filter(|to| !to.is_empty()).map(str::to_owned))
}

/// Saves what is at `url` as `to`, at most `most` bytes, and says every now and then how many have come. The server learns
/// nothing of the person, and nothing of this version.
pub async fn get(url: &str, to: &Path, most: u64, mut come: impl FnMut(u64)) -> Result<(), Fault> {
    // What an earlier try left would count as having come.
    let _ = std::fs::remove_file(to);
    let mut curl = curl();
    curl.args(["-L", "--proto-redir", LINES, "--speed-limit", "1000", "--speed-time", "30"]);
    curl.args(["--max-filesize", &most.to_string(), "-o"]).arg(to).arg(url);
    let mut curl = curl.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(|e| {
        log::warn!("update: curl doesn't start: {e}");
        Fault::Unknown
    })?;
    let ended = loop {
        tokio::select! {
            ended = curl.wait() => break ended,
            () = tokio::time::sleep(SAY_EVERY) => come(std::fs::metadata(to).map_or(0, |m| m.len())),
        }
    };
    let code = ended.ok().and_then(|e| e.code());
    if code == Some(0) {
        return Ok(());
    }
    let mut said = String::new();
    if let Some(mut err) = curl.stderr.take() {
        let _ = tokio::io::AsyncReadExt::read_to_string(&mut err, &mut said).await;
    }
    log::warn!("update: {url} didn't come: {code:?} {}", said.trim());
    let begun = std::fs::metadata(to).is_ok_and(|m| m.len() > 0);
    Err(fault_of(code, begun, to))
}

/// What curl's exit code means for the person. `begun` is whether some of the file had come.
fn fault_of(code: Option<i32>, begun: bool, to: &Path) -> Fault {
    match code {
        // No name could be looked up: that takes no more than a line to the internet.
        Some(5 | 6) => Fault::Offline,
        Some(18 | 28 | 55 | 56 | 92) if begun => Fault::Broken,
        Some(7 | 18 | 22 | 28 | 35 | 47 | 52 | 55 | 56 | 92) => Fault::Silent,
        Some(23) => fault_of_writing(to),
        // Larger than the notice said.
        Some(63) => Fault::Untrusted,
        _ => Fault::Unknown,
    }
}

/// Why nothing can be written to `to`: its folder doesn't let us, or there is no more room.
fn fault_of_writing(to: &Path) -> Fault {
    let probe = to.with_extension("probe");
    let may = std::fs::write(&probe, b"");
    let _ = std::fs::remove_file(&probe);
    match may {
        Err(e) if matches!(e.kind(), std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem | std::io::ErrorKind::NotFound) => {
            Fault::Locked
        }
        _ => Fault::Full,
    }
}

/// What went wrong when a file of ours couldn't be written, moved or read.
pub fn fault_of_disk(e: &std::io::Error) -> Fault {
    use std::io::ErrorKind::{PermissionDenied, QuotaExceeded, ReadOnlyFilesystem, StorageFull};
    log::warn!("update: {e}");
    match e.kind() {
        StorageFull | QuotaExceeded => Fault::Full,
        PermissionDenied | ReadOnlyFilesystem => Fault::Locked,
        _ => Fault::Unknown,
    }
}

/// Whether `file` is what `want` says, to the byte.
pub fn prove(file: &Path, want: &Download) -> Result<(), Fault> {
    use sha2::Digest as _;
    use std::io::Read as _;
    let mut from = std::fs::File::open(file).map_err(|e| fault_of_disk(&e))?;
    let (mut sum, mut size, mut part) = (sha2::Sha256::new(), 0, vec![0; 64 << 10]);
    loop {
        let n = from.read(&mut part).map_err(|e| fault_of_disk(&e))?;
        if n == 0 {
            break;
        }
        sum.update(&part[..n]);
        size += n as u64;
    }
    let sum = sum.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>();
    if size == want.size && sum.eq_ignore_ascii_case(&want.sha256) { Ok(()) } else { Err(Fault::Untrusted) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A server that answers once with `answer`, and then says what it was asked.
    async fn serve(answer: Vec<u8>) -> (String, tokio::task::JoinHandle<String>) {
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/file", door.local_addr().unwrap());
        let asked = tokio::spawn(async move {
            let (mut line, _) = door.accept().await.unwrap();
            let mut ask = vec![0; 4096];
            let n = line.read(&mut ask).await.unwrap();
            line.write_all(&answer).await.unwrap();
            String::from_utf8_lossy(&ask[..n]).into_owned()
        });
        (url, asked)
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sanguine-fetch-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn a_file_comes_whole_and_the_server_learns_nothing() {
        let to = folder("whole").join("file");
        let (url, asked) = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_vec()).await;
        get(&url, &to, 100, |_| ()).await.unwrap();
        let sum = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert_eq!(prove(&to, &Download { size: 5, sha256: sum.into() }), Ok(()));
        assert_eq!(prove(&to, &Download { size: 6, sha256: sum.into() }), Err(Fault::Untrusted));
        assert_eq!(prove(&to, &Download { size: 5, sha256: sum.replace('2', "3") }), Err(Fault::Untrusted));
        let asked = asked.await.unwrap();
        let mut heads: Vec<&str> = asked.lines().skip(1).filter(|l| !l.is_empty()).collect();
        heads.retain(|l| !l.starts_with("Host:"));
        assert_eq!(heads, ["User-Agent: Sanguine", "Accept: */*"]);
    }

    #[tokio::test]
    async fn a_server_is_asked_where_a_file_is_without_going_there() {
        let (url, asked) =
            serve(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/download/v9.9.9/file\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()).await;
        assert_eq!(leads_to(&url).await, Ok(Some("http://127.0.0.1:1/download/v9.9.9/file".into())));
        assert!(asked.await.unwrap().starts_with("HEAD "));
        let (url, _) = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()).await;
        assert_eq!(leads_to(&url).await, Ok(None));
        let (url, _) = serve(b"HTTP/1.1 404 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()).await;
        assert_eq!(leads_to(&url).await, Err(Fault::Silent));
    }

    #[tokio::test]
    async fn what_goes_wrong_is_told_apart() {
        let dir = folder("wrong");
        let (url, _) = serve(b"HTTP/1.1 503 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()).await;
        assert_eq!(get(&url, &dir.join("a"), 100, |_| ()).await, Err(Fault::Silent));
        // It stops in the middle.
        let (url, _) = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\nhello".to_vec()).await;
        assert_eq!(get(&url, &dir.join("b"), 100, |_| ()).await, Err(Fault::Broken));
        let (url, _) = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\nConnection: close\r\n\r\nhello".to_vec()).await;
        assert_eq!(get(&url, &dir.join("c"), 100, |_| ()).await, Err(Fault::Untrusted));
        // It stops before the first byte, though an earlier try left some.
        std::fs::write(dir.join("left"), "some").unwrap();
        let (url, _) = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\nConnection: close\r\n\r\n".to_vec()).await;
        assert_eq!(get(&url, &dir.join("left"), 100, |_| ()).await, Err(Fault::Silent));
        // Nobody listens there any more.
        let door = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", door.local_addr().unwrap());
        drop(door);
        assert_eq!(get(&url, &dir.join("d"), 100, |_| ()).await, Err(Fault::Silent));
        assert_eq!(get("http://nowhere.invalid/", &dir.join("e"), 100, |_| ()).await, Err(Fault::Offline));
        let (url, _) = serve(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello".to_vec()).await;
        assert_eq!(get(&url, &dir.join("missing/f"), 100, |_| ()).await, Err(Fault::Locked));
        // Any other kind of line is refused.
        assert_eq!(get("file:///etc/hostname", &dir.join("g"), 100, |_| ()).await, Err(Fault::Unknown));
    }
}
