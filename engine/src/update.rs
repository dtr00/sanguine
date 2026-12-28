//! Finds a newer version of Sanguine and puts it in this one's place.
//!
//! The order of an update: the signed notice (`notice`), the download (`fetch`), unpacking beside this version (`platform`),
//! writing down what plays (`handover`), and then a helper, a copy of this program, that waits for this one to end, swaps the
//! two (`swap`), starts the new one, and brings this one back if that doesn't come up (`helper`).

mod claim;
mod fetch;
pub mod handover;
pub mod helper;
pub mod notice;
mod swap;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use claim::Claim;
pub use fetch::fault_of_disk;
use notice::{Notes, Notice, Version};
pub use swap::Place;

use crate::protocol::Tell;
use crate::{Shared, lock, now_ms, platform, tell};

/// The public halves of the keys that sign a release: the one in use, and a spare. Without any, no version is looked for.
const KEYS: &[[u8; 32]] = &[
    [
        0x43, 0x7d, 0xfe, 0x0b, 0x9d, 0x3b, 0x70, 0xaa, 0xa0, 0x3f, 0x6f, 0x69, 0x9a, 0xf4, 0x2f, 0x58, 0x24, 0x8d, 0x9c, 0xf6, 0x84, 0x76, 0x50, 0xda, 0x7f,
        0xdb, 0x1f, 0x0f, 0xb5, 0x55, 0x72, 0x8c,
    ],
    [
        0xec, 0x34, 0xd0, 0xd8, 0xed, 0x35, 0x23, 0x35, 0x0a, 0x51, 0x56, 0x95, 0x4f, 0x2a, 0xd9, 0xee, 0x1c, 0xdf, 0x62, 0x87, 0x82, 0x3e, 0x38, 0x7e, 0xe7,
        0xe4, 0x80, 0xf0, 0x6c, 0xdb, 0x78, 0x71,
    ],
];

/// The newest release's files are under `latest/download/`, and those of each under `download/v<version>/`.
pub const RELEASES: &str = "https://github.com/dtr00/sanguine/releases";

const NOTICE: &str = "sanguine-update.txt";
/// What this version played, for the one that starts next.
const MUSIC: &str = "music.json";

/// How long changes to the account that were asked for before may hold up the restart.
const CHANGES_WITHIN: Duration = Duration::from_secs(5);

const FIRST_LOOK: Duration = Duration::from_secs(20);
/// How old the last look has to be for another one when the person comes back to the window, in ms.
const LOOK_EVERY: u64 = 60 * 60 * 1000;
/// How much older by itself, at most, so that not every copy looks at the same minute.
const SPREAD: u64 = 10 * 60 * 1000;
/// How often it is seen whether it is time. A timer stands still while the computer sleeps, and the time of day goes on.
const STEP: Duration = Duration::from_secs(10 * 60);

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
    handover::take(shared, &folder().join(MUSIC), now_ms());
    if let Some(end) = helper::outcome(&folder()) {
        came_to_nothing(end.version, end.fault);
    }
}

/// Says why `version` isn't here. One that didn't start isn't offered again.
fn came_to_nothing(version: String, fault: Fault) {
    let step = if fault == Fault::Unstarted { "none" } else { "failed" };
    tell(Tell::Update(State { step, version, fault: Some(fault), ..State::default() }));
}

/// The window is there, and so this version has started. The helper waits for that.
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
    // When it was looked at last. A look that failed doesn't count.
    let mut last = None;
    let mut back = false;
    loop {
        if due_in(last, back, now_ms()).is_zero() && !BUSY.load(std::sync::atomic::Ordering::SeqCst) {
            // Not while the helper of an update is still about.
            if let Ok(Some(_claim)) = Claim::take(&folder()) {
                place.tidy();
                let _ = std::fs::remove_file(folder().join(platform::DOWNLOAD));
                helper::tidy(&folder());
            }
            last = if lock(&shared.settings).updates { find(false).await.is_ok().then(now_ms) } else { None };
        }
        // Tried again a step later where it is still due.
        let left = Some(due_in(last, false, now_ms())).filter(|left| !left.is_zero());
        back = tokio::time::timeout(left.map_or(STEP, |left| left.min(STEP)), BACK.notified()).await.is_ok();
    }
}

/// Wakes `watch` when the person comes back to the window.
static BACK: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub fn came_back() {
    BACK.notify_one();
}

/// How long it is until the next look, `back` when the person just came back. Which part of the spread is a copy's own comes
/// from the moment it looked.
fn due_in(last: Option<u64>, back: bool, now: u64) -> Duration {
    // A clock that was set back would otherwise make it wait until then.
    let Some(last) = last.filter(|last| *last <= now) else { return Duration::ZERO };
    let at = last + LOOK_EVERY + if back { 0 } else { last % SPREAD };
    Duration::from_millis(at.saturating_sub(now))
}

