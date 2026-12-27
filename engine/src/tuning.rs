//! What Spotify keeps about how songs follow each other: crossfade and gapless. It keeps them for the account, so they are
//! the same on every device of the person.

use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

use librespot_core::Session;

use crate::kept_sound::{self, Found, Value, Whose};
use crate::library::Fail;
use crate::protocol::{Ask, Tell, Tune};
use crate::{Shared, cache, tell};

const GAPLESS: u32 = 9;
const CROSSFADE: u32 = 10;
/// In ms.
const CROSSFADE_FOR: u32 = 11;

/// The longest crossfade that Spotify's own app offers, in seconds.
const LONGEST: u32 = 12;

/// One of each kind of `Tune`, at the place its `kind` says.
type Tunes = [Tune; 3];

#[derive(Default)]
pub struct Tuning {
    /// How often each kind was changed.
    asked: [AtomicU64; 3],
    /// What they were when Spotify last said so. Held while they are read or changed.
    known: tokio::sync::Mutex<Option<Tunes>>,
}

impl Tuning {
    /// Whether they are read or changed now.
    pub fn busy(&self) -> bool {
        self.known.try_lock().is_err()
    }

    /// The next account has its own.
    pub async fn forget(&self) {
        *self.known.lock().await = None;
    }
}

impl Tune {
    fn kind(self) -> usize {
        match self {
            Tune::Gapless(_) => 0,
            Tune::Crossfade(_) => 1,
            Tune::CrossfadeFor(_) => 2,
        }
    }

    /// The same within what Spotify's own app allows.
    fn within(self) -> Tune {
        if let Tune::CrossfadeFor(seconds) = self { Tune::CrossfadeFor(seconds.min(LONGEST)) } else { self }
    }

    fn field(self) -> (u32, Value) {
        match self {
            Tune::Gapless(on) => (GAPLESS, Value::On(on)),
            Tune::Crossfade(on) => (CROSSFADE, Value::On(on)),
            Tune::CrossfadeFor(seconds) => (CROSSFADE_FOR, Value::Number(seconds * 1000)),
        }
    }
}

/// What was never set is as Spotify's own app has it then.
fn tunes(found: &Found) -> Tunes {
    let seconds = kept_sound::count(found, CROSSFADE_FOR).map_or(5, |ms| (ms.min(LONGEST * 1000) + 500) / 1000);
    [
        Tune::Gapless(kept_sound::on(found, GAPLESS).unwrap_or(true)),
        Tune::Crossfade(kept_sound::on(found, CROSSFADE).unwrap_or(false)),
        Tune::CrossfadeFor(seconds),
    ]
}

async fn read(session: &Session) -> Result<Tunes, Fail> {
    Ok(tunes(&kept_sound::read(session, Whose::Account, &[GAPLESS, CROSSFADE, CROSSFADE_FOR]).await?))
}

/// Tells the window what they were when Spotify last said.
pub fn show_saved() {
    for tune in cache::tunes().unwrap_or_default() {
        tell(Tell::Tuned { tune, refused: false });
    }
}

/// Tells the window what they are. When they can't be read they are not told, and so not offered.
pub async fn show(shared: &Shared) {
    let tuning = &shared.tuning;
    let asked = tuning.asked.each_ref().map(|n| n.load(SeqCst));
    let mut known = tuning.known.lock().await;
    let Some(session) = shared.session_soon().await else { return };
    match read(&session).await {
        Ok(all) => {
            *known = Some(all);
            cache::save_tunes(&all);
            for tune in all {
                // One changed meanwhile waits its turn, and tells what came of it.
                if tuning.asked[tune.kind()].load(SeqCst) == asked[tune.kind()] {
                    tell(Tell::Tuned { tune, refused: false });
                }
            }
        }
        Err(e) => log::warn!("crossfade and gapless: {e}"),
    }
}

