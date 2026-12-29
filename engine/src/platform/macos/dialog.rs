//! macOS's dialogs for picking a file, shown by its own script program. What is asked is handed over beside the script, so
//! that no name can become a part of it.

use std::io;
use std::path::PathBuf;

const OPEN: &str = "on run argv\nactivate\nreturn POSIX path of (choose file with prompt (item 1 of argv))\nend run";
const SAVE: &str = "on run argv\nactivate\nreturn POSIX path of (choose file name with prompt (item 1 of argv) default name (item 2 of argv))\nend run";

/// Files of a kind the Mac doesn't know can't be told apart there, so all can be picked and the wrong ones are refused later.
pub async fn open(title: &str, _ends: &[&str]) -> io::Result<Option<PathBuf>> {
    run(OPEN, &[title]).await
}

pub async fn save(title: &str, name: &str, end: &str) -> io::Result<Option<PathBuf>> {
    Ok(run(SAVE, &[title, name]).await?.map(|p| super::super::dialog::ending(p, end)))
}

async fn run(script: &str, args: &[&str]) -> io::Result<Option<PathBuf>> {
    let done = super::super::quiet("osascript")
        .arg("-e")
        .arg(script)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .await?;
    if done.status.success() {
        let said = String::from_utf8_lossy(&done.stdout).trim_end_matches('\n').to_string();
        return Ok(Some(said.into()));
    }
    let why = String::from_utf8_lossy(&done.stderr);
    // What it says when the person cancels.
    if why.contains("-128") { Ok(None) } else { Err(io::Error::other(why.trim().to_string())) }
}
