//! What may play by itself: whether music goes on with suggestions once it ends, and whether explicit
//! songs are passed over. Soloist can be told neither, so its reports are watched and it is corrected. It passes over blocked
//! artists itself, but hears of a new one late, so those are watched for too.

use std::collections::HashSet;
use std::sync::atomic::Ordering::SeqCst;

use crate::playback::{self, begin, stopped};
use crate::protocol::{Player, Queued, Song, Status};
use crate::{Shared, library, lock, sync};

/// Songs passed over in a row before giving up on a list whose end isn't known.
const MOST_PASSED: u32 = 50;

/// How long the player gets to do as it was told before it is told again, in ms.
const PATIENCE: u64 = 3_000;

/// How close to its end a song has to be for the music to have ended rather than been paused, in ms.
const NEAR_END: u32 = 1_500;

/// What counts now.
#[derive(Clone, Default)]
pub struct Rules {
    pub autoplay: bool,
    pub explicit: bool,
    /// The addresses of artists. Soloist passes over their songs by itself, once it has heard that they are blocked.
    pub blocked: HashSet<String>,
}

impl Rules {
    pub fn of(shared: &Shared) -> Rules {
        let blocked = shared.blocked.ids();
        let set = lock(&shared.settings);
        Rules { autoplay: set.autoplay, explicit: set.explicit, blocked }
    }

    /// Whether `song` may play. One not known to be explicit may.
    pub fn allows(&self, song: &Song) -> bool {
        (self.explicit || song.explicit != Some(true)) && !self.blocked.contains(&song.artist_uri)
    }
}

/// What to do about something the player reported.
#[derive(Debug, PartialEq)]
pub enum Act {
    Nothing,
    /// Go this many songs on.
    Skip(u32),
    /// A suggestion nobody wants started: say nothing of it, and pause it when `tell` is set.
    Hold {
        tell: bool,
    },
    /// It has been paused. The player rests at the start of this song, the last that was wanted.
    Rest(Song),
    /// The music ended after this song: go on with ones like it.
    Alike(Song),
    /// Only songs that may not play are left.
    Stop,
}

/// A song further down the queue that the player was told to go to. The ones passed on the way are left to it.
#[derive(Clone)]
pub struct Jump {
    to: String,
    /// How many times that song still has to come: the queue may hold it before the place that was meant, too.
    times: usize,
    until: u64,
}

impl Jump {
    /// To the `n`-th of the songs `upcoming`, asked for at `clock`.
    pub fn to(upcoming: &[Queued], n: u32, clock: u64) -> Option<Jump> {
        let there = upcoming.get(..n as usize)?;
        let to = there.last()?.song.uri.clone();
        Some(Jump { times: there.iter().filter(|q| q.song.uri == to).count(), to, until: clock + PATIENCE })
    }
}

/// What has been seen of the running player so far.
#[derive(Default)]
pub struct Watch {
    upcoming: Vec<Queued>,
    /// The song that played when `upcoming` was listed.
    listed_at: String,
    /// Songs that are only there because the player suggests them.
    suggested: HashSet<String>,
    /// The last song looked at, whether it may play, and when that was decided.
    judged: Option<(String, bool, u64)>,
    /// Whether that song was let through and has yet to be looked at for being explicit.
    unrated: bool,
    /// The last song that could play.
    last: Song,
    passed: u32,
    holding: bool,
    jump: Option<Jump>,
    choice: u64,
}

impl Watch {
    /// Takes in a full list of what is coming up while `playing` plays.
    pub fn listed(&mut self, upcoming: &[Queued], playing: &str) {
        self.suggested.extend(upcoming.iter().filter(|q| q.from == "autoplay").map(|q| q.song.uri.clone()));
        // One that was also asked for comes before the suggestions, and is no suggestion until it has played.
        for q in upcoming.iter().filter(|q| q.from != "autoplay") {
            self.suggested.remove(&q.song.uri);
        }
        (self.upcoming, self.listed_at) = (upcoming.to_vec(), playing.into());
    }

