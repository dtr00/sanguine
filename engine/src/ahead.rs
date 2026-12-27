//! Having ready what the person may open next. The window says what is on screen and what the pointer is on, the likeliest
//! first; each time that replaces what it said before. One after another these are read from Spotify, as far as `budget`
//! allows, and saved where the pages that were opened are. A saved page opens at once, so nothing is held in memory for it.

use std::collections::HashMap;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::budget::{self, For, Not};
use crate::protocol::{Lyrics, Status, Tell};
use crate::{Shared, cache, cover, holders, library, lock, lyrics, news, now_ms, platform, sync, tell};

/// Read at once: one that is on screen and the one under the pointer, or two of those on screen.
const AT_ONCE: usize = 2;

/// A page that couldn't be read ahead, or is too long, isn't tried again for this long, in ms.
const LEFT_ALONE: u64 = 60 * MINUTE;
const MINUTE: u64 = 60_000;

/// What stands for the account's own playlists: how they stand now, and what is in those that changed.
const OWN: &str = "own";
const LYRICS: &str = "lyrics ";
const RADIO: &str = "radio ";

/// What news has read again: the list of playlists, the liked songs, whether these changed at all, the settings the account keeps, and
/// its name, and who is blocked. A page is read again by its address, and `LOOK` before one asks only whether it changed.
pub const LIBRARY: &str = "library";
pub const LIKED: &str = "liked";
pub const LIKES: &str = "likes";
pub const SETTINGS: &str = "settings";
pub const ME: &str = "me";
pub const BLOCKED: &str = "blocked";
pub const LOOK: &str = "look ";

/// How long after something was read for news it may be again, in ms: twice as long each time while news of it goes on. Someone who
/// adds 200 songs on a phone causes some twenty reads.
const PACE: u64 = 2_000;
const PACE_MOST: u64 = 15_000;
const PACE_OVER: u64 = MINUTE;

/// How long playlists of the library are left alone while Spotify tells of each change to them, and how soon after such a change it
/// is looked up what is in one of the account's own that nobody has open.
const TOLD_OF: u64 = 6 * 60 * MINUTE;
const OWN_AFTER: u64 = 5 * MINUTE;

/// Songs whose lyrics are kept, in memory only. Each takes some 4 KB.
const LYRICS_KEPT: usize = 8;

/// Covers fetched with a page: as many rows as show, and the first row of an artist's releases.
const ROW_COVERS: usize = 14;
const RELEASE_COVERS: usize = 7;
const COVERS_AT_ONCE: usize = 4;

/// How long the computer's word on whether this is a good time is taken, in ms.
const TIME_GOOD_FOR: u64 = 30_000;

#[derive(Default)]
pub struct Ahead {
    wishes: Mutex<Wishes>,
    news: tokio::sync::Notify,
    words: Mutex<Vec<(String, Lyrics)>>,
}

#[derive(Default)]
struct Wishes {
    /// What is on screen, the likeliest first.
    ids: Vec<String>,
    /// The page under the pointer, for which the window waits for an answer.
    pointed: Option<String>,
    /// Whether the window is the one in use. What was read before is only looked at again then.
    front: bool,
    /// Being read now.
    out: Vec<String>,
    /// Until when each is good, or left alone, in Unix ms.
    good: HashMap<String, u64>,
    /// The page on screen, and those the window has ready.
    open: String,
    held: Vec<String>,
    /// To be read again for news, the oldest first, and when each last was with how often in a row.
    urgent: Vec<String>,
    paced: HashMap<String, (u64, u32)>,
    /// Counts changes, and what the count was at the last one of each page that was asked for here. What was being read of it then
    /// is older than the change. The same for those Spotify told of: then it has to be read once more.
    changes: u64,
    changed: HashMap<String, u64>,
    told: HashMap<String, u64>,
    /// How many changes of a page that were asked for here aren't done yet.
    pending: HashMap<String, usize>,
}

#[derive(Debug, PartialEq)]
enum Step {
    Read(String, For),
    /// The page under the pointer can't be asked about now.
    GiveUp,
    /// Nothing for so many ms, or until there is news.
    Wait(Option<u64>),
}

/// What `good` is thinned out at. A session of many hours passes thousands of pages.
const MOST_NOTED: usize = 1000;

