//! Album and playlist pictures, kept on disk so each is downloaded once. The window asks for one by
//! its address and is told where the file is, or that it has to be downloaded, which it then asks for.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use librespot_core::Session;

use crate::budget::{self, For, Not};
use crate::protocol::Tell;
use crate::{Shared, lock, net, tell};

/// Downloads going on at once.
pub const AT_ONCE: usize = 10;
/// Past this many pictures on disk the oldest are deleted, down to `KEEP`.
const MOST: usize = 2500;
const KEEP: usize = 2000;

pub fn dir() -> PathBuf {
    match crate::elsewhere() {
        Some(data) => data.join("covers"),
        None => crate::platform::cache_home().join("covers"),
    }
}

/// The file a picture is kept in: Spotify's own name for it when that is a plain one, otherwise a
/// number made from the whole address.
fn file_name(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let last = rest.rsplit('/').next().unwrap_or_default();
    if rest.contains('/') && (16..=200).contains(&last.len()) && last.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Some(last.into());
    }
    // FNV-1a, twice over with different starts, is plenty to keep a few thousand addresses apart.
    let mix = |start: u64| url.bytes().fold(start, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    Some(format!("u{:016x}{:016x}", mix(0xcbf2_9ce4_8422_2325), mix(0x8422_2325_cbf2_9ce4)))
}

/// The file the picture at `url` is kept in, whether or not it is there.
pub fn place(url: &str) -> Option<PathBuf> {
    Some(dir().join(file_name(url)?))
}

/// Tells the window where the picture at `url` is, or that it isn't on disk unless it is to `get` it.
/// `key` is the window's own name for the request and comes back unchanged.
pub async fn fetch(shared: Arc<Shared>, key: String, url: String, get: bool) {
    let Some(path) = place(&url) else { return tell(Tell::CoverLost { key }) };
    if path.exists() {
        return tell(Tell::Cover { key, path: path.to_string_lossy().into_owned() });
    }
    if url.starts_with(crate::own_cover::MADE) {
        return tell(Tell::CoverLost { key });
    }
    if !get {
        return tell(Tell::CoverAway { key });
    }
    get_for(&shared, &url, path, Waiting::Window(key)).await;
}

/// One who wants a picture that is being downloaded.
pub enum Waiting {
    /// The window, with its name for the request.
    Window(String),
    /// The system's now-playing panel. It hears nothing when there is no picture.
    #[cfg(any(not(target_os = "linux"), test))]
    Panel(tokio::sync::oneshot::Sender<PathBuf>),
}

/// Downloads the picture at `url` for `who`, or has them wait for a download that is under way: the small and the large copy of
/// one picture are often asked for together.
async fn get_for(shared: &Shared, url: &str, path: PathBuf, who: Waiting) {
    {
        let mut fetching = lock(&shared.fetching);
        if let Some(waiting) = fetching.get_mut(url) {
            return waiting.push(who);
        }
        fetching.insert(url.into(), vec![who]);
    }
    let got = download(shared, url, &path).await;
    if let Err(e) = &got {
        log::warn!("picture {url}: {e}");
    }
    answer(shared, url, got.is_ok().then_some(path), |key| Tell::CoverLost { key });
}

/// Answers all who wait for the picture at `url`, which is at `path` or couldn't be had. The window is told `without` then.
fn answer(shared: &Shared, url: &str, path: Option<PathBuf>, without: fn(String) -> Tell) {
    for who in lock(&shared.fetching).remove(url).unwrap_or_default() {
        match (who, &path) {
            (Waiting::Window(key), Some(path)) => tell(Tell::Cover { key, path: path.to_string_lossy().into_owned() }),
            (Waiting::Window(key), None) => tell(without(key)),
            #[cfg(any(not(target_os = "linux"), test))]
            (Waiting::Panel(tell), Some(path)) => drop(tell.send(path.clone())),
            #[cfg(any(not(target_os = "linux"), test))]
            (Waiting::Panel(_), None) => {}
        }
    }
}

/// Gives the panel the file of the picture at `url`, downloaded first unless it is here.
#[cfg(any(not(target_os = "linux"), test))]
pub async fn give(shared: Arc<Shared>, url: String, panel: tokio::sync::oneshot::Sender<PathBuf>) {
    let Some(path) = place(&url) else { return };
    if path.exists() {
        let _ = panel.send(path);
        return;
    }
    get_for(&shared, &url, path, Waiting::Panel(panel)).await;
}