/// Looks for a newer version because the person asked, also when it isn't looked for otherwise.
pub async fn check() {
    let fault = match find(true).await {
        Ok(true) => return,
        Ok(false) => None,
        Err(fault) => Some(fault),
    };
    tell(Tell::UpdateChecked { fault });
}

/// Held while the notice is read, as it is always saved in the same place.
static LOOKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Looks for a newer version and offers it. Answers whether there is one. One that is offered already is offered once more
/// only when the person `asked`.
async fn find(asked: bool) -> Result<bool, Fault> {
    let _turn = LOOKING.lock().await;
    let offered = lock(&FOUND).clone();
    let was = offered.as_ref().map(|n| n.version.clone());
    let known = newest().await?.map_or(Known::No, |newest| known(&newest, was.as_ref(), helper::barred(&folder()).as_deref()));
    let notice = match known {
        Known::Useless => None,
        Known::Offered => offered,
        Known::No => look().await?,
    };
    let Some(notice) = notice else {
        // What was offered was withdrawn, or didn't start in another window.
        if (was.is_some() || asked) && !BUSY.load(std::sync::atomic::Ordering::SeqCst) {
            *lock(&FOUND) = None;
            tell(Tell::Update(State { step: "none", ..State::default() }));
        }
        return Ok(false);
    };
    if (was.as_ref() != Some(&notice.version) || asked) && !BUSY.load(std::sync::atomic::Ordering::SeqCst) {
        let (version, notes) = (notice.version.to_string(), Some(notice.since(&ours())));
        tell(Tell::Update(State { step: "found", version, notes, ..State::default() }));
        *lock(&FOUND) = Some(notice);
    }
    Ok(true)
}

/// What is known of the newest version before its notice is fetched.
#[derive(Debug, PartialEq)]
enum Known {
    /// It isn't newer than this one, or didn't start here.
    Useless,
    Offered,
    No,
}

/// Nothing signed says that `newest` is the newest, but all that follows from it is that nothing is fetched or offered. When it
/// is older than the one `offered`, that one was withdrawn.
fn known(newest: &Version, offered: Option<&Version>, barred: Option<&str>) -> Known {
    if *newest <= ours() || barred == Some(newest.to_string().as_str()) {
        Known::Useless
    } else if offered == Some(newest) {
        Known::Offered
    } else {
        Known::No
    }
}

/// The version of the newest release, from where its files are said to be. Nothing where that isn't said.
async fn newest() -> Result<Option<Version>, Fault> {
    let to = fetch::leads_to(&format!("{}/latest/download/{NOTICE}", source().releases)).await?;
    Ok(to.as_deref().and_then(version_in))
}

fn version_in(address: &str) -> Option<Version> {
    address.split_once("/download/v")?.1.split('/').next()?.parse().ok()
}

/// Reads the notice. Answers it when it is of a newer version that has a download for this system and didn't fail to start here.
async fn look() -> Result<Option<Notice>, Fault> {
    let from = source();
    std::fs::create_dir_all(folder()).map_err(|e| fault_of_disk(&e))?;
    // Another Sanguine may be looking, too.
    let file = folder().join(format!("notice-{}", std::process::id()));
    let came = fetch::get(&format!("{}/latest/download/{NOTICE}", from.releases), &file, notice::MOST as u64, |_| ()).await;
    let text = std::fs::read(&file);
    let _ = std::fs::remove_file(&file);
    came?;
    let notice = Notice::read(&text.map_err(|e| fault_of_disk(&e))?, &from.keys)?;
    Ok((notice.version > ours() && !barred(&notice) && notice.download(platform::SYSTEM).is_some()).then_some(notice))
}

/// Whether that version didn't start on this computer.
fn barred(notice: &Notice) -> bool {
    helper::barred(&folder()).is_some_and(|v| v == notice.version.to_string())
}

