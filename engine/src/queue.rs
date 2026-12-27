//! Taking songs out of what is coming up, and putting them elsewhere in it. Soloist can't be told to, so Spotify is asked
//! the way its own apps ask: with the whole queue as it should be. The window shows it at once, and as it was when that fails.

use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use crate::protocol::{Ask, Queued, Tell};
use crate::{Shared, lock, others, playback, sound, tell};

/// How long the player gets to list its queue, and how long until the song has left it. That takes it up to 2 seconds.
const LISTS_IN: Duration = Duration::from_secs(2);
const LEAVES_IN: Duration = Duration::from_secs(5);

/// How long after a removed song was asked for again it has to be there. By then the player also did as an older removal said.
const BACK_IN: Duration = Duration::from_millis(2_500);

/// How many removals can still be undone.
const UNDOES: usize = 100;

/// How many songs the window is told.
const SHOWN: usize = 50;

/// A song that was removed. Those of a list are remembered while it plays, since the player reads the list again when it
/// shuffles or was asleep.
#[derive(Debug, Clone, PartialEq)]
struct Gone {
    uri: String,
    uid: String,
    from: String,
    /// Where the player still has it.
    at: Option<usize>,
    /// The song that comes after it and stays. The same one further on is the next round of a list on repeat.
    before: Option<String>,
    /// Whether the player may bring it back, maybe under another uid.
    returns: bool,
    /// The window's number for this, and where it had the song.
    asked: u64,
    n: usize,
    /// The number of the first of those it was removed with.
    batch: u64,
}

/// A song as it was before it was removed: the one after it, and its place.
#[derive(Debug, Clone, PartialEq)]
struct Removed {
    asked: u64,
    q: Queued,
    before: Option<Name>,
    place: usize,
    /// Set once it is asked for again as a song queued by hand: the uids its address had until then.
    known: Option<Vec<String>>,
}

/// A song that is to come just before another, or last. The player doesn't have it there yet.
#[derive(Debug, Clone, PartialEq)]
struct Move {
    song: Name,
    before: Option<Name>,
}

/// A song's address and uid. A song that Spotify moved may have another uid.
type Name = (String, String);

fn name(q: &Queued) -> Name {
    (q.song.uri.clone(), q.uid.clone())
}

/// Where the song `name` is in `list`.
fn find<'a>(list: impl Iterator<Item = &'a Queued> + Clone, name: &Name) -> Option<usize> {
    list.clone().position(|q| q.song.uri == name.0 && q.uid == name.1).or_else(|| list.clone().position(|q| q.song.uri == name.0))
}

/// What brings a song, once it is moved. Spotify's own apps queue one by hand that comes before others queued by hand.
fn source(from: &str, before_queued: bool) -> &str {
    if before_queued { "queue" } else { from }
}

/// Gives songs that were moved in front of queued ones their new source.
fn settle_sources(songs: &mut [Queued]) {
    let mut before_queued = false;
    for q in songs.iter_mut().rev() {
        q.from = source(&q.from, before_queued).into();
        before_queued |= q.from == "queue";
    }
}

/// What the player has coming up, as it last listed it, what was removed from that, and what goes elsewhere in it.
#[derive(Default)]
pub struct Queue {
    all: Vec<Queued>,
    previous: Vec<Queued>,
    /// The song that played then, and how many lists there have been.
    listed_at: String,
    lists: u64,
    /// Whether the player has no more than it listed.
    whole: bool,
    gone: Vec<Gone>,
    moves: Vec<Move>,
    /// What was removed lately, and those of them that are to come up again. The player may not have those yet.
    removed: Vec<Removed>,
    back: Vec<Removed>,
    /// Whether the player started again and has yet to list anything.
    waking: bool,
    /// Whether it also has yet to be given back what it had before it slept. Until then moves can't be told to be over, and
    /// a queue sent to it would lack those songs.
    lacking: bool,
    /// Songs the player was sent past since, and has yet to say so, by address.
    sent: Vec<String>,
    /// The window's number for the last change it asked for.
    asked: u64,
}

impl Queue {
    /// Takes in a full list while `playing` plays.
    pub fn listed(&mut self, all: Vec<Queued>, previous: Vec<Queued>, playing: &str, whole: bool) {
        let mut taken = Vec::new();
        self.gone.retain_mut(|g| {
            if g.at.is_none() && !g.returns {
                return true;
            }
            let end = g.before.as_ref().and_then(|uid| all.iter().position(|q| q.uid == *uid)).unwrap_or(all.len());
            let find = |same: &dyn Fn(&Queued) -> bool| all[..end].iter().enumerate().position(|(i, q)| !taken.contains(&i) && q.song.uri == g.uri && same(q));
            let mut at = find(&|q| q.uid == g.uid);
            if g.returns && at.is_none() {
                at = find(&|q| (q.from == "queue") == (g.from == "queue"));
            }
            let was_there = g.at.is_some();
            g.at = at;
            if let Some(i) = at {
                taken.push(i);
                (g.uid, g.returns) = (all[i].uid.clone(), false);
            }
            // One that was queued by hand doesn't come back once it is out.
            at.is_some() || !was_there || g.from != "queue"
        });
        (self.all, self.previous, self.listed_at, self.whole) = (all, previous, playing.into(), whole);
        self.lists += 1;
        self.sent.clear();
        self.take_requeued();
        self.look_behind();
        if !self.waking || !self.all.is_empty() {
            self.waking = false;
            if !self.lacking && self.wanted() == self.places().collect::<Vec<_>>() {
                self.moves.clear();
            }
        }
    }

    /// The first `far` songs of the list are over, or start now. Until the player lists its songs again, this is what it has.
    fn pass(&mut self, far: usize) {
        self.previous.extend(self.all.drain(..far.min(self.all.len())));
        self.back.iter_mut().for_each(|b| b.place = b.place.saturating_sub(far));
        self.gone.retain_mut(|g| {
            let was_there = g.at.is_some();
            g.at = g.at.and_then(|i| i.checked_sub(far));
            g.at.is_some() || !was_there || g.from != "queue"
        });
    }