impl Wishes {
    /// `until` says how long what is saved of a page is good for, and `may` whether something may be asked now.
    fn next(&mut self, now: u64, until: impl Fn(&str) -> u64, mut may: impl FnMut(For) -> Result<(), Not>) -> Step {
        if let Some(id) = self.pointed.clone().filter(|id| !self.out.contains(id)) {
            match may(For::Pointed) {
                Ok(()) => return if self.out.len() <= AT_ONCE { Step::Read(id, For::Pointed) } else { Step::Wait(None) },
                Err(Not::Busy(ms)) => return Step::Wait(Some(ms)),
                Err(_) => return Step::GiveUp,
            }
        }
        let mut soonest = u64::MAX;
        for id in self.urgent.iter().filter(|id| !self.out.contains(id) && !self.pending.contains_key(*id)) {
            let due = self.paced.get(id).map_or(0, |(last, n)| last + (PACE << n.min(&8)).min(PACE_MOST));
            if due > now {
                soonest = soonest.min(due);
                continue;
            }
            match may(For::News) {
                Ok(()) if self.out.len() <= AT_ONCE => return Step::Read(id.clone(), For::News),
                Ok(()) | Err(Not::Unseen) => {}
                Err(Not::Busy(ms) | Not::Spent(ms)) => soonest = soonest.min(now + ms),
            }
            break;
        }
        let mut wanted = None;
        for id in &self.ids {
            if self.out.contains(id) || self.pending.contains_key(id) {
                continue;
            }
            let good = *self.good.entry(id.clone()).or_insert_with(|| until(id));
            // Not in use, it has only what was never read.
            if good <= now && (self.front || good == 0) {
                wanted = Some(id.clone());
                break;
            }
            if self.front {
                soonest = soonest.min(good);
            }
        }
        let later = (soonest < u64::MAX).then(|| soonest.saturating_sub(now).max(100));
        let Some(id) = wanted else { return Step::Wait(later) };
        if self.out.len() >= AT_ONCE {
            return Step::Wait(None);
        }
        match may(For::Screen) {
            Ok(()) => Step::Read(id, For::Screen),
            Err(Not::Busy(ms) | Not::Spent(ms)) => Step::Wait(Some(later.map_or(ms, |n| n.min(ms)))),
            Err(Not::Unseen) => Step::Wait(None),
        }
    }

    fn note(&mut self, id: &str, until: u64, now: u64) {
        if self.good.len() >= MOST_NOTED {
            self.good.retain(|_, good| *good > now);
            if self.good.len() >= MOST_NOTED {
                self.good.clear();
            }
        }
        self.good.insert(id.into(), until);
    }

    fn note_change(&mut self, id: &str, here: bool) {
        self.changes += 1;
        let notes = if here { &mut self.changed } else { &mut self.told };
        if notes.len() >= MOST_NOTED {
            // One without a count is taken as it was, so those of the last changes stay.
            let old = self.changes.saturating_sub(MOST_NOTED as u64 / 2);
            notes.retain(|_, at| *at > old);
        }
        notes.insert(id.into(), self.changes);
        self.good.remove(id);
    }

    fn hurry(&mut self, id: &str) {
        if !self.urgent.iter().any(|u| u == id) {
            self.urgent.push(id.into());
        }
    }

    /// Takes `id` out of the news that wait, to be read now.
    fn take_urgent(&mut self, id: &str, now: u64) {
        self.urgent.retain(|u| u != id);
        self.paced.retain(|_, (last, _)| now < *last + PACE_OVER);
        let n = self.paced.get(id).map_or(0, |(_, n)| n + 1);
        self.paced.insert(id.into(), (now, n));
    }
}

/// Stands for how page `id` is now. See `as_it_was`.
pub fn now_is(shared: &Shared, id: &str) -> u64 {
    lock(&shared.ahead.wishes).changed.get(id).copied().unwrap_or(0)
}

/// Whether nothing was changed here on page `id` since `then`, and nothing asked for is still to happen. Otherwise what was read of it
/// since may be from before that, and would bring back what was changed.
pub fn as_it_was(shared: &Shared, id: &str, then: u64) -> bool {
    let w = lock(&shared.ahead.wishes);
    !w.pending.contains_key(id) && w.changed.get(id).copied().unwrap_or(0) == then
}

/// The same for what Spotify told of page `id`.
pub fn told(shared: &Shared, id: &str) -> u64 {
    lock(&shared.ahead.wishes).told.get(id).copied().unwrap_or(0)
}

/// Page `id` was saved as it was read since `then`. It is in doubt again when Spotify told of a change meanwhile.
pub fn saved_since(shared: &Shared, id: &str, then: u64) -> bool {
    let changed = told(shared, id) != then;
    if changed {
        cache::doubt(id);
    }
    !changed
}

/// The person changed page `id` here, and Spotify has yet to hear of it.
pub fn change_begins(shared: &Shared, id: &str) {
    let mut w = lock(&shared.ahead.wishes);
    w.note_change(id, true);
    // The list of playlists has their names and which there are.
    w.note_change(LIBRARY, true);
    *w.pending.entry(id.into()).or_default() += 1;
}

/// It has, or wouldn't.
pub fn change_ends(shared: &Shared, id: &str) {
    let mut w = lock(&shared.ahead.wishes);
    w.note_change(id, true);
    w.note_change(LIBRARY, true);
    let left = w.pending.get(id).map_or(0, |n| n.saturating_sub(1));
    if left == 0 {
        w.pending.remove(id)
    } else {
        w.pending.insert(id.into(), left)
    };
    drop(w);
    shared.ahead.news.notify_one();
}

/// Has `id`, which is one of the names above, read soon because it changed elsewhere.
pub fn look_soon(shared: &Shared, id: &str) {
    let mut w = lock(&shared.ahead.wishes);
    w.note_change(id, false);
    w.hurry(id);
    drop(w);
    shared.ahead.news.notify_one();
}