/// Downloads the picture at `url` ahead of time, unless it is here. Answers whether another one may follow.
pub async fn ahead(shared: &Shared, session: &Session, url: &str) -> bool {
    let Some(path) = place(url) else { return true };
    if path.exists() {
        return true;
    }
    if matches!(budget::may(For::Pointed), Err(Not::Spent(_) | Not::Unseen)) {
        return false;
    }
    if lock(&shared.fetching).contains_key(url) {
        return true;
    }
    // One the window asks for meanwhile waits for this.
    lock(&shared.fetching).insert(url.into(), Vec::new());
    let got = async {
        let _slot = shared.cover_slots.acquire().await?;
        fetch_once(session, url, &path).await
    }
    .await;
    let here = got.is_ok();
    // The window asks again when it is told that there is none.
    answer(shared, url, here.then_some(path), |key| Tell::CoverAway { key });
    here
}

async fn fetch_once(session: &Session, url: &str, path: &std::path::Path) -> Result<(), crate::library::Fail> {
    let (status, bytes) = net::send(session, "GET", url, &[], Vec::new()).await?;
    if status != 200 || bytes.is_empty() {
        return Err(format!("status {status}, {} bytes", bytes.len()).into());
    }
    std::fs::create_dir_all(dir())?;
    // Written beside the file and moved over, so the window never reads half a picture.
    let new = path.with_extension("new");
    std::fs::write(&new, &bytes)?;
    std::fs::rename(new, path)?;
    // A long session would otherwise gather them until the next start.
    static SINCE: AtomicUsize = AtomicUsize::new(0);
    if SINCE.fetch_add(1, Relaxed) % LOOKED_AT_EVERY == LOOKED_AT_EVERY - 1 {
        tokio::task::spawn_blocking(prune);
    }
    Ok(())
}

/// Pictures downloaded from one look at how many there are to the next.
const LOOKED_AT_EVERY: usize = 200;

async fn download(shared: &Shared, url: &str, path: &std::path::Path) -> Result<(), crate::library::Fail> {
    let _slot = shared.cover_slots.acquire().await?;
    let mut last = "no connection to Spotify".to_string();
    for attempt in 0..3 {
        // Pictures are asked for as soon as the saved library shows, before the connection is up.
        let Some(session) = shared.session_soon().await else { break };
        match fetch_once(&session, url, path).await {
            Ok(()) => return Ok(()),
            Err(e) => last = e.to_string(),
        }
        tokio::time::sleep(Duration::from_secs(1 + attempt)).await;
    }
    Err(last.into())
}

/// Deletes the pictures downloaded longest ago once there are too many. Off to the side.
pub fn prune() {
    let Ok(entries) = std::fs::read_dir(dir()) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
    if files.len() <= MOST {
        return;
    }
    files.sort();
    let extra = files.len() - KEEP;
    for (_, path) in files.into_iter().take(extra) {
        let _ = std::fs::remove_file(path);
    }
}

/// The file of the picture at `url`, if it has been downloaded.
pub fn saved(url: &str) -> Option<PathBuf> {
    place(url).filter(|p| p.exists())
}

pub fn clear() {
    let _ = std::fs::remove_dir_all(dir());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_panel_gets_the_picture_that_is_being_downloaded_for_someone_else() {
        let shared = Arc::new(Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50));
        let url = "https://i.scdn.co/image/ab67616d00001e02000000000000000000";
        for path in [Some(PathBuf::from("the picture")), None] {
            lock(&shared.fetching).insert(url.into(), Vec::new());
            let (panel, given) = tokio::sync::oneshot::channel();
            give(shared.clone(), url.into(), panel).await;
            answer(&shared, url, path.clone(), |key| Tell::CoverLost { key });
            assert_eq!(given.await.ok(), path);
        }
    }

    #[test]
    fn pictures_get_safe_and_steady_file_names() {
        assert_eq!(file_name("https://i.scdn.co/image/ab67616d00001e02aabbccddeeff00112233").as_deref(), Some("ab67616d00001e02aabbccddeeff00112233"));
        // Anything that could step out of the folder, or isn't a plain name, becomes a number.
        let odd = file_name("https://example.com/a/../../etc/passwd?x=1").unwrap();
        assert!(odd.len() == 33 && odd.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert_eq!(file_name("https://example.com/a/../../etc/passwd?x=1").unwrap(), odd);
        assert_ne!(file_name("https://example.com/a/short").unwrap(), file_name("https://example.com/b/short").unwrap());
        assert_eq!(file_name("http://i.scdn.co/image/ab67616d00001e02aabbccddeeff00112233"), None);
        assert_eq!(file_name("file:///etc/passwd"), None);
    }
}