    /// The player is sent `far` songs on.
    pub fn send(&mut self, far: usize) {
        self.sent.extend(self.all.iter().take(far).map(|q| q.song.uri.clone()));
        self.pass(far);
    }

    /// The player went on to `uri`: the next song, unless it was sent there.
    pub fn started(&mut self, uri: &str) {
        if let Some(i) = self.sent.iter().position(|sent| sent == uri) {
            self.sent.drain(..=i);
            return;
        }
        let next = self.places().next();
        if let Some(next) = next.filter(|i| self.all[*i].song.uri == uri) {
            self.pass(next + 1);
        }
    }

    /// Notes which song that stays comes after each removed one.
    fn look_behind(&mut self) {
        let stays: Vec<usize> = self.places().collect();
        for g in &mut self.gone {
            if let Some(at) = g.at {
                g.before = stays.iter().find(|i| **i > at).map(|i| self.all[*i].uid.clone());
            }
        }
    }

    /// The places of the songs that weren't removed.
    fn places(&self) -> impl Iterator<Item = usize> {
        (0..self.all.len()).filter(|i| !self.gone.iter().any(|g| g.at == Some(*i)))
    }

    /// The same in the order they are to come in.
    fn wanted(&self) -> Vec<usize> {
        let mut order: Vec<usize> = self.places().collect();
        for m in &self.moves {
            let at = |order: &[usize], name: &Name| find(order.iter().map(|i| &self.all[*i]), name);
            let Some(from) = at(&order, &m.song) else { continue };
            let song = order.remove(from);
            let to = m.before.as_ref().map_or(Some(order.len()), |before| at(&order, before));
            order.insert(to.unwrap_or(from), song);
        }
        order
    }

    /// The songs as they are to be, each with its place in the player's list if it is there.
    fn slots(&self) -> Vec<(Option<usize>, &Queued)> {
        let mut slots: Vec<_> = self.wanted().into_iter().map(|i| (Some(i), &self.all[i])).collect();
        for b in self.back.iter().filter(|b| !self.has(&b.q)) {
            let at = b.before.as_ref().and_then(|before| find(slots.iter().map(|s| s.1), before));
            slots.insert(at.unwrap_or(b.place.min(slots.len())), (None, &b.q));
        }
        slots
    }

    fn has(&self, q: &Queued) -> bool {
        self.all.iter().any(|there| name(there) == name(q))
    }

    fn lined_up(&self) -> Vec<Queued> {
        let mut songs: Vec<Queued> = self.slots().into_iter().map(|s| s.1.clone()).collect();
        if !self.moves.is_empty() || !self.back.is_empty() {
            settle_sources(&mut songs);
        }
        songs
    }

    /// What the window is told. Without `autoplay`, no suggestions.
    pub fn shown(&self, autoplay: bool) -> Vec<Queued> {
        self.lined_up().into_iter().filter(|q| autoplay || q.from != "autoplay").take(SHOWN).collect()
    }

    /// The player's own list, and how far down it the window's `n`-th song is, counted from 1.
    pub fn way_to(&self, n: u32) -> Option<(&[Queued], u32)> {
        let i = self.slots().get((n as usize).checked_sub(1)?)?.0?;
        Some((&self.all, i as u32 + 1))
    }

    /// Removes the song the window has at `n`, counted from 0, or where it has moved to since. `asked` is the window's number
    /// for this. Answers whether it is there.
    fn remove(&mut self, n: usize, uri: &str, uid: &str, asked: u64, batch: u64) -> bool {
        let slots = self.slots();
        let Some(place) = nearest(slots.iter().map(|s| s.1), n, uri, uid) else { return false };
        let (at, q) = (slots[place].0, slots[place].1.clone());
        let before = slots.get(place + 1).map(|s| name(s.1));
        self.back.retain(|b| name(&b.q) != name(&q));
        if at.is_some() {
            self.gone.push(Gone { uri: uri.into(), uid: uid.into(), from: q.from.clone(), at, before: None, returns: false, asked, n, batch });
            self.look_behind();
        }
        self.remember(asked, q, before, place);
        true
    }

    /// Notes what was removed, for `recall`.
    fn remember(&mut self, asked: u64, q: Queued, before: Option<Name>, place: usize) {
        if self.removed.len() == UNDOES {
            self.removed.remove(0);
        }
        self.removed.push(Removed { asked, q, before, place, known: None });
    }

    /// The removal numbered `asked` no longer counts. Answers what it took out, by the uid the player last had for it.
    fn recall(&mut self, asked: u64) -> Option<Removed> {
        let mut removed = self.removed.remove(self.removed.iter().position(|r| r.asked == asked)?);
        if let Some(i) = self.gone.iter().position(|g| g.asked == asked) {
            removed.q.uid = self.gone.remove(i).uid;
        }
        Some(removed)
    }

    /// Of the songs that the numbers `asked` are to bring back, those the player doesn't have, to be queued by hand.
    fn requeue(&mut self, asked: &[u64]) -> Vec<String> {
        let all = &self.all;
        self.back.retain(|b| !asked.contains(&b.asked) || !all.iter().any(|there| name(there) == name(&b.q)));
        let mut uris = Vec::new();
        for b in self.back.iter_mut().filter(|b| asked.contains(&b.asked)) {
            b.known = Some(all.iter().filter(|q| q.song.uri == b.q.song.uri).map(|q| q.uid.clone()).collect());
            uris.push(b.q.song.uri.clone());
        }
        uris.iter().for_each(|uri| self.queues(uri));
        uris
    }

    /// A song that was to come up again and is queued by hand now, for want of its old place, only has to be moved there.
    fn take_requeued(&mut self) {
        let (all, moves) = (&self.all, &mut self.moves);
        // The same song may have been queued more than once.
        let mut taken = Vec::new();
        self.back.retain(|b| {
            let Some(known) = &b.known else { return true };
            let Some(q) = all.iter().find(|q| q.song.uri == b.q.song.uri && q.from == "queue" && !known.contains(&q.uid) && !taken.contains(&&q.uid)) else {
                return true;
            };
            taken.push(&q.uid);
            moves.push(Move { song: name(q), before: b.before.clone() });
            false
        });
    }