    /// Notes request number `choice` for a song. What was known belongs to the music before it.
    pub fn chosen(&mut self, choice: u64) {
        if self.choice != choice {
            *self = Watch { choice, last: std::mem::take(&mut self.last), ..Default::default() };
        }
    }

    /// The songs after `uri`, if that is known.
    fn after(&self, uri: &str) -> Option<&[Queued]> {
        if self.listed_at == uri {
            return Some(&self.upcoming);
        }
        let at = self.upcoming.iter().position(|q| q.song.uri == uri)?;
        Some(&self.upcoming[at + 1..])
    }

    /// Whether the player was told something it has yet to do, so that it has to be looked at again.
    pub fn unsettled(&self) -> bool {
        self.jump.is_some() || self.judged.as_ref().is_some_and(|(_, fine, _)| !*fine)
    }

    pub fn jumps(&mut self, jump: Option<Jump>) {
        if jump.is_some() {
            self.jump = jump;
        }
    }

    /// Whether the player is still on its way to a song further on, now that it went from `before` to `uri`.
    fn on_its_way(&mut self, before: &str, uri: &str, clock: u64) -> bool {
        let Some(jump) = &mut self.jump else { return false };
        if before != uri && jump.to == uri {
            jump.times = jump.times.saturating_sub(1);
        }
        if jump.times == 0 || clock >= jump.until {
            self.jump = None;
        }
        self.jump.is_some()
    }

    /// What to do now that the player went from `before` to `now`. `quiet` is whether a pause was asked for.
    pub fn next(&mut self, set: &Rules, before: &Player, now: &Player, quiet: bool, clock: u64) -> Act {
        let uri = &now.track.uri;
        if !matches!(now.status, Status::Playing | Status::Loading) {
            if std::mem::take(&mut self.holding) {
                // It may play again from there, even if it is suggested further on too.
                (self.judged, self.unrated) = (Some((self.last.uri.clone(), true, clock)), true);
                return Act::Rest(self.last.clone());
            }
            self.judged.take_if(|(_, fine, _)| !*fine);
            return if set.autoplay && !quiet && self.ended(before, clock) { Act::Alike(before.track.clone()) } else { Act::Nothing };
        }
        if uri.is_empty() || self.on_its_way(&before.track.uri, uri, clock) {
            return Act::Nothing;
        }
        if let Some((judged, fine, at)) = &self.judged
            && judged == uri
            && (*fine || clock < at + PATIENCE)
            && !(self.unrated && !set.allows(&now.track))
        {
            self.unrated &= !set.explicit && now.track.explicit.is_none();
            return if self.holding { Act::Hold { tell: false } } else { Act::Nothing };
        }
        let unwanted = !set.autoplay && self.suggested.contains(uri);
        let fine = !unwanted && set.allows(&now.track);
        self.judged = Some((uri.clone(), fine, clock));
        self.unrated = fine && !set.explicit && now.track.explicit.is_none();
        self.holding = unwanted && !self.last.uri.is_empty();
        if fine {
            (self.last, self.passed) = (now.track.clone(), 0);
            return Act::Nothing;
        }
        if unwanted {
            return if self.holding { Act::Hold { tell: true } } else { Act::Stop };
        }
        self.passed += 1;
        match self.after(uri) {
            Some([]) if set.autoplay => Act::Alike(now.track.clone()),
            Some(rest) if !rest.iter().any(|q| set.allows(&q.song) && (set.autoplay || q.from != "autoplay")) => Act::Stop,
            _ if self.passed > MOST_PASSED => Act::Stop,
            // Copies of it right behind go with it: the player's reports don't tell them apart.
            rest => Act::Skip(1 + rest.unwrap_or_default().iter().take_while(|q| q.song.uri == *uri).count() as u32),
        }
    }

