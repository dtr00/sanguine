//! The helper: a copy of this program that outlives it, puts the new version in its place and starts it.
//!
//! It runs from the update's own folder, as Windows lets nobody replace a program that runs.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};

use super::claim::Claim;
use super::swap::{PATIENCE, Place, starts};
use super::{Fault, MUSIC, fetch};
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

/// How long the helper may take to say that it is there.
const COMES_WITHIN: std::time::Duration = std::time::Duration::from_secs(20);
/// The same in a scope of its own, before it is tried without one.
const SCOPED_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

/// Starts the helper and waits until it holds its own claim, so that this program may end. The helper waits for that end,
/// which it learns from the pipe between them. It keeps a copy of what this version played, as a version that doesn't start
/// may have used that up when this one comes back.
pub async fn start(folder: &Path, place: &Place, version: &str) -> Result<(), Fault> {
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
    let _ = std::fs::copy(folder.join(MUSIC), home.join(MUSIC));
    let orders = home.join("orders.json");
    let text = serde_json::to_vec(&Orders { folder: folder.into(), app: place.app.clone(), version: version.into() }).map_err(|e| bad(e.into()))?;
    std::fs::write(&orders, text).map_err(bad)?;
    let log = std::fs::File::create(folder.join("update.log")).map_err(bad)?;
    if let Some(run) = platform::in_own_scope(&copy)
        && comes(run, SCOPED_WITHIN, &orders, &log).await.is_ok()
    {
        return Ok(());
    }
    comes(platform::apart(&copy), COMES_WITHIN, &orders, &log).await
}

/// Starts the helper with `run`, and has it wait for the end of this program once it says that it is there.
async fn comes(mut run: tokio::process::Command, within: std::time::Duration, orders: &Path, log: &std::fs::File) -> Result<(), Fault> {
    // Windows moves no folder that a program works in, and this one was perhaps started in the one to be replaced.
    if let Some(elsewhere) = std::env::home_dir().filter(|d| d.is_dir()) {
        run.current_dir(elsewhere);
    }
    let program = run.as_std().get_program().to_owned();
    let bad = |e: std::io::Error| {
        log::warn!("update: {} doesn't start", program.display());
        fetch::fault_of_disk(&e)
    };
    let log = log.try_clone().map_err(bad)?;
    let mut child = run.arg(ARGUMENT).arg(orders).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(log).spawn().map_err(bad)?;
    let mut out = child.stdout.take().expect("it was asked for");
    let there = tokio::time::timeout(within, tokio::io::AsyncReadExt::read_u8(&mut out)).await;
    if !matches!(there, Ok(Ok(_))) {
        log::warn!("update: the helper didn't come by {}: {there:?}", program.display());
        let _ = child.kill().await;
        return Err(Fault::Unknown);
    }
    // Its input is open until this program is gone.
    std::mem::forget(child);
    Ok(())
}

/// What the helper does, from start to end.
pub async fn finish(orders: &Path) {
    let Some(o) = std::fs::read(orders).ok().and_then(|t| serde_json::from_slice::<Orders>(&t).ok()) else { return };
    let place = Place { app: o.app.clone() };
    let Ok(Some(_claim)) = Claim::for_helper(&o.folder) else { return };
    let _ = std::io::stdout().write_all(b".").and_then(|()| std::io::stdout().flush());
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
    let _ = std::fs::write(o.folder.join("barred"), &o.version);
    let back = platform::restore(&place).await;
    if let Err(fault) = &back {
        log::error!("update: the old version couldn't be put back: {fault:?}");
    }
    ended(Some(back.err().unwrap_or(Fault::Unstarted)));
    if let Some(home) = orders.parent() {
        let _ = std::fs::copy(home.join(MUSIC), o.folder.join(MUSIC));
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

/// Clears away the helper of an update that is over.
pub fn tidy(folder: &Path) {
    let _ = std::fs::remove_dir_all(folder.join("helper"));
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