    /// Puts the song the window has at `n` at place `to`, counted without it. Answers whether it is there.
    fn reorder(&mut self, n: usize, uri: &str, uid: &str, to: usize) -> bool {
        let mut slots = self.slots();
        let Some(from) = nearest(slots.iter().map(|s| s.1), n, uri, uid) else { return false };
        let (at, q) = slots.remove(from);
        let song = name(q);
        // The window is told of fewer than there are, so its last place isn't the end.
        let before = slots.get(to).map(|s| name(s.1));
        if at.is_some() {
            self.moves.push(Move { song, before });
        } else if let Some(b) = self.back.iter_mut().find(|b| name(&b.q) == song) {
            (b.before, b.place) = (before, to);
        }
        true
    }

    /// Remembers a song taken from place `n` of what a sleeping player had coming up: it has it again when it wakes.
    /// `asked` is 0 for one that wasn't removed but queued by hand instead.
    fn forgo(&mut self, q: Queued, asked: u64, n: usize) {
        self.gone.push(Gone { uri: q.song.uri, uid: q.uid, from: q.from, at: None, before: None, returns: true, asked, n, batch: asked });
    }

    /// The player reads its list again, in another order.
    pub fn shuffled(&mut self) {
        self.moves.clear();
        self.gone.iter_mut().filter(|g| g.from != "queue").for_each(|g| (g.returns, g.before) = (true, None));
    }

    /// The player starts again, with nothing in it yet. `slept` when it is to be given back what it had.
    pub fn restarted(&mut self, slept: bool) {
        (self.all, self.previous) = Default::default();
        self.back.clear();
        self.waking = true;
        self.lacking = slept;
        self.gone.iter_mut().for_each(|g| (g.at, g.returns, g.before) = (None, true, None));
    }

    /// The player has all it had before it slept.
    pub fn restored(&mut self) {
        self.lacking = false;
    }

    /// Whether songs are to come in another order than the player has them.
    pub fn reorders(&self) -> bool {
        !self.moves.is_empty()
    }

    /// Whether the window's `n`-th song, counted from 1, was put back and the player doesn't have it yet.
    pub fn awaits(&self, n: u32) -> bool {
        (n as usize).checked_sub(1).is_some_and(|i| self.slots().get(i).is_some_and(|s| s.0.is_none()))
    }

    /// Other music was chosen. What was queued by hand stays in the player through that.
    pub fn chosen(&mut self) {
        self.gone.retain(|g| g.from == "queue");
        self.moves.clear();
        self.removed.clear();
        self.back.clear();
    }

    /// The music came from another device with its own queue, so nothing noted of the one before counts. The number stays.
    pub fn came_over(&mut self) {
        self.chosen();
        self.gone.clear();
        self.lacking = false;
    }

    /// `uri` is being queued by hand, which one removed while the player slept mustn't take away again.
    pub fn queues(&mut self, uri: &str) {
        self.gone.retain(|g| g.at.is_some() || g.uri != uri || g.from != "queue");
    }

    /// Whether the player still has songs that were removed, or has some elsewhere.
    fn unsettled(&self) -> bool {
        self.gone.iter().any(|g| g.at.is_some()) || self.wanted() != self.places().collect::<Vec<_>>()
    }

    /// The removals that came to nothing, as they were asked for: the window counts each of them as done.
    fn stayed(&self) -> Vec<Ask> {
        let mut batches: Vec<(u64, Vec<&Gone>)> = Vec::new();
        for g in self.gone.iter().filter(|g| g.at.is_some() && g.asked > 0) {
            match batches.iter_mut().find(|b| b.0 == g.batch) {
                Some(batch) => batch.1.push(g),
                None => batches.push((g.batch, vec![g])),
            }
        }
        let named = |g: &Gone| (g.n as u32, g.uri.clone(), g.uid.clone());
        batches
            .into_iter()
            .map(|(batch, songs)| match songs[..] {
                [g] if g.asked == batch => Ask::RemoveFromQueue { n: g.n as u32, uri: g.uri.clone(), uid: g.uid.clone(), asked: g.asked },
                _ => Ask::RemoveAllFromQueue { songs: songs.into_iter().map(named).collect(), asked: batch },
            })
            .collect()
    }

    /// Puts back what the player still has, where it has it.
    fn give_back(&mut self) {
        self.moves.clear();
        self.gone.retain(|g| g.at.is_none());
    }

    /// The command that gives the player its queue as it is to be.
    fn command(&self) -> Value {
        set_queue(self.lined_up().iter(), self.previous.iter())
    }
}

/// Which of `songs` is the one with this address and uid nearest to place `n`.
fn nearest<'a>(songs: impl Iterator<Item = &'a Queued>, n: usize, uri: &str, uid: &str) -> Option<usize> {
    songs.enumerate().filter(|(_, q)| q.song.uri == uri && q.uid == uid).map(|(i, _)| i).min_by_key(|i| i.abs_diff(n))
}

/// The command Spotify's own apps give a player for a queue they changed. The player then has exactly these songs, so none
/// may be missing. It knows each by its uid, just as it reported it.
fn set_queue<'a>(next: impl Iterator<Item = &'a Queued>, previous: impl Iterator<Item = &'a Queued>) -> Value {
    let track = |q: &Queued| {
        let metadata = if q.from == "queue" { json!({ "is_queued": "true" }) } else { json!({}) };
        json!({ "uri": q.song.uri, "uid": q.uid, "provider": q.from, "metadata": metadata })
    };
    json!({ "endpoint": "set_queue", "next_tracks": next.map(track).collect::<Vec<_>>(), "prev_tracks": previous.map(track).collect::<Vec<_>>() })
}

/// Tells the window what is coming up.
pub fn show(shared: &Shared, songs: Vec<Queued>) {
    let removed = lock(&shared.queue).asked;
    tell(Tell::Queue { songs, removed });
}

/// Notes the window's number for a change that isn't made.
pub fn note(shared: &Shared, asked: u64) {
    lock(&shared.queue).asked = asked;
}