/// Playlist `id` changed elsewhere. What is saved of it is in doubt from now on. It is read again at once where it shows or is held ready
/// in the window, and otherwise when its turn comes or it is opened.
pub fn list_changed(shared: &Shared, id: &str) {
    cache::doubt(id);
    let (open, held) = {
        let mut w = lock(&shared.ahead.wishes);
        w.note_change(id, false);
        let (open, held) = (w.open == id, w.held.iter().any(|h| h == id));
        if open || held {
            w.hurry(id);
        }
        if lock(&shared.own).contains_key(id) {
            let soon = now_ms() + OWN_AFTER;
            w.good.entry(OWN.into()).and_modify(|good| *good = soon.min(*good));
        }
        (open, held)
    };
    if !open {
        // Read anew before it is changed from here.
        lock(&shared.rows).remove(id);
    }
    if held {
        tell(Tell::Guessed { id: id.into(), done: false });
    }
    shared.ahead.news.notify_one();
}

/// Spotify tells of changes from now on, or no longer does. How long pages are good for depends on that.
pub fn listening(shared: &Shared, on: bool) {
    shared.known.since.store(if on { now_ms() } else { 0 }, SeqCst);
    lock(&shared.ahead.wishes).good.clear();
    shared.ahead.news.notify_one();
}

/// Whether Spotify would have told of any change to playlist `id` since it was `read`. It tells of those in the library.
pub fn told_of(shared: &Shared, id: &str, read: u64) -> bool {
    let since = shared.known.since.load(SeqCst);
    since > 0 && read >= since && lock(&shared.known.listed).contains(id)
}

/// How long page `id`, which was read at `read`, is good for on screen.
fn good_for(shared: &Shared, id: &str, read: u64) -> u64 {
    if told_of(shared, id, read) || id == OWN && shared.known.since.load(SeqCst) > 0 { TOLD_OF } else { life(id) }
}

/// How long what was read is good for, in ms, before it is asked about again. An album hardly ever changes.
pub fn life(id: &str) -> u64 {
    match id {
        OWN => 15 * MINUTE,
        _ if id.starts_with("spotify:album:") || id.starts_with(RADIO) => 7 * 24 * 60 * MINUTE,
        _ if id.starts_with("spotify:artist:") || id.starts_with(library::USER) => 24 * 60 * MINUTE,
        _ => 30 * MINUTE,
    }
}

/// Whether a page that is opened is taken as it was `read`. A playlist that Spotify tells of is until it does, and any other for ten
/// minutes, or for one while the line is there: then nothing else is behind for longer.
pub fn is_fresh(shared: &Shared, id: &str, read: Option<u64>) -> bool {
    let Some(read) = read else { return false };
    let least = if library::playlist_id(id).is_err() && !id.starts_with(library::USER) {
        life(id).min(6 * 60 * MINUTE)
    } else if shared.known.since.load(SeqCst) > 0 {
        MINUTE
    } else {
        10 * MINUTE
    };
    told_of(shared, id, read) || now_ms() < read + least
}

fn good_until(shared: &Shared, id: &str) -> u64 {
    if let Some(uri) = id.strip_prefix(LYRICS) {
        return if known_lyrics(shared, uri).is_some() { u64::MAX } else { 0 };
    }
    if let Some(of) = id.strip_prefix(RADIO) {
        return lock(&shared.radios).get(of).map_or(0, |(_, at)| at + life(id));
    }
    page_read(id).map_or(0, |at| at + good_for(shared, id, at))
}

/// When what is saved of page `id` was read. An artist's page is there when both of its halves are.
fn page_read(id: &str) -> Option<u64> {
    if id.starts_with("spotify:artist:") {
        return cache::list_read(id).zip(cache::albums_read(id)).map(|(a, b)| a.min(b));
    }
    if id.starts_with(library::USER) { cache::person_read(id) } else { cache::list_read(id) }
}

/// The window says what is on screen, and whether anyone sees it.
pub fn wish(shared: &Shared, ids: Vec<String>, seen: bool, front: bool, open: String, held: Vec<String>) {
    budget::seen(seen);
    {
        let mut w = lock(&shared.ahead.wishes);
        (w.ids, w.front, w.open, w.held) = (ids, front, open, held);
        w.ids.truncate(80);
    }
    shared.ahead.news.notify_one();
}

/// The pointer is on a link to page `id`, or presses it. What is saved shows in the window at once, and it is told when the page is
/// as Spotify has it, or won't be before it is opened.
pub async fn guess(shared: Arc<Shared>, id: String) {
    sync::show_known(&shared, &id);
    let saved = sync::show_again(&shared, &id).await.is_some();
    if saved && is_fresh(&shared, &id, page_read(&id)) {
        return tell(Tell::Guessed { id, done: true });
    }
    let before = lock(&shared.ahead.wishes).pointed.replace(id);
    if let Some(id) = before {
        tell(Tell::Guessed { id, done: false });
    }
    shared.ahead.news.notify_one();
}

/// The person opened page `id` themselves, which needs no guess any more.
pub fn opened(shared: &Shared, id: &str) {
    cache::keep_opened(id);
    let mut w = lock(&shared.ahead.wishes);
    if w.pointed.as_deref() == Some(id) && !w.out.iter().any(|o| o == id) {
        w.pointed = None;
        drop(w);
        tell(Tell::Guessed { id: id.into(), done: false });
    }
}

pub fn forget(shared: &Shared) {
    *lock(&shared.ahead.wishes) = Wishes::default();
    lock(&shared.ahead.words).clear();
}

