//! Finds a newer version of Sanguine and puts it in this one's place.
//!
//! The order of an update: the signed notice (`notice`), the download (`fetch`), unpacking beside this version (`unpack`),
//! writing down what plays (`handover`), and then a helper, a copy of this program, that waits for this one to end, swaps the
//! two (`swap`), starts the new one, and brings this one back if that doesn't come up (`helper`).

mod fetch;
pub mod handover;
pub mod helper;
pub mod notice;
mod swap;
mod unpack;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use notice::{Notes, Notice, Version};
pub use swap::Place;

use crate::protocol::Tell;
use crate::{Shared, lock, now_ms, platform, tell};

/// The public halves of the keys that sign a release: the one in use, and a spare. Without any, no version is looked for.
const KEYS: &[[u8; 32]] = &[];

/// The newest release's files are under `latest/download/`, and those of each under `download/v<version>/`.
pub const RELEASES: &str = "https://github.com/dtr00/sanguine/releases";

const NOTICE: &str = "sanguine-update.txt";

const FIRST_LOOK: Duration = Duration::from_secs(20);
const LOOK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// Why a newer version isn't here, in the words the window knows. The log says more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fault {
    /// Nothing that has a name of its own.
    Unknown,
    Offline,
    /// GitHub doesn't answer, or not with the file.
    Silent,
    /// The download broke off.
    Broken,
    /// It isn't what we signed.
    Untrusted,
    /// No room on the disk.
    Full,
    /// Our own folder can't be written to.
    Locked,
    /// The Windows installer gave up.
    Installer,
    /// The new version didn't start, and this one is back.
    Unstarted,
}

/// What the window is told.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct State {
    step: &'static str,
    version: String,
    part: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<Notes>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fault: Option<Fault>,
}

/// Where the notice and the downloads are, and whose signature counts.
struct Source {
    releases: String,
    keys: Vec<[u8; 32]>,
}

/// The real one, or in a copy built with `--features update-rehearsal` the one these settings name. No release is built so.
fn source() -> Source {
    #[cfg(feature = "update-rehearsal")]
    if let (Ok(releases), Ok(key)) = (std::env::var("SANGUINE_UPDATE_FROM"), std::env::var("SANGUINE_UPDATE_KEY")) {
        let byte = |i: usize| u8::from_str_radix(key.get(i * 2..i * 2 + 2).unwrap_or_default(), 16).unwrap_or(0);
        return Source { releases, keys: vec![std::array::from_fn(byte)] };
    }
    Source { releases: RELEASES.into(), keys: KEYS.to_vec() }
}

/// This version. A rehearsal can call itself another.
pub fn ours() -> Version {
    #[cfg(feature = "update-rehearsal")]
    if let Some(v) = option_env!("SANGUINE_VERSION").and_then(|v| v.parse().ok()) {
        return v;
    }
    env!("CARGO_PKG_VERSION").parse().expect("Cargo.toml has a version")
}

/// What was new in this version.
pub fn notes() -> Notes {
    Notes::of(include_str!("../../CHANGELOG.md"), &ours())
}

/// Whether a rehearsal set `name`. In a release nothing does.
fn rehearsed(name: &str) -> bool {
    cfg!(feature = "update-rehearsal") && std::env::var_os(name).is_some()
}

fn folder() -> PathBuf {
    platform::data_home().join("update")
}

/// The place this copy may change: only where the installer put it. One that was built from source, came with a package
/// manager or was opened where it was unpacked leaves updating to whoever put it there.
fn place() -> Option<Place> {
    let exe = std::env::current_exe().ok()?;
    let app = platform::updatable(&exe)?;
    Some(Place { app })
}

/// Whether this copy can find a newer version and put it in its place.
pub fn able() -> bool {
    place().is_some() && !source().keys.is_empty()
}

static FOUND: Mutex<Option<Notice>> = Mutex::new(None);

/// Whether an update is on its way, so that a second click does nothing.
static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Takes over what the last version played, and says how the last update went. Before anything else is played.
pub fn begin(shared: &Arc<Shared>) {
    handover::take(shared, &folder().join("music.json"), now_ms());
    if let Some(end) = helper::outcome(&folder()) {
        let step = if end.fault == Fault::Unstarted { "none" } else { "failed" };
        tell(Tell::Update(State { step, version: end.version, fault: Some(end.fault), ..State::default() }));
    }
}

/// The window is up and has said something, and so this version has started. The helper waits for that.
pub fn started() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| helper::sign(&folder(), &ours().to_string()));
}