/// Tells the window what an awake player has coming up. Answers that.
pub fn show_known(shared: &Shared) -> Vec<Queued> {
    let autoplay = lock(&shared.settings).autoplay;
    let songs = lock(&shared.queue).shown(autoplay);
    *lock(&shared.upcoming) = Some(songs.clone());
    // A change that was under way when the music moved may end after that.
    if others::elsewhere(shared) {
        others::show_queue_again(shared)
    } else {
        show(shared, songs.clone())
    }
    songs
}

/// Removes `songs` from what the window shows, one after another: where each is by then, its address and its uid. They are
/// numbered from `asked` on.
pub fn remove(shared: &Arc<Shared>, songs: &[(u32, String, String)], asked: u64) {
    lock(&shared.queue).asked = last(songs, asked);
    let numbered = || songs.iter().zip(asked..).map(|((n, uri, uid), number)| (*n as usize, uri, uid, number));
    if let Some(nap) = lock(&shared.nap).as_mut() {
        let mut some = false;
        for (n, uri, uid, number) in numbered() {
            let Some(at) = nearest(nap.upcoming.iter(), n, uri, uid) else { continue };
            let q = nap.upcoming.remove(at);
            let mut queue = lock(&shared.queue);
            queue.remember(number, q.clone(), nap.upcoming.get(at).map(name), at);
            queue.forgo(q, number, at);
            some = true;
        }
        if some || lock(&shared.line).is_none() {
            return show(shared, nap.upcoming.clone());
        }
    }
    {
        let mut queue = lock(&shared.queue);
        for (n, uri, uid, number) in numbered() {
            // One that isn't there has started or is over, and the list says so.
            queue.remove(n, uri, uid, number, asked);
        }
    }
    show_known(shared);
    settle_soon(shared);
}

/// The number of the last of `those`, which are numbered from `asked` on.
pub fn last<T>(those: &[T], asked: u64) -> u64 {
    asked + (those.len() as u64).saturating_sub(1)
}

/// Songs that were beside each other when they were taken out come just before one another, and not all before the one after
/// them: the player may bring some back by itself. The last one comes first, for the others to find it there.
fn tied(mut songs: Vec<Removed>) -> Vec<Removed> {
    for i in 1..songs.len() {
        if songs[i - 1].before == songs[i].before {
            songs[i - 1].before = Some(name(&songs[i].q));
        }
    }
    songs.reverse();
    songs
}

/// Has the songs that the removals numbered `removed` took out come up again where they were, one after another. They are
/// numbered from `asked` on.
pub fn put_back(shared: &Arc<Shared>, removed: &[u64], asked: u64) {
    let songs: Vec<Removed> = {
        let mut queue = lock(&shared.queue);
        queue.asked = last(removed, asked);
        removed.iter().zip(asked..).filter_map(|(old, asked)| Some(Removed { asked, ..queue.recall(*old)? })).collect()
    };
    let lost = songs.len() < removed.len();
    let songs = tied(songs);
    if let Some(nap) = lock(&shared.nap).as_mut() {
        for song in songs {
            let at = song.before.as_ref().and_then(|before| find(nap.upcoming.iter(), before));
            nap.upcoming.insert(at.unwrap_or(song.place.min(nap.upcoming.len())), song.q);
        }
        settle_sources(&mut nap.upcoming);
        if lost {
            not_undone(removed.len());
        }
        return show(shared, nap.upcoming.clone());
    }
    let numbers: Vec<u64> = songs.iter().map(|s| s.asked).collect();
    lock(&shared.queue).back.extend(songs);
    show_known(shared);
    if lost {
        not_undone(removed.len());
    }
    if numbers.is_empty() {
        return;
    }
    let account = shared.clone();
    shared.spawn(async move {
        if let Err(e) = come_back(&account, &numbers).await {
            log::error!("undoing a removal: {e}");
            lock(&account.queue).back.retain(|b| !numbers.contains(&b.asked));
            show_known(&account);
            not_undone(numbers.len());
        }
    });
}

fn not_undone(songs: usize) {
    let (why, fix) = if songs == 1 { ("Couldn’t put the song back", "Queue it again") } else { ("Couldn’t put the songs back", "Queue them again") };
    tell(Tell::Notice { why, fix, of: None });
}