    /// Whether `before` played to its end with nothing after it.
    fn ended(&self, before: &Player, clock: u64) -> bool {
        let there = before.status == Status::Playing && before.repeat == "off" && before.track.ms > 0;
        there && crate::sound::place(before, clock) + NEAR_END >= before.track.ms && self.after(&before.track.uri).is_some_and(<[_]>::is_empty)
    }
}

/// Goes on with the radio of `song`, unless something else is wanted by then.
pub async fn play_alike(shared: &Shared, song: Song, number: u64) {
    look_and_play(shared, song, number).await;
    let _ = shared.going_on.compare_exchange(number, 0, SeqCst, SeqCst);
}

/// Gives up a radio that hasn't been heard yet.
pub fn stop_going_on(shared: &Shared) {
    let number = shared.going_on.swap(0, SeqCst);
    if number > 0 && shared.is_latest_play(number) {
        shared.next_play(true);
        shared.change(|p| p.status = Status::Paused);
    }
}

async fn look_and_play(shared: &Shared, song: Song, number: u64) {
    match find_alike(shared, &song).await {
        Ok(Some((session, list, first))) => {
            if shared.is_latest_play(number) {
                let plan = playback::play(&list, &first, None, Vec::new(), 0);
                playback::intend(shared, &plan, &first);
                begin(shared, &session, number, plan).await;
            }
        }
        Ok(None) => stopped(shared, number, "No similar songs found. Pick a song to play."),
        Err(e) => {
            log::error!("similar songs: {e}");
            stopped(shared, number, "Couldn’t get similar songs. Pick a song to play.");
        }
    }
}