/// Fetches the newer version and has it take this one's place. The window closes when it hears `leave`.
pub async fn run(shared: Arc<Shared>) {
    if BUSY.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let found = lock(&FOUND).clone();
    let mut version = found.as_ref().map(|n| n.version.to_string()).unwrap_or_default();
    let done = async {
        let notice = match found {
            Some(notice) => notice,
            // The last try failed in the helper, and this program has started since.
            None => {
                let _turn = LOOKING.lock().await;
                look().await?.ok_or(Fault::Unknown)?
            }
        };
        version = notice.version.to_string();
        go(&shared, &notice).await
    };
    match done.await {
        // Held until this program ends.
        Ok(claim) => std::mem::forget(claim),
        Err(fault) => {
            came_to_nothing(version, fault);
            BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

async fn go(shared: &Arc<Shared>, notice: &Notice) -> Result<Claim, Fault> {
    let place = place().ok_or_else(|| {
        log::warn!("update: another window has put a newer version here already");
        Fault::Unknown
    })?;
    let want = notice.download(platform::SYSTEM).ok_or(Fault::Unknown)?;
    let version = notice.version.to_string();
    let at = |step, part| tell(Tell::Update(State { step, version: version.clone(), part, ..State::default() }));
    at("downloading", 0);
    let claim = Claim::take(&folder())?.ok_or_else(|| {
        log::warn!("update: another Sanguine is at it");
        Fault::Unknown
    })?;
    // Another window may have tried it since it was found.
    if barred(notice) {
        *lock(&FOUND) = None;
        return Err(Fault::Unstarted);
    }
    let file = folder().join(platform::DOWNLOAD);
    let mut last = 0;
    let come = |n: u64| {
        let part = n * 100 / want.size.max(1);
        if part != last {
            last = part;
            at("downloading", part);
        }
    };
    fetch::get(&format!("{}/download/v{version}/{}", source().releases, platform::DOWNLOAD), &file, want.size, come).await?;
    fetch::prove(&file, want)?;
    platform::prepare(&place, &file).await?;
    at("restarting", 0);
    // Ending would lose a like or a block that is still on its way. Before the music is written down, as it plays on meanwhile.
    let _ = tokio::time::timeout(CHANGES_WITHIN, crate::requests::changes_made(shared)).await;
    let music = folder().join(MUSIC);
    handover::give(shared, &music, now_ms());
    if let Err(fault) = helper::start(&folder(), &place, &version).await {
        // Opened again, Sanguine would play it.
        let _ = std::fs::remove_file(&music);
        return Err(fault);
    }
    tell(Tell::Leave);
    Ok(claim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_looked_for_every_hour_or_so_by_the_time_of_day() {
        const HOUR: u64 = 60 * 60 * 1000;
        let last = 1_000 * SPREAD + 3 * 60 * 1000;
        let due = |last, back, now| due_in(last, back, now).is_zero();
        // At the start, and again after a look that failed.
        assert!(due(None, false, last) && due(None, true, last));
        // By itself a little after an hour, this one by three minutes, and at once for someone who comes back.
        assert_eq!(due_in(Some(last), false, last + HOUR - 60 * 1000), Duration::from_secs(4 * 60));
        assert!(!due(Some(last), false, last + HOUR) && due(Some(last), false, last + HOUR + 3 * 60 * 1000));
        assert!(!due(Some(last), true, last + HOUR - 1) && due(Some(last), true, last + HOUR));
        // After a night asleep, and with a clock that was set back.
        assert!(due(Some(last), false, last + 9 * HOUR) && due(Some(last), false, last - HOUR));
    }

    #[test]
    fn only_the_notice_of_a_version_that_may_be_news_is_fetched() {
        let version = |v: &str| v.parse::<Version>().unwrap();
        let known = |newest: &str, offered: Option<&str>, barred| known(&version(newest), offered.map(version).as_ref(), barred);
        assert_eq!((known(&ours().to_string(), None, None), known("0.0.1", None, None)), (Known::Useless, Known::Useless));
        assert_eq!((known("9.1.0", None, None), known("9.1.0", Some("9.1.0"), None)), (Known::No, Known::Offered));
        // One that didn't start here hides no other.
        assert_eq!(known("9.2.0", None, Some("9.2.0")), Known::Useless);
        assert_eq!((known("9.1.0", None, Some("9.2.0")), known("9.3.0", None, Some("9.2.0"))), (Known::No, Known::No));
        // A newer one takes the place of the one that is offered, and so does an older one when that was withdrawn.
        assert_eq!((known("9.3.0", Some("9.2.0"), None), known("9.1.0", Some("9.2.0"), None)), (Known::No, Known::No));
    }

    #[test]
    fn the_address_of_a_release_names_its_version() {
        let version = |v: &str| Some(v.parse().unwrap());
        assert_eq!(version_in("https://github.com/dtr00/sanguine/releases/download/v0.1.0-alpha.4/sanguine-update.txt"), version("0.1.0-alpha.4"));
        for other in ["", "https://github.com/login", "https://github.com/dtr00/sanguine/releases/download/nightly/a", "https://x/download/v/a"] {
            assert_eq!(version_in(other), None);
        }
    }
}
