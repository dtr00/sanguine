//! Unpacks a download that was proven to be ours beside the version that runs.

use std::path::Path;
use std::process::Stdio;

use super::Fault;
use super::fetch::fault_of_disk;
use super::swap::Place;
use crate::platform;

/// Puts what is in `file` where `Place::new` says, whole or not at all. On Windows the download is an installer, which does
/// that itself.
pub async fn beside(place: &Place, file: &Path) -> Result<(), Fault> {
    if cfg!(windows) {
        return Ok(());
    }
    let _ = std::fs::remove_dir_all(place.coming());
    // On the same disk as the program, so that moving it there is only a change of name.
    let part = place.coming().with_extension("part");
    let _ = std::fs::remove_dir_all(&part);
    std::fs::create_dir(&part).map_err(|e| fault_of_disk(&e))?;
    let done = opened(place, file, &part).await;
    let _ = std::fs::remove_dir_all(&part);
    done
}

async fn opened(place: &Place, file: &Path, part: &Path) -> Result<(), Fault> {
    let mut open = platform::unpacks(file, part);
    let ended = open.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true).output().await.map_err(|e| fault_of_disk(&e))?;
    let app = part.join(platform::UNPACKED);
    let whole = platform::PROGRAMS.iter().all(|p| app.join(p).is_file());
    if !ended.status.success() || !whole {
        let said = String::from_utf8_lossy(&ended.stderr).trim().to_owned();
        log::warn!("update: it couldn't be unpacked: {said}");
        // It was proven to be ours, so what is missing is most likely room.
        return Err(if said.contains("ermission") { Fault::Locked } else { Fault::Full });
    }
    std::fs::rename(app, place.coming()).map_err(|e| fault_of_disk(&e))
}