/// Reads what is wished for, for as long as the account is signed in. Asleep unless there is something to do.
pub async fn stay(shared: Arc<Shared>) {
    let mut work = tokio::task::JoinSet::new();
    let mut good_time = (0, false);
    loop {
        while work.try_join_next().is_some() {}
        let connected = shared.session().is_some_and(|s| !s.is_invalid());
        let starting = lock(&shared.player).status == Status::Loading;
        let changing = shared.known.busy();
        let may = |what| {
            if starting || changing && what == For::News {
                Err(Not::Busy(500))
            } else if connected {
                budget::may(what)
            } else {
                Err(Not::Unseen)
            }
        };
        let step = lock(&shared.ahead.wishes).next(now_ms(), |id| good_until(&shared, id), may);
        let wait = match step {
            Step::Read(id, what) => {
                if now_ms() > good_time.0 {
                    good_time = (now_ms() + TIME_GOOD_FOR, platform::desktop::good_time().await);
                }
                // A look at a computer that is locked or pays for what it loads. The page under the pointer proves the first wrong.
                if !good_time.1 {
                    give_up(&shared);
                    Some(TIME_GOOD_FOR)
                } else {
                    let mut w = lock(&shared.ahead.wishes);
                    w.out.push(id.clone());
                    if what == For::News {
                        w.take_urgent(&id, now_ms());
                    }
                    drop(w);
                    let mine = shared.clone();
                    work.spawn(async move { read(&mine, id, what).await });
                    // Two that start together would both find the budget as it was.
                    Some(0)
                }
            }
            Step::GiveUp => {
                give_up(&shared);
                Some(0)
            }
            Step::Wait(ms) => ms,
        };
        let sleep = async {
            match wait {
                Some(0) => tokio::task::yield_now().await,
                Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = sleep => {}
            () = shared.ahead.news.notified() => {}
            () = shared.up.notified() => {}
            Some(_) = work.join_next() => {}
        }
    }
}

/// The page under the pointer isn't asked about before it is opened.
fn give_up(shared: &Shared) {
    let id = lock(&shared.ahead.wishes).pointed.take();
    if let Some(id) = id {
        tell(Tell::Guessed { id, done: false });
    }
}

async fn read(shared: &Shared, id: String, what: For) {
    let _busy = crate::Busy::new();
    let began = now_ms();
    let show = what != For::Screen;
    let (then, told) = (now_is(shared, &id), told(shared, &id));
    let got = budget::as_guess(read_one(shared, &id, what)).await;
    let changed = !as_it_was(shared, &id, then) || !saved_since(shared, &id, told);
    let now = now_ms();
    // What a request in between held back is no trouble of Spotify's.
    let stopped = budget::may(For::Pointed).is_err_and(|n| n == Not::Unseen);
    if !stopped && !changed {
        budget::went(!got.as_ref().is_err_and(|e| !library::said_no(e)) && now < began + 4 * budget::SLOW);
    }
    if let Err(e) = &got {
        // Neither which page nor whose.
        log::info!("ahead: {e}");
    }
    let done = matches!(got, Ok(true));
    {
        let mut w = lock(&shared.ahead.wishes);
        w.out.retain(|o| *o != id);
        let until = if stopped || changed {
            0
        } else if id == OWN && !done {
            now + PACE
        } else if !done {
            now + LEFT_ALONE
        } else if id.starts_with(LYRICS) {
            u64::MAX
        } else {
            now + good_for(shared, &id, now)
        };
        if what != For::News {
            w.note(&id, until, now);
        } else if changed || !done && !got.as_ref().is_err_and(library::said_no) {
            // It is still to be known.
            w.hurry(&id);
        }
        if w.pointed.as_ref() == Some(&id) {
            w.pointed = None;
        }
    }
    shared.ahead.news.notify_one();
    if what == For::News && !lock(&shared.ahead.wishes).held.contains(&id) {
        return;
    }
    if show {
        tell(Tell::Guessed { id: id.clone(), done: done && !changed });
    }
    let page = id.strip_prefix(RADIO).and_then(|of| lock(&shared.radios).get(of).map(|(list, _)| list.id.clone())).unwrap_or(id);
    if done && page.starts_with("spotify:") && !page.starts_with(library::USER) {
        budget::as_guess(read_covers(shared, &page)).await;
    }
}

/// Reads one thing. Answers whether all of it is here now.
async fn read_one(shared: &Shared, id: &str, what: For) -> Result<bool, library::Fail> {
    let session = shared.session().filter(|s| !s.is_invalid()).ok_or("no connection to Spotify")?;
    if what == For::News {
        return news::read(shared, &session, id).await;
    }
    let show = what == For::Pointed;
    if id == OWN {
        return holders::read_changed(shared, &session).await;
    }
    if let Some(uri) = id.strip_prefix(LYRICS) {
        let Some(words) = lyrics::ahead(&session, uri).await? else { return Ok(false) };
        keep_lyrics(shared, uri, words);
        return Ok(true);
    }
    if let Some(of) = id.strip_prefix(RADIO) {
        let Some(list) = sync::find_radio(shared, &session, of).await? else { return Ok(false) };
        return Box::pin(read_one(shared, &list.id, For::Screen)).await;
    }
    if id.starts_with(library::USER) {
        cache::save_person(id, &library::person(&session, id).await?);
        return Ok(true);
    }
    let (page, _) = tokio::join!(sync::read_page(shared, &session, id, show), sync::know_maker(shared, id, show));
    page
}

/// Has the covers that show first on the saved page `id` here. They are fetched once the page itself is over, so that nothing waits
/// for them.
async fn read_covers(shared: &Shared, id: &str) {
    let Some(session) = shared.session().filter(|s| !s.is_invalid()) else { return };
    for some in covers(id).await.chunks(COVERS_AT_ONCE) {
        let all = futures_util::future::join_all(some.iter().map(|url| cover::ahead(shared, &session, url))).await;
        if all.contains(&false) {
            return;
        }
    }
}

/// The covers that show first on the saved page `id`.
async fn covers(id: &str) -> Vec<String> {
    let id = id.to_string();
    let read = tokio::task::spawn_blocking(move || {
        let mut urls: Vec<String> = Vec::new();
        if let Some((photo, albums)) = id.starts_with("spotify:artist:").then(|| cache::albums(&id)).flatten() {
            urls.push(photo);
            urls.extend(albums.into_iter().take(RELEASE_COVERS).map(|a| a.cover));
        }
        let rows = if id.starts_with("spotify:artist:") {
            5
        } else if id.starts_with("spotify:album:") {
            1
        } else {
            ROW_COVERS
        };
        let mut n = 0;
        cache::list(&id, |_, song| {
            if n < rows {
                urls.push(song.cover);
            }
            n += 1;
        });
        let mut had = std::collections::HashSet::new();
        urls.retain(|u| !u.is_empty() && had.insert(u.clone()));
        urls
    });
    read.await.unwrap_or_default()
}

fn keep_lyrics(shared: &Shared, uri: &str, words: Lyrics) {
    let mut kept = lock(&shared.ahead.words);
    if kept.len() >= LYRICS_KEPT {
        kept.remove(0);
    }
    kept.push((uri.into(), words));
}

/// The lyrics of the song `uri`, if they were read ahead.
pub fn known_lyrics(shared: &Shared, uri: &str) -> Option<Lyrics> {
    lock(&shared.ahead.words).iter().find(|(u, _)| u == uri).map(|(_, l)| l.clone())
}

/// What waits to be read for news.
#[cfg(test)]
pub fn waiting(shared: &Shared) -> Vec<String> {
    lock(&shared.ahead.wishes).urgent.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Budget;
    use crate::budget::tests::seen_budget;

    const T: u64 = 1_000 * 60 * MINUTE;

    fn wishes(ids: &[&str]) -> Wishes {
        Wishes { ids: ids.iter().map(|i| i.to_string()).collect(), front: true, ..Default::default() }
    }

    fn reads(id: &str, what: For) -> Step {
        Step::Read(id.into(), what)
    }

    #[test]
    fn the_likeliest_is_read_first_and_the_page_under_the_pointer_before_it() {
        let mut w = wishes(&["here", "a", "b", "c"]);
        let until = |id: &str| if id == "here" { T + MINUTE } else { 0 };
        assert_eq!(w.next(T, until, |_| Ok(())), reads("a", For::Screen));
        w.out.push("a".into());
        assert_eq!(w.next(T, until, |_| Ok(())), reads("b", For::Screen));
        w.out.push("b".into());
        // Two at once, and one more for the pointer.
        assert_eq!(w.next(T, until, |_| Ok(())), Step::Wait(None));
        w.pointed = Some("far".into());
        assert_eq!(w.next(T, until, |_| Ok(())), reads("far", For::Pointed));
        w.out.push("far".into());
        w.pointed = Some("other".into());
        assert_eq!(w.next(T, until, |_| Ok(())), Step::Wait(None));
        // The person moved on: what was wished for before is gone with the list.
        (w.ids, w.pointed, w.out) = (vec!["z".into()], None, Vec::new());
        assert_eq!(w.next(T, until, |_| Ok(())), reads("z", For::Screen));
    }

    #[test]
    fn nothing_is_read_twice_while_it_is_good_and_old_pages_only_while_the_window_is_in_use() {
        let mut w = wishes(&["a", "b"]);
        w.note("a", T + 5 * MINUTE, T);
        w.note("b", T + 9 * MINUTE, T);
        let next = |w: &mut Wishes, now| w.next(now, |_| unreachable!(), |_| Ok(()));
        assert_eq!(next(&mut w, T), Step::Wait(Some(5 * MINUTE)));
        assert_eq!(next(&mut w, T + 5 * MINUTE), reads("a", For::Screen));
        w.front = false;
        assert_eq!(next(&mut w, T + 5 * MINUTE), Step::Wait(None));
        // What was never read still is.
        w.note("b", 0, T);
        assert_eq!(next(&mut w, T), reads("b", For::Screen));
    }

    #[test]
    fn the_page_under_the_pointer_is_given_up_when_nothing_may_be_asked_and_waits_for_the_person() {
        let mut w = wishes(&["a"]);
        w.pointed = Some("p".into());
        assert_eq!(w.next(T, |_| 0, |_| Err(Not::Busy(300))), Step::Wait(Some(300)));
        assert_eq!(w.next(T, |_| 0, |_| Err(Not::Spent(9_000))), Step::GiveUp);
        w.pointed = None;
        assert_eq!(w.next(T, |_| 0, |_| Err(Not::Spent(9_000))), Step::Wait(Some(9_000)));
        assert_eq!(w.next(T, |_| 0, |_| Err(Not::Unseen)), Step::Wait(None));
    }

    /// What reading `id` takes: the first time, and when it is only asked whether it changed.
    fn cost(id: &str, had: bool) -> u64 {
        match id {
            OWN => 1,
            _ if id.starts_with(LYRICS) => 1,
            _ if id.starts_with(RADIO) => 4,
            _ if id.contains("album") => 3,
            _ if id.contains("artist") => 5,
            _ => {
                if had {
                    1
                } else {
                    3
                }
            }
        }
    }

    struct Person {
        /// Opens another page every so many ms, with as many links on screen.
        opens: u64,
        links: u64,
        /// Whether each page and song is new to this computer. Otherwise it is any day but the first: the albums were all read in the
        /// last week, half of the artists in the last day, and of the playlists it is only asked whether they changed.
        all_new: bool,
    }

    /// Goes through `hours` with that person and answers how many guesses were asked for in each minute, and how many pages noted.
    fn session(who: &Person, hours: u64) -> (Vec<u64>, usize) {
        let (mut w, mut b): (Wishes, Budget) = (wishes(&[]), seen_budget());
        let mut minutes = vec![0; hours as usize * 60];
        let mut had = std::collections::HashSet::new();
        let mut under_way: Vec<(u64, String)> = Vec::new();
        let until = |id: &str| {
            if !who.all_new && (id.contains("album") || id.starts_with(RADIO) || id.contains("artist") && id.len().is_multiple_of(2)) {
                T + 24 * 60 * MINUTE
            } else {
                0
            }
        };
        for at in (0..hours * 60 * MINUTE).step_by(500) {
            let now = T + at;
            if at % who.opens == 0 {
                let (page, song) = (at / who.opens, at / 210_000);
                let songs = if who.all_new { song } else { song % 40 };
                let mut ids = vec![
                    format!("{LYRICS}{songs}"),
                    format!("{LYRICS}{}", songs + 1),
                    format!("spotify:artist:{}", songs / 3),
                    format!("spotify:album:{}", songs / 2),
                ];
                let first = if who.all_new { page * who.links } else { page % 5 * who.links };
                ids.extend((0..who.links).map(|i| match i % 6 {
                    0 | 3 => format!("spotify:album:s{}", first + i),
                    1 => format!("spotify:artist:s{}", first + i),
                    _ => format!("spotify:playlist:{}", first + i),
                }));
                ids.extend([OWN.into(), format!("{RADIO}{songs}")]);
                w.ids = ids;
            }
            under_way.retain(|(over, id)| {
                if *over <= now {
                    w.out.retain(|o| o != id);
                    w.note(id, now + if id.starts_with(LYRICS) { 60 * MINUTE } else { life(id) }, now);
                }
                *over > now
            });
            while let Step::Read(id, _) = w.next(now, until, |what| b.may(now, what)) {
                let n = cost(&id, !who.all_new || had.contains(&id));
                had.insert(id.clone());
                (0..n).for_each(|_| b.spend(now));
                minutes[(at / MINUTE) as usize] += n;
                w.out.push(id.clone());
                under_way.push((now + 300 * n, id));
            }
        }
        (minutes, w.good.len())
    }

    /// Prints what the chart is drawn from: `cargo test an_hour -- --nocapture`.
    #[test]
    fn an_hour_of_guesses_stays_within_the_budget_and_nothing_grows_over_hours() {
        let typical = session(&Person { opens: 90_000, links: 24, all_new: false }, 1).0;
        let brisk = session(&Person { opens: 20_000, links: 40, all_new: true }, 1).0;
        eprintln!("typical {typical:?}\nworst {brisk:?}\nin all {} and {}", typical.iter().sum::<u64>(), brisk.iter().sum::<u64>());
        assert!(typical.iter().sum::<u64>() < brisk.iter().sum::<u64>());
        assert!(brisk.iter().sum::<u64>() <= 475, "{}", brisk.iter().sum::<u64>());
        let (day, noted) = session(&Person { opens: 20_000, links: 40, all_new: true }, 6);
        assert!(day[60..].chunks(60).all(|hour| hour.iter().sum::<u64>() <= 370) && noted <= MOST_NOTED, "{noted}");
    }

    fn shared() -> Arc<Shared> {
        Arc::new(Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50))
    }

    #[tokio::test]
    async fn an_opened_page_and_the_lyrics_read_ahead_need_no_connection() {
        let shared = shared();
        let id = format!("spotify:album:open{}", std::process::id());
        cache::save_list(&id, "", &[], &[]);
        // Without a connection this returns at once only because nothing is asked.
        tokio::time::timeout(Duration::from_secs(5), sync::load(shared.clone(), id.clone())).await.unwrap();
        assert!(good_until(&shared, &id) > now_ms() && good_until(&shared, "spotify:album:never") == 0);
        lock(&shared.ahead.words).push(("spotify:track:a".into(), Lyrics { by: "Ann".into(), ..Default::default() }));
        assert_eq!(known_lyrics(&shared, "spotify:track:a").unwrap().by, "Ann");
        assert_eq!((good_until(&shared, "lyrics spotify:track:a"), good_until(&shared, "lyrics spotify:track:b")), (u64::MAX, 0));
        // The next account sees none of it.
        forget(&shared);
        assert!(known_lyrics(&shared, "spotify:track:a").is_none());
    }

    #[tokio::test]
    async fn a_page_that_is_pointed_at_and_then_opened_is_waited_for_no_more() {
        let shared = shared();
        lock(&shared.ahead.wishes).pointed = Some("p".into());
        opened(&shared, "other");
        assert!(lock(&shared.ahead.wishes).pointed.is_some());
        opened(&shared, "p");
        assert!(lock(&shared.ahead.wishes).pointed.is_none());
        // One that is being read already goes on, and what is opened finds it done.
        *lock(&shared.ahead.wishes) = Wishes { pointed: Some("p".into()), out: vec!["p".into()], ..Default::default() };
        opened(&shared, "p");
        assert!(lock(&shared.ahead.wishes).pointed.is_some());
    }

    /// What the engine holds for all this at the very most, after any number of hours.
    #[test]
    fn what_is_held_in_memory_has_a_ceiling() {
        let shared = shared();
        let line = |i| (i, "A line of a song of some length, as they are".to_string());
        let ((), kept, _) = crate::counted::cost(|| {
            for n in 0..500 {
                keep_lyrics(&shared, &format!("spotify:track:{n:022}"), Lyrics { lines: (0..70).map(line).collect(), ..Default::default() });
            }
            let mut w = lock(&shared.ahead.wishes);
            w.ids = (0..80).map(|n| format!("spotify:playlist:{n:022}")).collect();
            for n in 0..20_000 {
                w.note(&format!("spotify:playlist:{n:022}"), T + n, T);
            }
        });
        eprintln!("held ahead at the most: {kept} bytes");
        assert!(lock(&shared.ahead.words).len() == LYRICS_KEPT && kept < 400_000, "{kept}");
    }

    #[test]
    fn many_changes_of_one_playlist_are_a_few_reads_and_the_last_one_is_seen() {
        let (mut w, mut b) = (wishes(&[]), seen_budget());
        let (mut reads, mut last_change) = (Vec::new(), 0);
        for at in (0..280_000).step_by(100) {
            let now = T + at;
            // Someone adds a song every second for 200 seconds.
            if at < 200_000 && at % 1000 == 0 {
                w.note_change("p", false);
                w.hurry("p");
                last_change = at;
            }
            if let Step::Read(id, what) = w.next(now, |_| 0, |what| b.may(now, what)) {
                assert_eq!((id.as_str(), what), ("p", For::News));
                w.take_urgent(&id, now);
                b.spend(now);
                reads.push(at);
            }
        }
        assert!(reads[0] == 0 && reads.len() <= 20, "{reads:?}");
        assert!(*reads.last().unwrap() >= last_change && *reads.last().unwrap() <= last_change + PACE_MOST);
        // A minute later the next change is seen at once again.
        w.hurry("p");
        assert_eq!(w.next(T + 280_000, |_| 0, |_| Ok(())), Step::Read("p".into(), For::News));
    }

    #[test]
    fn news_waits_for_the_budget_and_for_what_is_changed_here() {
        let mut w = wishes(&["a"]);
        w.hurry("p");
        assert_eq!(w.next(T, |_| 0, |_| Err(Not::Spent(9_000))), Step::Wait(Some(9_000)));
        assert_eq!(w.next(T, |_| 0, |_| Err(Not::Unseen)), Step::Wait(None));
        w.pending.insert("p".into(), 1);
        w.pending.insert("a".into(), 1);
        assert_eq!(w.next(T, |_| 0, |_| Ok(())), Step::Wait(None));
        w.pending.clear();
        // Nor is it forgotten.
        assert_eq!(w.next(T, |_| 0, |_| Ok(())), Step::Read("p".into(), For::News));
    }

    #[tokio::test]
    async fn playlists_are_left_alone_while_spotify_tells_of_them_and_looked_at_again_when_it_no_longer_does() {
        let shared = shared();
        let ids = ["listed", "other"].map(|n| format!("spotify:playlist:{:0>22}", format!("{n}{}", std::process::id())));
        lock(&shared.known.listed).insert(ids[0].clone());
        let left = |id: &str| good_until(&shared, id).saturating_sub(now_ms()).div_ceil(MINUTE);
        let ago = |id: &str, minutes: u64| is_fresh(&shared, id, Some(now_ms() - minutes * MINUTE));
        ids.iter().for_each(|id| cache::save_list(id, "", &[], &[]));
        assert_eq!((left(&ids[0]), ago(&ids[0], 5), ago(&ids[0], 11)), (30, true, false));
        // What was read before the line was there may have changed meanwhile.
        shared.known.since.store(now_ms() + MINUTE, SeqCst);
        assert_eq!((left(&ids[0]), ago(&ids[0], 5)), (30, false));
        shared.known.since.store(now_ms() - 60 * MINUTE, SeqCst);
        assert_eq!((left(&ids[0]), ago(&ids[0], 50)), (6 * 60, true));
        // Nothing is told of one that isn't in the library.
        assert_eq!((left(&ids[1]), ago(&ids[1], 2)), (30, false));
        lock(&shared.ahead.wishes).good.insert(ids[0].clone(), u64::MAX);
        listening(&shared, false);
        assert!(lock(&shared.ahead.wishes).good.is_empty() && left(&ids[0]) == 30);
    }
}