/// Makes one change, and tells the window what it then is. Of several of a kind in a row only the last is made.
pub async fn choose(shared: &Shared, to: Tune) {
    let (to, tuning) = (to.within(), &shared.tuning);
    let asked = &tuning.asked[to.kind()];
    let mine = asked.fetch_add(1, SeqCst) + 1;
    let mut known = tuning.known.lock().await;
    if asked.load(SeqCst) != mine {
        return;
    }
    let made = match shared.session_soon().await {
        Some(session) => change(&session, to, &mut known).await,
        None => Err("no connection to Spotify".into()),
    };
    if asked.load(SeqCst) != mine {
        return;
    }
    let refused = made.is_err();
    if let Err(e) = made {
        log::error!("sound setting: {e}");
        tell(Tell::Notice { why: "Couldn’t change the setting", fix: "Try again later", of: Some(Ask::Tune { tune: to }) });
    }
    if let Some(all) = *known {
        cache::save_tunes(&all);
        tell(Tell::Tuned { tune: all[to.kind()], refused });
    }
}

async fn change(session: &Session, to: Tune, known: &mut Option<Tunes>) -> Result<(), Fail> {
    let (id, value) = to.field();
    kept_sound::write(session, Whose::Account, id, value).await?;
    // Read back, as an answer without an error doesn't say that it was taken.
    let now = kept_sound::after_change(|| read(session), |now| now.contains(&to)).await?;
    settle(now, to, known)
}

/// Notes what Spotify has now, and whether that is what was wanted.
fn settle(now: Tunes, to: Tune, known: &mut Option<Tunes>) -> Result<(), Fail> {
    *known = Some(now);
    if now.contains(&to) { Ok(()) } else { Err("Spotify kept the old one".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kept_sound::{answer, found_in};

    fn told(fields: &[(u32, Value)]) -> Tunes {
        tunes(&found_in(&answer(Whose::Account, fields), Whose::Account).unwrap())
    }

    #[test]
    fn each_is_read_as_it_is_written() {
        let all = [Tune::Gapless(false), Tune::Crossfade(true), Tune::CrossfadeFor(7)];
        assert_eq!(told(&all.map(Tune::field)), all);
        assert_eq!(all.map(Tune::kind), [0, 1, 2]);
    }

    #[test]
    fn what_was_never_set_is_as_spotify_has_it() {
        assert_eq!(told(&[(CROSSFADE, Value::On(true))]), [Tune::Gapless(true), Tune::Crossfade(true), Tune::CrossfadeFor(5)]);
        // Not past what can be shown.
        assert_eq!(told(&[(CROSSFADE_FOR, Value::Number(u32::MAX))])[2], Tune::CrossfadeFor(12));
        assert_eq!(Tune::CrossfadeFor(90).within(), Tune::CrossfadeFor(12));
    }

    #[test]
    fn a_change_spotify_does_not_take_goes_back() {
        let mut known = None;
        let old = [Tune::Gapless(true), Tune::Crossfade(true), Tune::CrossfadeFor(5)];
        assert!(settle(old, Tune::CrossfadeFor(7), &mut known).is_err());
        assert_eq!(known, Some(old));
        assert!(settle(old, Tune::Crossfade(true), &mut known).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_answer_right_after_a_change_is_not_taken_for_a_refusal() {
        let looks = std::cell::Cell::new(0);
        let read = |new_from: u32| {
            looks.set(looks.get() + 1);
            let now = looks.get() >= new_from;
            async move { Ok::<_, Fail>(now) }
        };
        assert!(kept_sound::after_change(|| read(3), |now| *now).await.unwrap() && looks.get() == 3);
        // One that is never taken ends with what Spotify has.
        looks.set(0);
        assert!(!kept_sound::after_change(|| read(9), |now| *now).await.unwrap() && looks.get() == 4);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn of_several_changes_in_a_row_only_the_last_is_made() {
        let shared = std::sync::Arc::new(Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50));
        let held = shared.tuning.known.lock().await;
        let ask = |tune: Tune| {
            let shared = shared.clone();
            tokio::spawn(async move { choose(&shared, tune).await })
        };
        let all = [ask(Tune::CrossfadeFor(1)), ask(Tune::CrossfadeFor(2)), ask(Tune::CrossfadeFor(3))];
        tokio::task::yield_now().await;
        drop(held);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        // Only that one went on to wait for a connection.
        assert_eq!(all.each_ref().map(|t| t.is_finished()), [true, true, false]);
        all[2].abort();
    }
}
