//! What the window is told of the computer it is on.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::protocol::Tell;
use crate::{lock, platform, tell, update};

/// Whether the desktop asks for less motion.
static CALM: AtomicBool = AtomicBool::new(false);

/// Tells the window about the computer it is on, `dark` or not when that is new.
pub fn tell_window(dark: Option<bool>) {
    static LOOK: Mutex<&str> = Mutex::new("");
    let look = {
        let mut look = lock(&LOOK);
        if let Some(dark) = dark {
            *look = if dark { "dark" } else { "light" };
        }
        *look
    };
    tell(Tell::Computer {
        calm: CALM.load(Relaxed),
        version: update::ours().to_string(),
        offset: chrono::Local::now().offset().local_minus_utc() / 60,
        look,
        at_login: platform::desktop::at_login().unwrap_or_default(),
        notifies: cfg!(target_os = "linux"),
        updates: update::able(),
        notes: update::notes(),
    });
}

/// Says what the computer is like, and again whenever that changes.
pub async fn watch() {
    tell_window(None);
    if platform::less_motion().await {
        CALM.store(true, Relaxed);
        tell_window(None);
    }
    platform::desktop::watch_look(|dark| tell_window(Some(dark))).await;
}
