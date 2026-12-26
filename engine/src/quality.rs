//! The streaming quality. Soloist has no option for it: it follows what the account keeps for this player.

use std::sync::atomic::Ordering::SeqCst;

use librespot_core::Session;

use crate::kept_sound::{self, Value, Whose};
use crate::library::Fail;
use crate::protocol::{Ask, Tell};
use crate::{Shared, cache, tell};

/// `FieldId.AUDIO_QUALITY`.
const QUALITY: u32 = 1;
/// From automatic to lossless, as `AudioQuality` counts them.
const MOST: u32 = 5;

/// Tells the window what it was when Spotify last said, so that the setting has its place before it is asked again.
pub fn show_saved() {
    if let Some(value) = cache::quality() {
        tell(Tell::Quality { value });
    }
}

/// Tells the window the quality in use. When it can't be read nothing is told, and the setting isn't offered.
pub async fn show(shared: &Shared) {
    let asked = shared.quality_asked.load(SeqCst);
    let mut last = shared.quality.lock().await;
    let Some(session) = shared.session_soon().await else { return };
    match read(&session).await {
        Ok(now) => {
            *last = Some(now);
            cache::save_quality(now);
            // One chosen meanwhile waits its turn, and tells what came of it.
            if shared.quality_asked.load(SeqCst) == asked {
                tell(Tell::Quality { value: now });
            }
        }
        Err(e) => log::warn!("quality: {e}"),
    }
}

/// Changes the quality, and tells the window what it then is. Of several asked for in a row only the last is made.
pub async fn choose(shared: &Shared, to: u32) {
    let mine = shared.quality_asked.fetch_add(1, SeqCst) + 1;
    let mut last = shared.quality.lock().await;
    if shared.quality_asked.load(SeqCst) != mine {
        return;
    }
    let made = match shared.session_soon().await {
        Some(session) => change(&session, to.min(MOST), &mut last).await,
        None => Err("no connection to Spotify".into()),
    };
    if shared.quality_asked.load(SeqCst) != mine {
        return;
    }
    if let Err(e) = made {
        log::error!("quality: {e}");
        tell(Tell::Notice { why: "Couldn’t change the quality", fix: "Try again later", of: Some(Ask::Quality { value: to }) });
    }
    if let Some(value) = *last {
        cache::save_quality(value);
        tell(Tell::Quality { value });
    }
}

/// Leaves in `last` what the quality is afterwards, as far as that is known.
async fn change(session: &Session, to: u32, last: &mut Option<u32>) -> Result<(), Fail> {
    *last = Some(read(session).await?);
    kept_sound::write(session, Whose::Player(&kept_sound::device()?), QUALITY, Value::Number(to)).await?;
    let now = kept_sound::after_change(|| read(session), |now| *now == to).await?;
    *last = Some(now);
    if now == to { Ok(()) } else { Err("Spotify kept the old one".into()) }
}

async fn read(session: &Session) -> Result<u32, Fail> {
    let found = kept_sound::read(session, Whose::Player(&kept_sound::device()?), &[QUALITY]).await?;
    // Where nothing was ever chosen it is automatic.
    Ok(kept_sound::count(&found, QUALITY).unwrap_or(0).min(MOST))
}
