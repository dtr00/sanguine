//! Updating where a new version is unpacked beside the old one and takes its place, which is everywhere but on Windows.

use std::path::Path;
use std::process::Stdio;

use super::os::{PROGRAMS, UNPACKED, exchange_flagged, unpacks};
use crate::update::{Fault, Place, fault_of_disk};

/// A command for a program that goes on by itself when this one ends, also when whoever started that ends its group.
pub fn apart(program: &Path) -> tokio::process::Command {
    let mut command = super::quiet(program);
    command.process_group(0);
    command
}

/// Unpacks `file`, which was proven to be ours, to where `Place::coming` says, whole or not at all.
pub async fn prepare(place: &Place, file: &Path) -> Result<(), Fault> {
    let _ = std::fs::remove_dir_all(place.coming());
    // On the same disk as the program, so that moving it there is only a change of name.
    let part = place.part();
    let _ = std::fs::remove_dir_all(&part);
    std::fs::create_dir(&part).map_err(|e| fault_of_disk(&e))?;
    let done = unpack(place, file, &part).await;
    let _ = std::fs::remove_dir_all(&part);
    done
}

async fn unpack(place: &Place, file: &Path, part: &Path) -> Result<(), Fault> {
    let mut open = unpacks(file, part);
    let ended = open.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true).output().await.map_err(|e| fault_of_disk(&e))?;
    let app = part.join(UNPACKED);
    let whole = PROGRAMS.iter().all(|p| app.join(p).is_file());
    if !ended.status.success() || !whole {
        let said = String::from_utf8_lossy(&ended.stderr).trim().to_owned();
        log::warn!("update: it couldn't be unpacked: {said}");
        // It was proven to be ours, so what is missing is most likely room.
        return Err(if said.contains("ermission") { Fault::Locked } else { Fault::Full });
    }
    // Names reach the disk before what is in the files may, and the power can go at any time.
    settle(&app).and_then(|()| std::fs::rename(app, place.coming())).map_err(|e| fault_of_disk(&e))
}

/// Has the system write all that is in `folder` to the disk.
fn settle(folder: &Path) -> std::io::Result<()> {
    for each in std::fs::read_dir(folder)? {
        let each = each?;
        let kind = each.file_type()?;
        if kind.is_dir() {
            settle(&each.path())?;
        } else if kind.is_file() {
            std::fs::File::open(each.path())?.sync_all()?;
        }
    }
    std::fs::File::open(folder)?.sync_all()
}

pub async fn replace(place: &Place, _download: &Path) -> Result<(), Fault> {
    place.swap()
}

pub async fn restore(place: &Place) -> Result<(), Fault> {
    place.back()
}

/// Has the folders `a` and `b` change places in one step, so that there is always one in each. Not every disk can.
pub fn exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let name = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(std::io::Error::other);
    let (a, b) = (name(a)?, name(b)?);
    if exchange_flagged(&a, &b) == 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    let cannot = matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP));
    Err(if cannot { std::io::ErrorKind::Unsupported.into() } else { e })
}