/// Writes down for a rehearsal what the window is told.
#[cfg(feature = "update-rehearsal")]
pub fn note(line: &[u8]) {
    use std::io::Write as _;
    if let Some(file) = std::env::var_os("SANGUINE_UPDATE_TALK") {
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(file).and_then(|mut f| f.write_all(line));
    }
}

/// In a rehearsal the click on the button is a file that comes to be in the home folder.
#[cfg(feature = "update-rehearsal")]
pub async fn clicked(shared: Arc<Shared>) {
    let click = PathBuf::from(std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default()).join("update-now");
    while std::fs::remove_file(&click).is_err() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    run(shared).await;
}

/// Looks for a newer version now and then, for as long as Sanguine runs.
pub async fn watch(shared: Arc<Shared>) {
    let Some(place) = place().filter(|_| able()) else { return };
    tokio::time::sleep(if rehearsed("SANGUINE_UPDATE_NOW") { Duration::from_secs(1) } else { FIRST_LOOK }).await;
    // By now the helper that started this version, if one did, is done with the old one.
    if !helper::at_work(&folder()) {
        place.tidy();
    }
    loop {
        let wanted = lock(&shared.settings).updates && !BUSY.load(std::sync::atomic::Ordering::SeqCst);
        if wanted && let Ok(Some(notice)) = look().await {
            offer(&notice);
            *lock(&FOUND) = Some(notice);
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

/// Looks for a newer version because the person asked, also when it isn't looked for otherwise.
pub async fn check() {
    if BUSY.load(std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let fault = match look().await {
        Ok(Some(notice)) => {
            offer(&notice);
            *lock(&FOUND) = Some(notice);
            return;
        }
        Ok(None) => None,
        Err(fault) => Some(fault),
    };
    tell(Tell::UpdateChecked { fault });
}

fn offer(notice: &Notice) {
    let mut notes = notice.since(&ours());
    for lines in [&mut notes.added, &mut notes.changed, &mut notes.fixed] {
        lines.truncate(40);
    }
    tell(Tell::Update(State { step: "found", version: notice.version.to_string(), notes: Some(notes), ..State::default() }));
}

/// Reads the notice. Answers it when it is of a newer version that has a download for this system and didn't fail to start here.
async fn look() -> Result<Option<Notice>, Fault> {
    let from = source();
    std::fs::create_dir_all(folder()).map_err(|e| fetch::fault_of_disk(&e))?;
    let file = folder().join("notice");
    fetch::get(&format!("{}/latest/download/{NOTICE}", from.releases), &file, notice::MOST as u64, |_| ()).await?;
    let text = std::fs::read(&file).map_err(|e| fetch::fault_of_disk(&e))?;
    let notice = Notice::read(&text, &from.keys).map_err(|f| match f {
        notice::Fault::Untrusted => Fault::Untrusted,
        notice::Fault::Unknown => Fault::Unknown,
    })?;
    let barred = helper::barred(&folder()).is_some_and(|v| v == notice.version.to_string());
    Ok((notice.version > ours() && !barred && notice.download(platform::SYSTEM).is_some()).then_some(notice))
}

/// Fetches the newer version and has it take this one's place. The window closes when it hears `leave`.
pub async fn run(shared: Arc<Shared>) {
    if BUSY.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let version = lock(&FOUND).as_ref().map(|n| n.version.to_string()).unwrap_or_default();
    if let Err(fault) = go(&shared, &version).await {
        tell(Tell::Update(State { step: "failed", version, fault: Some(fault), ..State::default() }));
        BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

async fn go(shared: &Arc<Shared>, version: &str) -> Result<(), Fault> {
    let place = place().ok_or(Fault::Locked)?;
    let want = lock(&FOUND).as_ref().and_then(|n| n.download(platform::SYSTEM).cloned()).ok_or(Fault::Unknown)?;
    let from = source();
    let file = folder().join(platform::DOWNLOAD);
    let at = |step, part| tell(Tell::Update(State { step, version: version.into(), part, ..State::default() }));
    at("downloading", 0);
    let mut last = 0;
    let come = |n: u64| {
        let part = n * 100 / want.size.max(1);
        if part != last {
            last = part;
            at("downloading", part);
        }
    };
    fetch::get(&format!("{}/download/v{version}/{}", from.releases, platform::DOWNLOAD), &file, want.size, come).await?;
    fetch::prove(&file, &want)?;
    unpack::beside(&place, &file).await?;
    at("restarting", 0);
    handover::give(shared, &folder().join("music.json"), now_ms());
    helper::start(&folder(), &place, version)?;
    tell(Tell::Leave);
    Ok(())
}
