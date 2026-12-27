//! Hands the music from the version that ends to the one that starts: the new one begins as if its player had fallen asleep
//! with what the old one played, and goes on by itself if that was playing.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::protocol::{Ask, Queued, Song, Status, Tell};
use crate::{Shared, lock, sound};

/// How old it may be. A start much later is one the person made, who may not want music at once.
const FRESH_MS: u64 = 5 * 60 * 1000;

#[derive(Debug, Serialize, Deserialize)]
struct Handover {
    /// When it was written, in Unix ms.
    at: u64,
    playing: bool,
    track: Song,
    position_ms: u32,
    shuffle: bool,
    repeat: String,
    upcoming: Vec<Queued>,
    /// What the song was started from, such as a playlist.
    last_play: Option<Value>,
}

/// Writes down what plays, or is paused, on this computer. Music on another device goes on there without us.
pub fn give(shared: &Shared, file: &Path, now_ms: u64) {
    let _ = std::fs::remove_file(file);
    if !shared.here.load(std::sync::atomic::Ordering::SeqCst) && lock(&shared.nap).is_none() {
        return;
    }
    let playing = lock(&shared.player).status == Status::Playing;
    // One that sleeps has it all already.
    let slept = lock(&shared.nap).as_ref().map(|n| (n.track.clone(), n.seek.unwrap_or(n.position_ms), n.shuffle, n.repeat.clone(), n.upcoming.clone()));
    let (track, position_ms, shuffle, repeat, upcoming) = slept.unwrap_or_else(|| {
        let upcoming = lock(&shared.upcoming).clone().unwrap_or_default();
        let nap = sound::nap_of(shared, &upcoming);
        (nap.track, nap.position_ms, nap.shuffle, nap.repeat, nap.upcoming)
    });
    if track.uri.is_empty() {
        return;
    }
    let all = Handover { at: now_ms, playing, track, position_ms, shuffle, repeat, upcoming, last_play: lock(&shared.last_play).clone() };
    if let Err(e) = serde_json::to_vec(&all).map_err(std::io::Error::other).and_then(|text| std::fs::write(file, text)) {
        log::warn!("update: the music can't be handed over: {e}");
    }
}

/// Takes over what `file` says, once, before anything else is played.
pub fn take(shared: &Arc<Shared>, file: &Path, now_ms: u64) {
    let read = std::fs::read(file);
    let _ = std::fs::remove_file(file);
    let Some(h) = read.ok().and_then(|text| serde_json::from_slice::<Handover>(&text).ok()) else { return };
    if now_ms.saturating_sub(h.at) > FRESH_MS || h.track.uri.is_empty() {
        return;
    }
    {
        let mut p = lock(&shared.player);
        p.status = Status::Paused;
        p.track = h.track.clone();
        p.position_ms = h.position_ms;
        p.at_ms = now_ms;
        p.shuffle = h.shuffle;
        p.repeat = h.repeat.clone();
        crate::tell(Tell::Player { player: p.clone() });
    }
    *lock(&shared.last_play) = h.last_play;
    *lock(&shared.nap) = Some(sound::Nap {
        track: h.track,
        position_ms: h.position_ms,
        shuffle: h.shuffle,
        repeat: h.repeat,
        upcoming: h.upcoming,
        seek: None,
        skips: Vec::new(),
    });
    shared.asleep.send_replace(true);
    if h.playing {
        crate::requests::answer(shared, Ask::Resume);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 1_000_000_000;

    fn engine() -> Arc<Shared> {
        Arc::new(Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50))
    }

    fn file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("sanguine-handover-{}-{name}", std::process::id()))
    }

    fn song(uri: &str) -> Song {
        Song { uri: uri.into(), title: "A \"b\" ♪".into(), ms: 200_000, ..Default::default() }
    }

    /// An engine in the middle of a song.
    fn busy(status: Status) -> Arc<Shared> {
        let s = engine();
        s.here.store(true, std::sync::atomic::Ordering::SeqCst);
        {
            let mut p = lock(&s.player);
            (p.status, p.track, p.position_ms, p.at_ms) = (status, song("a"), 61_000, crate::now_ms());
            (p.shuffle, p.repeat) = (true, "context".into());
        }
        *lock(&s.upcoming) = Some(vec![Queued { song: song("b"), from: "queue".into(), uid: "u1".into() }]);
        *lock(&s.last_play) = Some(json!({ "context_uri": "spotify:playlist:p" }));
        s
    }

    #[test]
    fn a_new_version_goes_on_with_the_song_its_place_and_its_queue() {
        for status in [Status::Playing, Status::Paused] {
            let (old, new, f) = (busy(status), engine(), file("on"));
            give(&old, &f, NOW);
            take(&new, &f, NOW + 4_000);
            let nap = lock(&new.nap);
            let nap = nap.as_ref().unwrap();
            assert_eq!((nap.track.clone(), nap.shuffle, nap.repeat.as_str()), (song("a"), true, "context"));
            assert!((61_000..61_500).contains(&nap.position_ms));
            assert_eq!(nap.upcoming, lock(&old.upcoming).clone().unwrap());
            assert_eq!(*lock(&new.last_play), Some(json!({ "context_uri": "spotify:playlist:p" })));
            // What was paused stays so; what played is on its way.
            assert_eq!(lock(&new.player).status, if status == Status::Playing { Status::Loading } else { Status::Paused });
            // Only once.
            assert!(!f.exists());
        }
    }

    #[test]
    fn nothing_is_handed_over_that_is_old_foreign_or_empty() {
        let f = file("not");
        let nothing = |new: &Arc<Shared>| lock(&new.nap).is_none() && lock(&new.player).status == Status::Idle;
        give(&busy(Status::Playing), &f, NOW);
        let new = engine();
        take(&new, &f, NOW + FRESH_MS + 1);
        assert!(nothing(&new) && !f.exists());
        // The music is on another device.
        let away = busy(Status::Playing);
        away.here.store(false, std::sync::atomic::Ordering::SeqCst);
        give(&away, &f, NOW);
        assert!(!f.exists());
        give(&engine(), &f, NOW);
        assert!(!f.exists());
        std::fs::write(&f, "{\"at\":1").unwrap();
        let new = engine();
        take(&new, &f, NOW);
        assert!(nothing(&new) && !f.exists());
    }

    #[test]
    fn a_sleeping_player_hands_over_what_it_dreams_of() {
        let (old, new, f) = (engine(), engine(), file("nap"));
        *lock(&old.nap) = Some(sound::Nap {
            track: song("n"),
            position_ms: 9_000,
            shuffle: false,
            repeat: "off".into(),
            upcoming: Vec::new(),
            seek: Some(12_000),
            skips: Vec::new(),
        });
        give(&old, &f, NOW);
        take(&new, &f, NOW);
        let nap = lock(&new.nap);
        assert_eq!(nap.as_ref().map(|n| (n.track.uri.as_str(), n.position_ms)), Some(("n", 12_000)));
    }
}