/// Reads a few pages of each kind from a real account the way they are read ahead of time, and only by hand: `SANGUINE_LOGIN` is the
/// engine's folder, of which the login is read in place and nothing is written. What is saved goes to a folder of the test. Prints
/// kinds, counts and ms, never whose or which.
#[cfg(test)]
mod on_the_account {
    use super::*;
    use crate::budget::tests::{counts, only};

    /// Requests made for all of it, beside those of logging in.
    const MOST: f64 = 25.0;

    #[tokio::test]
    #[ignore = "needs a real login"]
    async fn check_reading_ahead() {
        let Some(folder) = std::env::var_os("SANGUINE_LOGIN") else { return println!("SANGUINE_LOGIN must name the engine's folder") };
        let login = std::fs::read(std::path::Path::new(&folder).join("credentials.json"));
        let Some(login) = login.ok().and_then(|l| serde_json::from_slice(&l).ok()) else { return println!("no login there") };
        // Without a cache there is nowhere for it to save anything.
        let session = librespot_core::Session::new(librespot_core::SessionConfig::default(), None);
        session.spclient().set_strategy(librespot_core::spclient::RequestStrategy::TryTimes(1));
        if library::in_time(session.connect(login, false)).await.is_err() {
            return println!("couldn't connect");
        }
        let shared = Arc::new(Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50));
        *lock(&shared.session) = Some(session.clone());
        only(MOST);
        let step = async |kind: &str, id: &str, what: For| {
            let (before, began) = (counts().0, std::time::Instant::now());
            // One that began is finished, so the last may be a little over. Six is the most that a page takes.
            if f64::from(before) + 6.0 > MOST {
                return println!("{kind:32} left out, the budget is spent");
            }
            if let Err(Not::Spent(_)) = budget::may(For::Pointed) {
                return println!("{kind:32} left out, Spotify wants fewer requests");
            }
            // On its own, or all of these together would be too much for the test's stack.
            let got = Box::pin(budget::as_guess(read_one(&shared, id, what))).await;
            // An error may hold an address, which isn't printed.
            let said = match &got {
                Ok(true) => "read",
                Ok(false) => "not read: too long, or there is none",
                Err(e) if library::said_no(e) => "Spotify said no",
                Err(_) => "failed",
            };
            println!("{kind:32} {:2} requests {:5} ms  {said}", counts().0 - before, began.elapsed().as_millis());
        };
        step("the library", LIBRARY, For::News).await;
        let lists = cache::playlists().unwrap_or_default();
        let songs_of = |id: &str| {
            let mut songs = Vec::new();
            cache::list(id, |_, s| songs.push(s));
            songs
        };
        let pick = |mine: bool, spotify: bool| lists.iter().find(|p| p.mine == mine && (p.owner == library::SPOTIFY) == spotify).map(|p| p.id.clone());
        let picked: Vec<_> = [("own playlist", pick(true, false)), ("someone else's playlist", pick(false, false)), ("playlist by Spotify", pick(false, true))]
            .into_iter()
            .filter_map(|(kind, id)| Some((kind, id?)))
            .collect();
        for (kind, id) in &picked {
            step(kind, id, For::Screen).await;
        }
        if let Some((_, id)) = picked.last() {
            cache::doubt(id);
            step("the same again, in doubt", id, For::Screen).await;
        }
        let songs: Vec<_> = picked.iter().flat_map(|(_, id)| songs_of(id)).collect();
        println!("{:32} {} songs, {} without a title", "on these playlists", songs.len(), songs.iter().filter(|s| s.title.is_empty()).count());
        if let Some(song) = songs.first() {
            step("album", &song.album_uri, For::Screen).await;
            step("lyrics", &format!("{LYRICS}{}", song.uri), For::Screen).await;
            step("artist", &song.artist_uri, For::Screen).await;
            println!(
                "{:32} {} songs, {} popular, {} releases",
                "on the album and the artist",
                songs_of(&song.album_uri).len(),
                songs_of(&song.artist_uri).len(),
                cache::albums(&song.artist_uri).map_or(0, |(_, a)| a.len())
            );
            println!("{:32} {} lines", "in the lyrics", known_lyrics(&shared, &song.uri).map_or(0, |l| l.lines.len()));
        }
        if let Some(them) = lists.iter().find(|p| !p.mine && p.owner != library::SPOTIFY) {
            step("profile", &format!("{}{}", library::USER, them.owner), For::Screen).await;
        }
        step("whether liked songs changed", LIKES, For::News).await;
        if let Some(song) = songs.last() {
            step("radio", &format!("{RADIO}{}", song.uri), For::Screen).await;
        }
        session.shutdown();
        let (asked, refused, troubles) = counts();
        println!("in all {asked} requests, {refused} refused, {troubles} slow or failed");
    }
}
