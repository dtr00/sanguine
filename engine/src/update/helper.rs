//! The helper: a copy of this program that outlives it, puts the new version in its place and starts it.
//!
//! It runs from the update's own folder, as Windows lets nobody replace a program that runs.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};

use super::swap::{PATIENCE, Place, starts};
use super::{Fault, fetch};
use crate::platform;

/// The argument that makes this program the helper, before the file with its orders.
pub const ARGUMENT: &str = "--finish-update";

#[derive(Debug, Serialize, Deserialize)]
struct Orders {
    folder: PathBuf,
    app: PathBuf,
    version: String,
}

/// How an update ended that didn't work out.
#[derive(Debug, Serialize, Deserialize)]
pub struct Outcome {
    pub version: String,
    pub fault: Fault,
}

/// Starts the helper. It waits for this program to end, which it learns from the pipe between them.
pub fn start(folder: &Path, place: &Place, version: &str) -> Result<(), Fault> {
    let bad = |e: std::io::Error| fetch::fault_of_disk(&e);
    let home = folder.join("helper");
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).map_err(bad)?;
    let exe = std::env::current_exe().map_err(bad)?;
    let copy = home.join(exe.file_name().unwrap_or_default());
    std::fs::copy(&exe, &copy).map_err(bad)?;
    for beside in platform::NEEDED_BESIDE {
        std::fs::copy(exe.with_file_name(beside), home.join(beside)).map_err(bad)?;
    }
    let _ = std::fs::remove_file(folder.join("started"));
    let orders = home.join("orders.json");
    let text = serde_json::to_vec(&Orders { folder: folder.into(), app: place.app.clone(), version: version.into() }).map_err(|e| bad(e.into()))?;
    std::fs::write(&orders, text).map_err(bad)?;
    let mut run = platform::apart(&copy);
    // Windows moves no folder that a program works in, and this one was perhaps started in the one to be replaced.
    if let Some(elsewhere) = std::env::home_dir().filter(|d| d.is_dir()) {
        run.current_dir(elsewhere);
    }
    let log = std::fs::File::create(folder.join("update.log")).map_err(bad)?;
    let child = run.arg(ARGUMENT).arg(&orders).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(log).spawn().map_err(bad)?;
    // Kept open until this program is gone.
    std::mem::forget(child);
    Ok(())
}

/// What the helper does, from start to end.
pub async fn finish(orders: &Path) {
    let Some(o) = std::fs::read(orders).ok().and_then(|t| serde_json::from_slice::<Orders>(&t).ok()) else { return };
    let place = Place { app: o.app.clone() };
    // Nothing is ever written to it, so this ends with the program at the other end.
    let _ = tokio::task::spawn_blocking(|| std::io::stdin().read_to_end(&mut Vec::new())).await;
    let ended = |fault: Option<Fault>| {
        let file = o.folder.join("outcome.json");
        let _ = match fault {
            Some(fault) => std::fs::write(file, serde_json::to_vec(&Outcome { version: o.version.clone(), fault }).unwrap_or_default()),
            None => std::fs::remove_file(file),
        };
    };
    if let Err(fault) = platform::replace(&place, &o.folder.join(platform::DOWNLOAD)).await {
        log::warn!("update: {} couldn't take the place: {fault:?}", o.version);
        ended(Some(fault));
        let _ = window(&place);
        return;
    }
    let up = match window(&place) {
        Ok(new) => starts(new, &o.folder.join("started"), &o.version, PATIENCE).await,
        Err(e) => {
            log::warn!("update: {} can't be run: {e}", o.version);
            false
        }
    };
    if up {
        ended(None);
        let _ = std::fs::remove_file(o.folder.join("barred"));
        place.forget();
        let _ = std::fs::remove_file(o.folder.join(platform::DOWNLOAD));
        return;
    }
    ended(Some(Fault::Unstarted));
    let _ = std::fs::write(o.folder.join("barred"), &o.version);
    if let Err(fault) = platform::restore(&place).await {
        log::error!("update: the old version couldn't be put back: {fault:?}");
    }
    let _ = window(&place);
}

/// Starts the window of the version that is in its place now, on its own feet.
fn window(place: &Place) -> std::io::Result<tokio::process::Child> {
    let program = platform::window_in(&place.app);
    platform::apart(&program).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

/// Says that `version` has started.
pub fn sign(folder: &Path, version: &str) {
    if folder.is_dir() {
        let _ = std::fs::write(folder.join("started"), version);
    }
}

/// Whether a helper may still be busy: its folder is new.
pub fn at_work(folder: &Path) -> bool {
    let begun = std::fs::metadata(folder.join("helper/orders.json")).and_then(|m| m.modified()).ok();
    begun.and_then(|t| t.elapsed().ok()).is_some_and(|ago| ago < PATIENCE)
}

/// How the last update ended, if it didn't work out. Said once.
pub fn outcome(folder: &Path) -> Option<Outcome> {
    let file = folder.join("outcome.json");
    let said = serde_json::from_slice(&std::fs::read(&file).ok()?).ok();
    let _ = std::fs::remove_file(file);
    said
}

/// The version that didn't start here, and isn't offered again.
pub fn barred(folder: &Path) -> Option<String> {
    std::fs::read_to_string(folder.join("barred")).ok()
}
