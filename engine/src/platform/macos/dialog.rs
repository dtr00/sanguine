//! macOS's panels for picking a file, shown by its own script program. What is asked is handed over beside the script, so
//! that no name can become a part of it.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Asks for the panel itself, as the script language's own `choose file` leaves the keyboard with the window under it.
const PANEL: &str = r#"
ObjC.import("AppKit");
function run([what, title, name, ends, where]) {
    const app = $.NSApplication.sharedApplication;
    app.setActivationPolicy(1);
    const save = what === "save", panel = save ? $.NSSavePanel.savePanel : $.NSOpenPanel.openPanel;
    panel.message = $(title);
    if (save) {
        panel.nameFieldStringValue = $(name);
    } else {
        panel.canChooseDirectories = false;
        panel.allowsMultipleSelection = false;
        panel.allowedFileTypes = $(ends.split(" "));
    }
    if (where === "pictures") panel.directoryURL = $.NSFileManager.defaultManager.URLsForDirectoryInDomains(19, 1).firstObject;
    // Over Sanguine's window.
    panel.level = 3;
    app.activateIgnoringOtherApps(true);
    return panel.runModal == 1 ? ObjC.unwrap(panel.URL.path) : "";
}"#;

/// The first picture is looked for in the folder for pictures, and later ones where the Mac was left.
pub async fn open(title: &str, ends: &[&str]) -> io::Result<Option<PathBuf>> {
    static PICKED: AtomicBool = AtomicBool::new(false);
    let pictures = ends.contains(&"png");
    let place = if pictures && !PICKED.load(Relaxed) { "pictures" } else { "" };
    let picked = run(&["open", title, "", &ends.join(" "), place]).await;
    if pictures && matches!(picked, Ok(Some(_))) {
        PICKED.store(true, Relaxed);
    }
    picked
}

pub async fn save(title: &str, name: &str, end: &str) -> io::Result<Option<PathBuf>> {
    Ok(run(&["save", title, name, "", ""]).await?.map(|p| super::super::dialog::ending(p, end)))
}

async fn run(args: &[&str]) -> io::Result<Option<PathBuf>> {
    let done = super::super::quiet("osascript")
        .args(["-l", "JavaScript", "-e", PANEL])
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .await?;
    if !done.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&done.stderr).trim().to_string()));
    }
    // Nothing when the person cancels.
    let said = String::from_utf8_lossy(&done.stdout).trim_end_matches('\n').to_string();
    Ok((!said.is_empty()).then(|| said.into()))
}