/// Has the player take back the songs that the numbers `asked` are about. For a moment it still knows a song by its uid. After
/// that it leaves it out without a word, and the song is queued by hand and moved to its place.
async fn come_back(shared: &Arc<Shared>, asked: &[u64]) -> Result<(), crate::library::Fail> {
    if sound::rehearsing() {
        return Ok(());
    }
    if away(shared) {
        return Err("it plays elsewhere".into());
    }
    let playing = lock(&shared.player).track.uri.clone();
    let ready = |queue: &Queue| !queue.lacking && queue.whole && queue.listed_at == playing;
    if !ready(&lock(&shared.queue)) {
        listed_anew(shared).await;
    }
    // Without waiting for the removal, as every moment counts. Spotify makes the two in their order.
    let command = Some(lock(&shared.queue)).filter(|queue| ready(queue)).map(|queue| queue.command());
    let sent = match command {
        Some(command) => tokio::time::timeout(LEAVES_IN, playback::order(shared, &command)).await.is_ok_and(|sent| sent.is_ok()),
        None => false,
    };
    let due = Instant::now() + if sent { BACK_IN } else { Duration::ZERO };
    let turn = shared.requeueing.lock().await;
    tokio::time::sleep_until(due).await;
    listed_anew(shared).await;
    let uris = lock(&shared.queue).requeue(asked);
    // They are there, or other music was chosen, or they were removed again.
    if uris.is_empty() {
        return Ok(());
    }
    let line = lock(&shared.line).clone().ok_or("the player is gone")?;
    uris.iter().for_each(|uri| line.command("add_to_queue", json!({ "uri": uri })));
    // The player takes a moment for each.
    let until = Instant::now() + LEAVES_IN + Duration::from_millis(100) * uris.len() as u32;
    while lock(&shared.queue).back.iter().any(|b| asked.contains(&b.asked)) {
        if Instant::now() > until {
            return Err("the player didn't take the song".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        listed_anew(shared).await;
    }
    drop(turn);
    settle(shared).await;
    Ok(())
}

/// Puts the song at `n` of what the window shows at place `to`, counted without it. `asked` is the window's number for this.
pub fn reorder(shared: &Arc<Shared>, n: usize, uri: &str, uid: &str, to: usize, asked: u64) {
    lock(&shared.queue).asked = asked;
    if let Some(nap) = lock(&shared.nap).as_mut() {
        if let Some(from) = nearest(nap.upcoming.iter(), n, uri, uid) {
            let before = nap.upcoming.clone();
            let song = nap.upcoming.remove(from);
            let to = to.min(nap.upcoming.len());
            let mut queue = lock(&shared.queue);
            queue.moves.push(Move { song: name(&song), before: nap.upcoming.get(to).map(name) });
            nap.upcoming.insert(to, song);
            settle_sources(&mut nap.upcoming);
            // Those are queued by hand again when it wakes, and not left in their list too.
            for (i, q) in nap.upcoming.iter().enumerate().filter(|(_, q)| q.from == "queue") {
                if let Some(at) = nearest(before.iter(), i, &q.song.uri, &q.uid).filter(|at| before[*at].from != "queue") {
                    queue.forgo(before[at].clone(), 0, 0);
                }
            }
            drop(queue);
            return show(shared, nap.upcoming.clone());
        }
        if lock(&shared.line).is_none() {
            return show(shared, nap.upcoming.clone());
        }
    }
    lock(&shared.queue).reorder(n, uri, uid, to);
    show_known(shared);
    settle_soon(shared);
}

/// The song that was picked doesn't play, and the window has shown it as if it did.
pub fn refused(shared: &Shared) {
    tell(Tell::NotPlayed {});
    tell(Tell::Player { player: lock(&shared.player).clone() });
    // After those: until then the window takes the song off what is coming up, as one that plays.
    let asleep = lock(&shared.nap).as_ref().map(|nap| nap.upcoming.clone());
    match asleep {
        Some(songs) => show(shared, songs),
        None => drop(show_known(shared)),
    }
    tell(Tell::Notice { why: "Couldn’t play this song", fix: "Try again", of: None });
}

/// Plays the song at `n` of what the window shows in place of the one playing, and leaves the others coming up. It has to be
/// the player's next one for that. Where that fails nothing plays, and the window hears of it.
pub fn play(shared: &Arc<Shared>, n: usize, uri: &str, uid: &str, asked: u64) {
    lock(&shared.queue).asked = asked;
    let asleep = lock(&shared.nap).as_mut().map(|nap| {
        let from = nearest(nap.upcoming.iter(), n, uri, uid);
        if let Some(from) = from {
            // Queued by hand, it is there when the player wakes, whatever is in its list. The move makes it the first.
            let mut song = nap.upcoming.remove(from);
            if song.from != "queue" {
                lock(&shared.queue).forgo(song.clone(), 0, 0);
                song.from = "queue".into();
            }
            let before = nap.upcoming.first().map(name);
            lock(&shared.queue).moves.push(Move { song: name(&song), before });
            nap.upcoming.insert(0, song);
        }
        show(shared, nap.upcoming.clone());
        from.is_some()
    });
    if let Some(there) = asleep {
        return if there { crate::requests::answer(shared, Ask::Next) } else { refused(shared) };
    }
    let there = n == 0 || lock(&shared.queue).reorder(n, uri, uid, 0);
    show_known(shared);
    let (account, uri) = (shared.clone(), uri.to_owned());
    shared.spawn(async move {
        if !there || !play_first(&account, &uri).await {
            refused(&account);
        }
    });
}

/// Goes to `uri` once the player has it as its next song. Answers whether that plays.
pub async fn play_first(shared: &Shared, uri: &str) -> bool {
    if !settle(shared).await {
        return false;
    }
    let Some(line) = lock(&shared.line).clone() else { return false };
    let first = lock(&shared.queue).way_to(1).is_some_and(|(all, far)| all[far as usize - 1].song.uri == uri);
    if first {
        playback::next(shared, &line);
    }
    // It may have started by itself meanwhile.
    first || lock(&shared.player).track.uri == uri
}

/// The player listed its queue. Has it lose the songs it brought back, but not while it is being started: `playback`
/// sees to them after that.
pub fn settle_returned(shared: &Arc<Shared>) {
    let free = shared.requeueing.try_lock().is_ok() && shared.starting.try_lock().is_ok() && lock(&shared.nap).is_none();
    if free && lock(&shared.queue).unsettled() {
        settle_soon(shared);
    }
}

fn settle_soon(shared: &Arc<Shared>) {
    let account = shared.clone();
    shared.spawn(async move {
        let _ = settle(&account).await;
    });
}

/// Has the player lose the songs that were removed and put the others where they go. Where that fails all is as it was. One
/// such request is made at a time, for all that was asked by then. Answers whether the player has it so.
pub async fn settle(shared: &Shared) -> bool {
    let _turn = shared.requeueing.lock().await;
    let moves = {
        let queue = lock(&shared.queue);
        if queue.gone.is_empty() && queue.moves.is_empty() || sound::rehearsing() {
            return true;
        }
        !queue.moves.is_empty()
    };
    let fix = if away(shared) {
        None
    } else {
        match take_out(shared).await {
            Ok(()) => return true,
            Err(e) => {
                log::error!("changing the queue: {e}");
                Some("Try again")
            }
        }
    };
    let (still_there, stayed) = {
        let mut queue = lock(&shared.queue);
        let still_there = queue.unsettled();
        let stayed = queue.stayed();
        queue.give_back();
        (still_there, stayed)
    };
    if still_there {
        show_known(shared);
        if moves {
            let (why, fix) = fix.map_or(("Playing on another device", "Move the song there"), |fix| ("Couldn’t move the song", fix));
            tell(Tell::Notice { why, fix, of: None });
        }
        for of in stayed {
            let one = matches!(of, Ask::RemoveFromQueue { .. });
            let (why, fix) = fix.map_or(("Playing on another device", "Change the queue there"), |fix| {
                (if one { "Couldn’t remove the song" } else { "Couldn’t remove the songs" }, fix)
            });
            tell(Tell::Notice { why, fix, of: Some(of) });
        }
    }
    !still_there
}

/// Whether the music is on another device, where the player's queue counts for nothing.
fn away(shared: &Shared) -> bool {
    others::elsewhere(shared) || !shared.here.load(SeqCst) && sound::busy(shared)
}

async fn take_out(shared: &Shared) -> Result<(), crate::library::Fail> {
    for _ in 0..3 {
        // What is sent replaces everything, so everything has to be known.
        if !listed_anew(shared).await || !lock(&shared.queue).whole {
            return Err("the player didn't list all of it".into());
        }
        let playing = lock(&shared.player).track.uri.clone();
        let command = {
            let queue = lock(&shared.queue);
            if !queue.unsettled() {
                return Ok(());
            }
            // The song changed meanwhile, and the one playing now would come again.
            if queue.listed_at != playing {
                continue;
            }
            queue.command()
        };
        tokio::time::timeout(LEAVES_IN, playback::order(shared, &command)).await??;
        let until = Instant::now() + LEAVES_IN;
        while Instant::now() < until {
            listed_anew(shared).await;
            if !lock(&shared.queue).unsettled() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        return Err("Spotify took the request and the song stayed".into());
    }
    Err("the songs kept changing".into())
}

/// Has the player list its queue. Answers whether it did.
async fn listed_anew(shared: &Shared) -> bool {
    let before = lock(&shared.queue).lists;
    let Some(line) = lock(&shared.line).clone() else { return false };
    line.queue();
    let until = Instant::now() + LISTS_IN;
    while Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if lock(&shared.queue).lists != before {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Song;

    /// `a b' +c *d`: a plus was queued by hand, a star is a suggestion, and marks after a name are other copies of the song.
    fn list(songs: &str) -> Vec<Queued> {
        let one = |s: &str| {
            let from = if s.starts_with('+') {
                "queue"
            } else if s.starts_with('*') {
                "autoplay"
            } else {
                "context"
            };
            let uid = s.trim_start_matches(['+', '*']);
            Queued { song: Song { uri: uid.trim_end_matches('\'').into(), ..Default::default() }, from: from.into(), uid: uid.into() }
        };
        songs.split_whitespace().map(one).collect()
    }

    fn hears(q: &mut Queue, songs: &str) {
        q.listed(list(songs), Vec::new(), "now", true);
    }

    /// The queue after the songs with these uids were removed.
    fn without(songs: &str, removed: &str) -> Queue {
        let mut q = Queue::default();
        hears(&mut q, songs);
        for uid in removed.split_whitespace() {
            assert!(q.remove(0, uid.trim_end_matches('\''), uid, 0, 0));
        }
        q
    }

    fn shown(q: &Queue) -> String {
        q.shown(true).iter().map(|q| q.uid.clone()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn the_one_that_was_chosen_goes_whatever_brought_it() {
        let mut q = without("+a b +a' *c", "a'");
        assert_eq!(shown(&q), "a b c");
        assert!(q.remove(1, "b", "b", 0, 0) && q.remove(1, "c", "c", 0, 0));
        assert!(!q.remove(0, "b", "b", 0, 0) && !q.remove(0, "z", "z", 0, 0));
        // Until Spotify has removed them the player lists them still.
        hears(&mut q, "+a b +a' *c");
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("a", true));
        hears(&mut q, "+a d");
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("a d", false));
    }

    #[test]
    fn a_list_that_moved_on_loses_the_right_one() {
        // The window had `c` third, and since then `a` began to play.
        let mut q = Queue::default();
        hears(&mut q, "b c d");
        assert!(q.remove(2, "c", "c", 0, 0));
        assert_eq!(shown(&q), "b d");
    }

    #[test]
    fn the_next_round_of_a_list_on_repeat_keeps_the_song() {
        let mut q = without("a b c a b c", "a b");
        assert_eq!(shown(&q), "c a b c");
        // Both are out, and the player has filled up from the list.
        hears(&mut q, "c a b c a b");
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("c a b c a b", false));
    }

    #[test]
    fn songs_are_counted_as_the_player_has_them() {
        let q = without("a b c d", "a c");
        let far = |n| q.way_to(n).map(|(all, far)| (all.len(), far));
        assert_eq!((far(0), far(1), far(2), far(3)), (None, Some((4, 2)), Some((4, 4)), None));
    }

    #[test]
    fn a_failure_brings_the_songs_back() {
        let mut q = without("a b c", "a c");
        q.give_back();
        assert_eq!(shown(&q), "a b c");
        // Not one that is out already.
        let mut q = without("a b c", "b");
        hears(&mut q, "a c");
        q.give_back();
        q.shuffled();
        hears(&mut q, "c b a");
        assert_eq!(shown(&q), "c a");
    }

    #[test]
    fn it_stays_away_through_shuffle_and_sleep() {
        let mut q = without("a b c +d", "b d");
        hears(&mut q, "a c");
        q.shuffled();
        hears(&mut q, "c b a");
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("c a", true));
        // A player that was started again may name songs anew, and lists nothing at first.
        q.restarted(false);
        hears(&mut q, "");
        hears(&mut q, "a b' c");
        assert_eq!(shown(&q), "a c");
        // The uid of one queued by hand may be given to the next.
        hears(&mut q, "+d a c");
        assert_eq!(shown(&q), "d a c");
        q.chosen();
        q.shuffled();
        hears(&mut q, "b a");
        assert_eq!(shown(&q), "b a");
    }

    #[test]
    fn one_taken_from_a_sleeping_player_does_not_come_back() {
        let mut q = Queue::default();
        for one in list("+q +q' b") {
            q.forgo(one, 0, 0);
        }
        hears(&mut q, "+q +q'' +q''' a b' c");
        assert_eq!(shown(&q), "q''' a c");
        // Queued again by hand meanwhile, it is wanted.
        let mut q = Queue::default();
        q.forgo(list("+q").remove(0), 0, 0);
        q.queues("q");
        hears(&mut q, "+q a");
        assert_eq!(shown(&q), "q a");
    }

    #[test]
    fn spotify_is_sent_all_of_the_queue_as_it_should_be() {
        let mut q = Queue::default();
        q.listed(list("+a b *c"), list("p"), "now", true);
        q.remove(1, "b", "b", 0, 0);
        let track = |uri: &str, from: &str, metadata: Value| json!({ "uri": uri, "uid": uri, "provider": from, "metadata": metadata });
        assert_eq!(
            q.command(),
            json!({
                "endpoint": "set_queue",
                "next_tracks": [track("a", "queue", json!({ "is_queued": "true" })), track("c", "autoplay", json!({}))],
                "prev_tracks": [track("p", "context", json!({}))],
            })
        );
        // The window knows of fewer.
        let songs: Vec<String> = (0..80).map(|i| format!("s{i}")).collect();
        let q = without(&songs.join(" "), "s3");
        assert_eq!((q.shown(true).len(), q.command()["next_tracks"].as_array().map(Vec::len)), (50, Some(79)));
    }

    /// The queue after the song with this uid was put at place `to`.
    fn with(songs: &str, uid: &str, to: usize) -> Queue {
        let mut q = Queue::default();
        hears(&mut q, songs);
        assert!(q.reorder(0, uid.trim_end_matches('\''), uid, to));
        q
    }

    #[test]
    fn a_song_that_goes_before_a_queued_one_is_queued_too() {
        assert_eq!((source("context", true), source("autoplay", true), source("queue", true)), ("queue", "queue", "queue"));
        assert_eq!((source("context", false), source("autoplay", false), source("queue", false)), ("context", "autoplay", "queue"));
        let from = |q: &Queue| q.shown(true).iter().map(|q| format!("{}:{}", q.uid, q.from)).collect::<Vec<_>>().join(" ");
        assert_eq!(from(&with("+a b c *d", "d", 0)), "d:queue a:queue b:context c:context");
        assert_eq!(from(&with("+a b c *d", "d", 1)), "a:queue d:autoplay b:context c:context");
        assert_eq!(from(&with("+a b c", "a", 1)), "b:queue a:queue c:context");
    }

    #[test]
    fn a_moved_song_stays_there_until_the_player_has_it_so() {
        let mut q = with("+a b c d", "d", 0);
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("d a b c", true));
        // An older list, then one after a song has started, then the player's own with another uid.
        hears(&mut q, "+a b c d");
        assert_eq!(shown(&q), "d a b c");
        hears(&mut q, "b c d");
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("b c d", false));
        let mut q = with("+a b c d", "d", 0);
        hears(&mut q, "+d' +a b c");
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("d' a b c", false));
        // From then on the player's order counts.
        hears(&mut q, "+a b c d");
        assert_eq!(shown(&q), "a b c d");
    }

    #[test]
    fn moves_add_up_and_count_without_what_was_removed() {
        let mut q = without("a b c d e", "b");
        assert!(q.reorder(2, "d", "d", 0) && q.reorder(3, "e", "e", 1) && !q.reorder(0, "b", "b", 1));
        assert_eq!(shown(&q), "d e a c");
        assert_eq!(q.command()["next_tracks"].as_array().unwrap().iter().map(|t| t["uid"].as_str().unwrap()).collect::<String>(), "deac");
        // The song the window has third is `a`, the player's first.
        assert_eq!(q.way_to(3).map(|(_, far)| far), Some(1));
        q.give_back();
        assert_eq!(shown(&q), "a b c d e");
        // The last place of the 50 shown is not the last of all.
        let songs: Vec<String> = (0..80).map(|i| format!("s{i}")).collect();
        let q = with(&songs.join(" "), "s3", 49);
        assert_eq!((q.shown(true)[49].uid.as_str(), q.lined_up()[50].uid.as_str()), ("s3", "s50"));
    }

    #[test]
    fn songs_count_from_the_one_that_plays_before_there_is_a_new_list() {
        let mut q = without("a b c d e", "b");
        let far = |q: &Queue, n: u32| q.way_to(n).map(|(all, far)| all[far as usize - 1].uid.clone());
        q.started("a");
        assert_eq!((shown(&q), far(&q, 1)), ("c d e".into(), Some("c".into())));
        // Sent two on, past what was removed: the songs on the way there aren't news.
        q.send(3);
        q.started("b");
        q.started("d");
        assert_eq!(shown(&q), "e");
        // One further on that starts by itself is another list's, or the one before on repeat.
        hears(&mut q, "a b c a");
        q.started("c");
        assert_eq!(shown(&q), "a b c a");
    }

    /// What Undo does before the player has said anything.
    fn undo(q: &mut Queue, removed: u64) {
        let song = q.recall(removed).unwrap();
        q.back.push(song);
    }

    #[test]
    fn an_undone_removal_is_where_it_was_while_the_player_catches_up() {
        let mut q = Queue::default();
        hears(&mut q, "+a b c d");
        assert!(q.remove(1, "b", "b", 1, 1));
        undo(&mut q, 1);
        // Listed before the player lost it, and after.
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("a b c d", false));
        hears(&mut q, "+a c d");
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("a b c d", false));
        let next = q.command()["next_tracks"].as_array().unwrap().iter().map(|t| t["uid"].as_str().unwrap()).collect::<String>();
        assert_eq!((next.as_str(), q.way_to(3).map(|(_, far)| far), q.way_to(2)), ("abcd", Some(2), None));
        hears(&mut q, "+a b c d");
        assert_eq!(shown(&q), "a b c d");
        assert!(q.recall(1).is_none());
    }

    #[test]
    fn a_removal_is_undone_though_the_player_named_the_song_anew() {
        let mut q = Queue::default();
        hears(&mut q, "a b c");
        assert!(q.remove(1, "b", "b", 1, 1));
        q.restarted(false);
        hears(&mut q, "a b' c");
        assert_eq!(shown(&q), "a c");
        undo(&mut q, 1);
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("a b' c", false));
        // Nor does it go when the list is read again.
        q.back.clear();
        q.shuffled();
        hears(&mut q, "c b' a");
        assert_eq!(shown(&q), "c b' a");
    }

    #[test]
    fn several_removals_are_undone_from_the_last_to_the_first() {
        let mut q = Queue::default();
        hears(&mut q, "a b c d");
        assert!(q.remove(0, "a", "a", 1, 1) && q.remove(0, "b", "b", 2, 2) && q.remove(0, "c", "c", 3, 3));
        hears(&mut q, "d");
        for n in [3, 2, 1] {
            undo(&mut q, n);
        }
        assert_eq!(shown(&q), "a b c d");
        // Moved, and removed once more, before the player has any of them.
        assert!(q.reorder(0, "a", "a", 2) && q.remove(0, "b", "b", 4, 4));
        assert_eq!(shown(&q), "c a d");
        // `d` starts, so what was before it is next.
        q.pass(1);
        assert_eq!(shown(&q), "c a");
        q.chosen();
        assert_eq!((shown(&q).as_str(), q.recall(4)), ("", None));
    }

    #[test]
    fn a_song_the_player_no_longer_knows_is_queued_and_moved_to_its_place() {
        let mut q = Queue::default();
        hears(&mut q, "+a b c b'");
        assert!(q.remove(1, "b", "b", 1, 1));
        hears(&mut q, "+a c b'");
        undo(&mut q, 1);
        q.back[0].known = Some(vec!["b'".into()]);
        // The other copy isn't it.
        hears(&mut q, "+a c b'");
        assert_eq!((shown(&q).as_str(), q.back.len()), ("a b c b'", 1));
        let mut all = list("+a +b c b'");
        all[1].uid = "9".into();
        q.listed(all, Vec::new(), "now", true);
        assert_eq!((shown(&q).as_str(), q.back.len(), q.unsettled()), ("a 9 c b'", 0, false));
        // Queued after another one, it has yet to be moved.
        let mut q = Queue::default();
        hears(&mut q, "b +a c");
        assert!(q.remove(0, "b", "b", 1, 1));
        undo(&mut q, 1);
        q.back[0].known = Some(Vec::new());
        let mut all = list("+a +b c");
        all[1].uid = "9".into();
        q.listed(all, Vec::new(), "now", true);
        assert_eq!((shown(&q).as_str(), q.unsettled()), ("9 a c", true));
    }

    fn uids(q: &Queue) -> String {
        q.command()["next_tracks"].as_array().unwrap().iter().map(|t| t["uid"].as_str().unwrap().to_string()).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn several_go_in_one_change_and_come_back_in_one() {
        // The last first, as the window names them.
        let mut q = Queue::default();
        hears(&mut q, "+a b c a' d");
        for (n, uri, uid, asked) in [(3, "a", "a'", 1), (2, "c", "c", 2), (0, "a", "a", 3)] {
            assert!(q.remove(n, uri, uid, asked, 1));
        }
        assert_eq!((shown(&q), uids(&q)), ("b d".into(), "b d".into()));
        // They stayed: one answer for all, with each as it was named.
        let named = |n, uri: &str, uid: &str| (n, uri.to_string(), uid.to_string());
        assert_eq!(q.stayed(), [Ask::RemoveAllFromQueue { songs: vec![named(3, "a", "a'"), named(2, "c", "c"), named(0, "a", "a")], asked: 1 }]);
        let back: Vec<Removed> = [3, 2, 1].iter().map(|asked| q.recall(*asked).unwrap()).collect();
        q.back.extend(tied(back));
        assert_eq!((shown(&q), uids(&q)), ("a b c a' d".into(), "a b c a' d".into()));
        assert!(q.stayed().is_empty());
        // One by itself says so.
        assert!(q.remove(1, "b", "b", 9, 9));
        assert_eq!(q.stayed(), [Ask::RemoveFromQueue { n: 1, uri: "b".into(), uid: "b".into(), asked: 9 }]);
    }

    #[test]
    fn songs_the_player_forgot_are_queued_again_and_moved_to_their_places() {
        let mut q = Queue::default();
        hears(&mut q, "x a b a' y");
        for (n, uri, uid, asked) in [(3, "a", "a'", 1), (2, "b", "b", 2), (1, "a", "a", 3)] {
            assert!(q.remove(n, uri, uid, asked, 1));
        }
        hears(&mut q, "x y");
        let back: Vec<Removed> = [3, 2, 1].iter().zip(4..).map(|(asked, new)| Removed { asked: new, ..q.recall(*asked).unwrap() }).collect();
        q.back.extend(tied(back));
        // The player took one of them back by itself.
        hears(&mut q, "x b y");
        assert_eq!(q.requeue(&[4, 5, 6]), ["a", "a"]);
        assert_eq!(shown(&q), "x a b a' y");
        // Queued by hand each has a place of its own, though it is the same song.
        q.listed(
            [list("+a").remove(0), Queued { uid: "2".into(), ..list("+a").remove(0) }].into_iter().chain(list("x b y")).collect(),
            Vec::new(),
            "now",
            true,
        );
        assert!(q.back.is_empty());
        assert_eq!(shown(&q), "x 2 b a y");
    }

    #[test]
    fn several_leave_a_sleeping_player_and_come_back() {
        let shared = Arc::new(Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50));
        let nap = |songs: &str| sound::Nap {
            track: Song::default(),
            position_ms: 0,
            shuffle: false,
            repeat: "off".into(),
            upcoming: list(songs),
            seek: None,
            skips: Vec::new(),
        };
        *lock(&shared.nap) = Some(nap("+a b c d"));
        let there = || lock(&shared.nap).as_ref().unwrap().upcoming.clone();
        remove(&shared, &[(3, "d".into(), "d".into()), (1, "b".into(), "b".into()), (0, "a".into(), "a".into())], 5);
        assert_eq!((there(), lock(&shared.queue).asked), (list("c"), 7));
        put_back(&shared, &[7, 6, 5], 8);
        assert_eq!((there(), lock(&shared.queue).asked), (list("+a b c d"), 10));
    }
}