/// The radio of `song`, and the first in it that is another song and may play.
async fn find_alike(shared: &Shared, song: &Song) -> Result<Option<(librespot_core::Session, String, String)>, library::Fail> {
    let session = shared.session_soon().await.ok_or("no connection to Spotify")?;
    let Some(list) = library::read(&session, || library::radio(&session, &song.uri)).await? else { return Ok(None) };
    let uris = library::read(&session, || library::list(&session, &list)).await?.uris;
    let (songs, _) = sync::known_songs(shared, &session, &uris[..uris.len().min(library::BATCH)]).await?;
    let set = Rules::of(shared);
    let first = songs.into_iter().find(|s| s.uri != song.uri && set.allows(s));
    Ok(first.map(|s| (session, list, s.uri)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: u32 = 200_000;

    fn song(uri: &str) -> Song {
        Song { uri: uri.into(), ms: LONG, explicit: Some(uri.starts_with('x')), ..Default::default() }
    }

    fn at(uri: &str, status: Status, position_ms: u32) -> Player {
        Player { status, track: song(uri), position_ms, repeat: "off".into(), ..Default::default() }
    }

    fn playing(uri: &str) -> Player {
        at(uri, Status::Playing, 0)
    }

    /// `a b *c`: a star is a suggestion.
    fn coming(songs: &str) -> Vec<Queued> {
        songs
            .split_whitespace()
            .map(|s| Queued {
                song: song(s.trim_start_matches('*')),
                from: if s.starts_with('*') { "autoplay" } else { "context" }.into(),
                ..Default::default()
            })
            .collect()
    }

    fn set(autoplay: bool, explicit: bool) -> Rules {
        Rules { autoplay, explicit, ..Default::default() }
    }

    #[test]
    fn suggestions_play_only_while_autoplay_is_on() {
        for on in [true, false] {
            let (mut w, set) = (Watch::default(), set(on, true));
            w.listed(&coming("b *c *d"), "a");
            assert_eq!(w.next(&set, &Player::default(), &playing("a"), false, 0), Act::Nothing);
            assert_eq!(w.next(&set, &playing("a"), &playing("b"), false, 0), Act::Nothing);
            let got = w.next(&set, &playing("b"), &playing("c"), false, 0);
            if on {
                assert_eq!(got, Act::Nothing);
                continue;
            }
            assert_eq!(got, Act::Hold { tell: true });
            // It is told once, and again only when it doesn't listen.
            assert_eq!(w.next(&set, &playing("c"), &playing("c"), false, 100), Act::Hold { tell: false });
            assert_eq!(w.next(&set, &playing("c"), &playing("c"), false, PATIENCE), Act::Hold { tell: true });
            assert_eq!(w.next(&set, &playing("c"), &at("c", Status::Paused, 0), false, PATIENCE), Act::Rest(song("b")));
            // Played again from there, it is a song like any other.
            assert_eq!(w.next(&set, &playing("c"), &playing("b"), false, PATIENCE), Act::Nothing);
        }
    }

    #[test]
    fn a_suggestion_already_playing_isnt_cut_off() {
        let mut w = Watch::default();
        w.listed(&coming("*c *d"), "a");
        assert_eq!(w.next(&set(true, true), &playing("a"), &playing("c"), false, 0), Act::Nothing);
        let off = set(false, true);
        assert_eq!(w.next(&off, &playing("c"), &at("c", Status::Paused, 5), true, 9_000), Act::Nothing);
        assert_eq!(w.next(&off, &playing("c"), &playing("c"), false, 9_000), Act::Nothing);
        assert_eq!(w.next(&off, &playing("c"), &playing("d"), false, 9_000), Act::Hold { tell: true });
    }

    #[test]
    fn a_queued_song_plays_even_if_it_is_suggested_further_on() {
        let (mut w, off) = (Watch::default(), set(false, true));
        w.listed(&coming("b *c *b"), "a");
        assert_eq!(w.next(&off, &playing("a"), &playing("b"), false, 0), Act::Nothing);
        w.listed(&coming("*c *b"), "b");
        w.next(&off, &playing("b"), &playing("c"), false, 0);
        assert_eq!(w.next(&off, &playing("c"), &playing("b"), false, 0), Act::Hold { tell: true });
    }

    #[test]
    fn the_song_it_rests_at_plays_again_even_if_it_is_suggested_further_on() {
        let (mut w, off) = (Watch::default(), set(false, true));
        w.listed(&coming("b *c *b"), "a");
        assert_eq!(w.next(&off, &playing("a"), &playing("b"), false, 0), Act::Nothing);
        w.listed(&coming("*c *b"), "b");
        assert_eq!(w.next(&off, &playing("b"), &playing("c"), false, 0), Act::Hold { tell: true });
        assert_eq!(w.next(&off, &playing("c"), &at("c", Status::Paused, 0), false, 0), Act::Rest(song("b")));
        assert_eq!(w.next(&off, &at("c", Status::Paused, 0), &playing("b"), false, 9_000), Act::Nothing);
    }

    #[test]
    fn an_explicit_song_it_rests_at_plays_again_only_while_those_may() {
        let rested = |before: &Rules| {
            let mut w = Watch::default();
            w.listed(&coming("*c"), "x");
            assert_eq!(w.next(&set(false, true), &playing("a"), &playing("x"), false, 0), Act::Nothing);
            assert_eq!(w.next(before, &playing("x"), &playing("c"), false, 0), Act::Hold { tell: true });
            assert_eq!(w.next(before, &playing("c"), &at("c", Status::Paused, 0), false, 0), Act::Rest(song("x")));
            w
        };
        let (on, off) = (set(false, true), set(false, false));
        // Switched off while it played, or while the player rests at it.
        for before in [&off, &on] {
            assert_eq!(rested(before).next(&off, &at("x", Status::Paused, 0), &playing("x"), false, 9_000), Act::Stop);
        }
        // Switched off once it plays again, it plays to its end.
        let mut w = rested(&on);
        assert_eq!(w.next(&on, &at("x", Status::Paused, 0), &playing("x"), false, 9_000), Act::Nothing);
        assert_eq!(w.next(&off, &playing("x"), &playing("x"), false, 9_100), Act::Nothing);
    }

    #[test]
    fn a_chosen_song_plays_even_if_it_was_suggested_before() {
        let (mut w, off) = (Watch::default(), set(false, true));
        w.listed(&coming("*c"), "a");
        w.chosen(1);
        assert_eq!(w.next(&off, &playing("a"), &playing("c"), false, 0), Act::Nothing);
    }

    #[test]
    fn the_end_of_the_music_goes_on_with_songs_like_it() {
        let end = |repeat: &str, left: &str, position: u32, quiet: bool, on: bool| {
            let mut w = Watch::default();
            w.listed(&coming(left), "a");
            let before = Player { repeat: repeat.into(), ..at("a", Status::Playing, position) };
            w.next(&set(on, true), &before, &at("a", Status::Idle, 0), quiet, 0)
        };
        assert_eq!(end("off", "", LONG - 200, false, true), Act::Alike(song("a")));
        for (repeat, left, position, quiet, on) in [
            ("off", "", LONG - 200, false, false),
            ("off", "", LONG - 200, true, true),
            ("off", "", 90_000, false, true),
            ("off", "b", LONG, false, true),
            ("context", "", LONG, false, true),
        ] {
            assert_eq!(end(repeat, left, position, quiet, on), Act::Nothing);
        }
    }

    #[test]
    fn explicit_songs_are_passed_over_one_at_a_time() {
        let (mut w, off) = (Watch::default(), set(true, false));
        w.listed(&coming("x1 x2 b"), "a");
        assert_eq!(w.next(&off, &playing("a"), &at("x1", Status::Loading, 0), false, 0), Act::Skip(1));
        assert_eq!(w.next(&off, &playing("x1"), &playing("x1"), false, 50), Act::Nothing);
        assert_eq!(w.next(&off, &playing("x1"), &playing("x2"), false, 90), Act::Skip(1));
        assert_eq!(w.next(&off, &playing("x2"), &playing("b"), false, 200), Act::Nothing);
        assert_eq!(Watch::default().next(&set(true, true), &playing("a"), &playing("x1"), false, 0), Act::Nothing);
    }

    #[test]
    fn songs_of_a_blocked_artist_are_passed_over_and_one_that_plays_already_isnt() {
        let by = |uri: &str| Player { track: Song { artist_uri: "ann".into(), ..song(uri) }, ..playing(uri) };
        let list = |uris: &str| {
            coming(uris)
                .into_iter()
                .map(|q| Queued { song: Song { artist_uri: if q.song.uri.starts_with('n') { "ann" } else { "bob" }.into(), ..q.song }, ..q })
                .collect::<Vec<_>>()
        };
        let blocks = Rules { blocked: ["ann".to_string()].into(), ..set(false, true) };
        let mut w = Watch::default();
        w.listed(&list("n1 n2 b"), "a");
        assert_eq!(w.next(&blocks, &playing("a"), &by("n1"), false, 0), Act::Skip(1));
        assert_eq!(w.next(&blocks, &by("n1"), &by("n2"), false, 50), Act::Skip(1));
        assert_eq!(w.next(&blocks, &by("n2"), &playing("b"), false, 90), Act::Nothing);
        let mut w = Watch::default();
        w.listed(&list("n2"), "n1");
        assert_eq!(w.next(&blocks, &playing("a"), &by("n1"), false, 0), Act::Stop);
        let mut w = Watch::default();
        assert_eq!(w.next(&set(false, true), &playing("a"), &by("n1"), false, 0), Act::Nothing);
        assert_eq!(w.next(&blocks, &by("n1"), &by("n1"), false, 50), Act::Nothing);
    }

    #[test]
    fn a_song_found_to_be_explicit_only_later_is_passed_over_then() {
        let (mut w, off) = (Watch::default(), set(true, false));
        w.listed(&coming("x1 b"), "a");
        let early = Player { track: Song { explicit: None, ..song("x1") }, ..playing("x1") };
        assert_eq!(w.next(&off, &playing("a"), &early, false, 0), Act::Nothing);
        assert_eq!(w.next(&off, &early, &early, false, 50), Act::Nothing);
        assert_eq!(w.next(&off, &early, &playing("x1"), false, 90), Act::Skip(1));
        assert_eq!(w.next(&off, &playing("x1"), &playing("x1"), false, 100), Act::Nothing);
        // One that played already when explicit songs were switched off plays to its end.
        let mut w = Watch::default();
        assert_eq!(w.next(&set(true, true), &playing("a"), &early, false, 0), Act::Nothing);
        assert_eq!(w.next(&off, &early, &playing("x1"), false, 90), Act::Nothing);
    }

    #[test]
    fn the_same_explicit_song_twice_is_passed_over_at_once() {
        for (listed, at) in [("x x b", "a"), ("x b", "x")] {
            let (mut w, off) = (Watch::default(), set(true, false));
            w.listed(&coming(listed), at);
            assert_eq!(w.next(&off, &playing("a"), &playing("x"), false, 0), Act::Skip(2));
            // Were it to play on all the same, it is told again.
            assert!(w.unsettled());
            assert_ne!(w.next(&off, &playing("x"), &playing("x"), false, PATIENCE), Act::Nothing);
        }
    }

    #[test]
    fn a_song_picked_in_the_queue_is_reached_past_explicit_ones() {
        // The one meant is the second `b`.
        let songs = coming("x1 b x2 b c");
        let (mut w, off) = (Watch::default(), set(true, false));
        w.listed(&songs, "a");
        w.jumps(Jump::to(&songs, 4, 0));
        for (before, now) in [("a", "x1"), ("x1", "b"), ("b", "x2"), ("x2", "b")] {
            assert_eq!(w.next(&off, &playing(before), &playing(now), false, 10), Act::Nothing);
        }
        assert!(!w.unsettled());
        // An explicit one after that is passed over as ever, and so is one it never got beyond.
        assert_eq!(w.next(&off, &playing("b"), &playing("x2"), false, 20), Act::Skip(1));
        w.jumps(Jump::to(&songs, 4, 20));
        assert_eq!(w.next(&off, &playing("b"), &playing("x1"), false, 30), Act::Nothing);
        assert_eq!(w.next(&off, &playing("x1"), &playing("x1"), false, 20 + PATIENCE), Act::Skip(1));
        assert!(Jump::to(&songs, 9, 0).is_none() && Jump::to(&songs, 0, 0).is_none());
    }

    #[test]
    fn switching_autoplay_off_ends_the_search_for_songs() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let number = shared.next_play(false);
        shared.going_on.store(number, SeqCst);
        stop_going_on(&shared);
        assert!(!shared.is_latest_play(number) && shared.wanted.borrow().quiet);
        // A song picked meanwhile plays on.
        let older = shared.next_play(false);
        shared.going_on.store(older, SeqCst);
        let newer = shared.next_play(false);
        stop_going_on(&shared);
        assert!(shared.is_latest_play(newer) && !shared.wanted.borrow().quiet);
    }

    #[test]
    fn a_list_with_nothing_else_stops() {
        let next = |left: &str, autoplay: bool| {
            let mut w = Watch::default();
            w.listed(&coming(left), "x1");
            w.next(&set(autoplay, false), &playing("a"), &playing("x1"), false, 0)
        };
        assert_eq!(next("x2 x3", true), Act::Stop);
        assert_eq!(next("x2 *b", true), Act::Skip(1));
        assert_eq!(next("x2 *b", false), Act::Stop);
        assert_eq!(next("", true), Act::Alike(song("x1")));
        assert_eq!(next("", false), Act::Stop);
        // Without knowing what follows, it doesn't go on for ever.
        let (mut w, off) = (Watch::default(), set(true, false));
        let acts: Vec<Act> = (0..=MOST_PASSED).map(|i| w.next(&off, &playing("a"), &playing(&format!("x{i}")), false, 0)).collect();
        assert!(acts[..acts.len() - 1].iter().all(|a| *a == Act::Skip(1)) && acts.last() == Some(&Act::Stop));
    }
}
