//! Changing what comes up on another device, the way Spotify's own apps do: the device is sent its whole queue as it should
//! be. Everything in that is what Spotify said last of this device, down to the marks between two rounds of a list and the
//! songs nobody is shown. Only the order is ours. Spotify names a part of a long list, and the device goes on by itself after it.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use librespot_protocol::player::{PlayerState, ProvidedTrack};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{is_song, queued, show_queue_again, tell_device};
use crate::library::Fail;
use crate::protocol::{Ask, Tell};
use crate::{Shared, lock, queue, tell};

/// How long the device gets to show the queue it was sent, and how much longer once it says something else changed.
const SHOWS_IN: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 6_000 });
const SETTLES_IN: Duration = Duration::from_millis(if cfg!(test) { 40 } else { 1_500 });

/// How often a change is worked out anew because the queue or the song was another one meanwhile.
const TRIES: usize = 3;

/// How many removals can still be undone.
const UNDOES: usize = 100;

/// How many songs may start while a change is on its way.
const PASSES: usize = 3;

type Name = (String, String);

fn name(t: &ProvidedTrack) -> Name {
    (t.uri.clone(), t.uid.clone())
}

/// What Spotify says of a device's queue.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Theirs {
    pub next: Vec<ProvidedTrack>,
    pub previous: Vec<ProvidedTrack>,
    pub revision: String,
    pub playing: Name,
}

impl Theirs {
    pub fn read(state: &PlayerState) -> Theirs {
        Theirs { next: state.next_tracks.clone(), previous: state.prev_tracks.clone(), revision: state.queue_revision.clone(), playing: name(&state.track) }
    }

    /// The command that gives the device `next` in place of what it has coming up.
    pub fn command(&self, next: &[ProvidedTrack]) -> Value {
        let all = |tracks: &[ProvidedTrack]| tracks.iter().map(as_it_is).collect::<Vec<_>>();
        let mut command = json!({ "endpoint": "set_queue", "next_tracks": all(next), "prev_tracks": all(&self.previous) });
        if !self.revision.is_empty() {
            command["queue_revision"] = json!(self.revision);
        }
        command
    }

    fn songs(&self) -> Vec<Name> {
        songs(&self.next)
    }
}

fn songs(tracks: &[ProvidedTrack]) -> Vec<Name> {
    tracks.iter().filter(|t| is_song(t)).map(name).collect()
}

fn as_it_is(t: &ProvidedTrack) -> Value {
    let mut track = super::as_spotify_has_it(t);
    for (what, said) in [("removed", &t.removed), ("blocked", &t.blocked), ("disallow_reasons", &t.disallow_reasons)] {
        if !said.is_empty() {
            track[what] = json!(said);
        }
    }
    for (what, said) in [("album_uri", &t.album_uri), ("artist_uri", &t.artist_uri)] {
        if !said.is_empty() {
            track[what] = json!(said);
        }
    }
    track
}

/// Whether a device that has `now` coming up took `sent`. Songs may have started since, it adds to the end by itself, and it may
/// give a song another uid. One that was `out` at the very end isn't there again.
pub fn took(now: &[ProvidedTrack], sent: &[ProvidedTrack], out: &[Name]) -> bool {
    let (now, sent) = (songs(now), songs(sent));
    // Of those it was sent some have to be left, or it might be any queue.
    (0..=PASSES.min(sent.len().saturating_sub(1))).any(|gone| {
        let left = &sent[gone..];
        // What it names by then may be less than what it was sent.
        let both = left.len().min(now.len());
        (both > 0 || left.is_empty()) && left[..both].iter().zip(&now).all(|(a, b)| a.0 == b.0) && now.get(left.len()).is_none_or(|next| !out.contains(next))
    })
}

/// A song that was taken out, for bringing it back: the one after it, what was before it in case it was the last, its place, and how many of the same were left.
#[derive(Debug, Clone, PartialEq)]
struct Taken {
    asked: u64,
    device: String,
    track: ProvidedTrack,
    before: Option<Name>,
    behind: Option<Name>,
    place: usize,
    left: usize,
}

/// The removals that can be undone.
#[derive(Default)]
pub struct Undoes(VecDeque<Taken>);

impl Taken {
    /// The one it goes just before in `next`, or nothing for the end. The device adds to the end by itself, so what was last there
    /// goes after the one it came after.
    fn anchor(&self, next: &[ProvidedTrack]) -> Option<Name> {
        self.before.clone().or_else(|| {
            let behind = self.behind.as_ref()?;
            let at = next.iter().position(|t| name(t) == *behind)?;
            next.get(at + 1).map(name)
        })
    }
}

impl Undoes {
    fn note(&mut self, taken: Vec<Taken>) {
        self.0.extend(taken);
        while self.0.len() > UNDOES {
            self.0.pop_front();
        }
    }

    fn recall(&mut self, asked: u64) -> Option<Taken> {
        self.0.remove(self.0.iter().position(|t| t.asked == asked)?)
    }
}

/// A song as the window names it, with its place there.
type Named = (usize, String, String);

/// A change that can be worked out again on another list.
enum Change {
    /// With how many of each song are to be left, once that is known: the same one may come again in the next round.
    Remove {
        songs: Vec<Named>,
        first: u64,
        left: HashMap<Name, usize>,
    },
    /// To just before another song, or last, once that is known.
    Move {
        song: Named,
        to: usize,
        before: Option<Option<Name>>,
    },
    Back(Vec<Taken>),
}

fn count(next: &[ProvidedTrack], what: &Name) -> usize {
    next.iter().filter(|t| name(t) == *what).count()
}

/// Where the song is that the window has at `n`: the nearest of its name. `seen` are the places of those the window shows.
fn place(next: &[ProvidedTrack], seen: &[usize], (n, uri, uid): &Named) -> Option<(usize, usize)> {
    seen.iter().copied().enumerate().filter(|(_, at)| next[*at].uri == *uri && next[*at].uid == *uid).min_by_key(|(i, _)| i.abs_diff(*n))
}

/// Puts `track` just before the song `before`, or at the end. Spotify's own apps queue one by hand that comes before others
/// queued by hand.
fn insert(next: &mut Vec<ProvidedTrack>, mut track: ProvidedTrack, before: Option<&Name>, or: usize) {
    let end = next.len();
    let at = before.map_or(end, |b| next.iter().position(|t| name(t) == *b).unwrap_or(or.min(end)));
    if track.provider != "queue" && next[at..].iter().any(|t| t.provider == "queue") {
        track.provider = "queue".into();
        track.metadata.insert("is_queued".into(), "true".into());
    }
    next.insert(at, track);
}

impl Change {
    /// The queue `next` with this done, and what was taken out of it. The same as before when it is so already or can't be done.
    fn apply(&mut self, next: &[ProvidedTrack], device: &str, shown: &dyn Fn(&ProvidedTrack) -> bool) -> (Vec<ProvidedTrack>, Vec<Taken>) {
        let mut after = next.to_vec();
        let mut taken = Vec::new();
        let seen = |list: &[ProvidedTrack]| (0..list.len()).filter(|i| shown(&list[*i])).collect::<Vec<_>>();
        match self {
            Change::Remove { songs, first, left } => {
                for (song, asked) in songs.iter().zip(*first..) {
                    let what = (song.1.clone(), song.2.clone());
                    let there = count(&after, &what);
                    if left.get(&what).is_some_and(|left| there <= *left) {
                        continue;
                    }
                    let Some((_, at)) = place(&after, &seen(&after), song) else { continue };
                    let track = after.remove(at);
                    taken.push(Taken {
                        asked,
                        device: device.into(),
                        track,
                        before: after.get(at).map(name),
                        behind: at.checked_sub(1).map(|i| name(&after[i])),
                        place: at,
                        left: there - 1,
                    });
                }
                if left.is_empty() {
                    *left = songs
                        .iter()
                        .map(|(_, uri, uid)| (uri.clone(), uid.clone()))
                        .map(|what| {
                            let n = count(&after, &what);
                            (what, n)
                        })
                        .collect();
                }
            }
            Change::Move { song, to, before } => {
                let Some((n, at)) = place(&after, &seen(&after), song) else { return (after, taken) };
                let track = after.remove(at);
                let anchor = before.get_or_insert_with(|| {
                    // Songs that started since the window was told are missing before both places.
                    let to = to.saturating_sub(song.0.saturating_sub(n));
                    seen(&after).get(to).map(|at| name(&after[*at]))
                });
                match anchor {
                    Some(next) if count(&after, next) == 0 => after.insert(at, track),
                    anchor => insert(&mut after, track, anchor.as_ref(), at),
                }
            }
            Change::Back(back) => {
                // The last first, as one may have been just before another.
                for t in back.iter().rev().filter(|t| count(next, &name(&t.track)) <= t.left) {
                    let anchor = t.anchor(&after);
                    insert(&mut after, t.track.clone(), anchor.as_ref(), t.place);
                }
            }
        }
        (after, taken)
    }
}

/// The device that has the music, and its queue as Spotify said last. Nothing while the music moves or Spotify isn't heard: a queue
/// is only sent to the device that plays it.
fn now(shared: &Shared) -> Option<(String, Theirs)> {
    let known = lock(&shared.others.known);
    let away = known.away.as_ref().filter(|a| a.id == known.at && known.live && known.told.moving.is_none())?;
    Some((away.id.clone(), away.queue.clone()))
}

/// Has the device's queue changed. Answers what was taken out.
async fn carry_out(shared: &Shared, change: &mut Change) -> Result<Vec<Taken>, Fail> {
    let shown = |t: &ProvidedTrack| shown(shared, t);
    let mut first = None;
    let mut out = Vec::new();
    for _ in 0..TRIES {
        let (device, theirs) = now(shared).ok_or("the music is on its way or out of reach")?;
        if first.get_or_insert_with(|| device.clone()) != &device {
            return Err("the music went to another device".into());
        }
        let (next, taken) = change.apply(&theirs.next, &device, &shown);
        // With a song that comes again right after itself, a move can leave the same songs in the same order.
        if songs(&next) == theirs.songs() {
            return Ok(out);
        }
        if out.is_empty() {
            out = taken;
        }
        let gone: Vec<Name> = out.iter().map(|t| name(&t.track)).collect();
        let sent = tell_device(shared, &device, theirs.command(&next)).await;
        if sent.is_ok() && shows(shared, &device, &theirs, &next, &gone).await {
            return Ok(out);
        }
        // With nothing new of it, it was a no.
        if now(shared)
            .is_some_and(|(at, now)| at == device && now.revision == theirs.revision && now.playing == theirs.playing && now.songs() == theirs.songs())
        {
            sent?;
            return Err("the device took the queue and shows the old one".into());
        }
    }
    Err("the queue kept changing".into())
}

/// Waits until Spotify says that `device` has `sent` coming up, and not what it `had`.
async fn shows(shared: &Shared, device: &str, had: &Theirs, sent: &[ProvidedTrack], out: &[Name]) -> bool {
    let mut news = shared.others.news.subscribe();
    let mut until = Instant::now() + SHOWS_IN;
    let mut other = false;
    loop {
        match now(shared) {
            Some((at, theirs)) if at == device => {
                if theirs.songs() != had.songs() {
                    if took(&theirs.next, sent, out) {
                        return true;
                    }
                    if !std::mem::replace(&mut other, true) {
                        until = until.min(Instant::now() + SETTLES_IN);
                    }
                }
            }
            _ => return false,
        }
        if !matches!(tokio::time::timeout_at(until, news.changed()).await, Ok(Ok(()))) {
            return false;
        }
    }
}

/// Queues by hand the songs that the device left out when it was sent them, and has them put in their places. After a while it no
/// longer knows a song of a list by its uid.
async fn queue_again(shared: &Shared, back: Vec<Taken>) -> Result<(), Fail> {
    let missing = |next: &[ProvidedTrack]| back.iter().filter(|t| count(next, &name(&t.track)) <= t.left).cloned().collect::<Vec<_>>();
    let (device, before) = now(shared).ok_or("the music is on its way or out of reach")?;
    if back.iter().any(|t| t.device != device) {
        return Err("the music went to another device".into());
    }
    let (lost, known) = (missing(&before.next), before.songs());
    let fresh = |next: &[ProvidedTrack]| -> Vec<ProvidedTrack> {
        let mut new: Vec<ProvidedTrack> = next.iter().filter(|t| t.provider == "queue" && !known.contains(&name(t))).cloned().collect();
        lost.iter().filter_map(|t| new.iter().position(|n| n.uri == t.track.uri).map(|i| new.remove(i))).collect()
    };
    for t in &lost {
        // The music may have moved since.
        if now(shared).is_none_or(|(at, _)| at != device) {
            return Err("the music went to another device".into());
        }
        tell_device(shared, &device, queued(&t.track.uri)).await?;
    }
    let mut news = shared.others.news.subscribe();
    let until = Instant::now() + SHOWS_IN;
    let new = loop {
        let new = now(shared).filter(|(at, _)| *at == device).map(|(_, theirs)| fresh(&theirs.next)).ok_or("the music went to another device")?;
        if new.len() == lost.len() {
            break new;
        }
        if !matches!(tokio::time::timeout_at(until, news.changed()).await, Ok(Ok(()))) {
            return Err("the device didn't take the songs".into());
        }
    };
    // The last first, as one may have been just before another. Each is moved under the uid it has now.
    let names: HashMap<Name, Name> = lost.iter().zip(&new).map(|(t, new)| (name(&t.track), name(new))).collect();
    for (t, new) in lost.iter().zip(&new).rev() {
        let next = now(shared).filter(|(at, _)| *at == device).ok_or("the music went to another device")?.1.next;
        let before = t.anchor(&next).map(|b| names.get(&b).cloned().unwrap_or(b));
        carry_out(shared, &mut Change::Move { song: (0, new.uri.clone(), new.uid.clone()), to: 0, before: Some(before) }).await?;
    }
    Ok(())
}

/// Does `ask`, which is about the queue, on the device that has the music, and tells the window how that stands then.
pub async fn answer(shared: &Shared, ask: &Ask) {
    let named = |n: &u32, uri: &str, uid: &str| (*n as usize, uri.to_string(), uid.to_string());
    let (asked, done) = match ask {
        Ask::RemoveFromQueue { n, uri, uid, asked } => (*asked, remove(shared, vec![named(n, uri, uid)], *asked).await),
        Ask::RemoveAllFromQueue { songs, asked } => {
            (queue::last(songs, *asked), remove(shared, songs.iter().map(|(n, uri, uid)| named(n, uri, uid)).collect(), *asked).await)
        }
        Ask::MoveInQueue { n, uri, uid, to, asked } => {
            (*asked, carry_out(shared, &mut Change::Move { song: named(n, uri, uid), to: *to as usize, before: None }).await.map(drop))
        }
        Ask::PlayFromQueue { n, uri, uid, asked } => (*asked, play(shared, named(n, uri, uid)).await),
        Ask::PutBack { removed, asked } => (*asked, put_back(shared, &[*removed]).await),
        Ask::PutAllBack { removed, asked } => (queue::last(removed, *asked), put_back(shared, removed).await),
        _ => return,
    };
    queue::note(shared, asked);
    let Err(e) = done else { return show_queue_again(shared) };
    log::error!("the queue of another device: {e}");
    if let Ask::PlayFromQueue { .. } = ask {
        super::not_played(shared);
    }
    show_queue_again(shared);
    let (why, fix, of) = match ask {
        Ask::RemoveFromQueue { .. } => ("Couldn’t remove the song", "Try again", Some(ask.clone())),
        Ask::RemoveAllFromQueue { .. } => ("Couldn’t remove the songs", "Try again", Some(ask.clone())),
        Ask::MoveInQueue { .. } => ("Couldn’t move the song", "Try again", None),
        Ask::PlayFromQueue { .. } => ("Couldn’t play this song", "Try again", None),
        Ask::PutAllBack { .. } => ("Couldn’t put the songs back", "Queue them again", None),
        _ => ("Couldn’t put the song back", "Queue it again", None),
    };
    tell(Tell::Notice { why, fix, of });
}

async fn remove(shared: &Shared, songs: Vec<Named>, first: u64) -> Result<(), Fail> {
    let taken = carry_out(shared, &mut Change::Remove { songs, first, left: HashMap::new() }).await?;
    lock(&shared.others.known).undoes.note(taken);
    Ok(())
}

async fn put_back(shared: &Shared, removed: &[u64]) -> Result<(), Fail> {
    let (device, _) = now(shared).ok_or("the music is on its way or out of reach")?;
    let mut back: Vec<Taken> = {
        let mut known = lock(&shared.others.known);
        removed.iter().filter_map(|asked| known.undoes.recall(*asked)).collect()
    };
    if back.len() < removed.len() || back.iter().any(|t| t.device != device) {
        return Err("it isn't known what was there".into());
    }
    // Those that were beside each other come just before one another, wherever the one after them is by now.
    for i in 1..back.len() {
        if back[i - 1].before == back[i].before {
            back[i - 1].before = Some(name(&back[i].track));
        }
    }
    let mut change = Change::Back(back.clone());
    match carry_out(shared, &mut change).await {
        Ok(_) => Ok(()),
        Err(e) => {
            log::warn!("bringing songs back: {e}");
            queue_again(shared, back).await
        }
    }
}

/// Whether the window has `t` in its list, which it can't without a title.
fn shown(shared: &Shared, t: &ProvidedTrack) -> bool {
    is_song(t) && (t.metadata.get("title").is_some_and(|t| !t.is_empty()) || lock(&shared.songs).get(&t.uri).is_some())
}

/// Plays a song coming up now. It becomes the first one for that, so that none before it is lost.
async fn play(shared: &Shared, song: Named) -> Result<(), Fail> {
    let uri = song.1.clone();
    let first = |theirs: &Theirs| theirs.next.iter().find(|t| is_song(t)).is_some_and(|t| t.uri == uri);
    let (device, theirs) = now(shared).ok_or("the music is on its way or out of reach")?;
    let seen: Vec<usize> = (0..theirs.next.len()).filter(|i| shown(shared, &theirs.next[*i])).collect();
    let (_, picked) = place(&theirs.next, &seen, &song).ok_or("that song is over")?;
    let top = theirs.next.iter().position(is_song);
    let before = top.map(|i| name(&theirs.next[i]));
    // The same song may be further up too, in a list on repeat even under the same uid.
    if top != Some(picked) {
        carry_out(shared, &mut Change::Move { song, to: 0, before: Some(before) }).await?;
    }
    let plays = |k: &super::Known| k.at == device && k.away.as_ref().is_some_and(|a| a.queue.playing.0 == uri);
    match now(shared) {
        Some((at, theirs)) if at == device && first(&theirs) => {}
        // It may have started by itself meanwhile.
        _ => return if plays(&lock(&shared.others.known)) { Ok(()) } else { Err("the song isn't the next one".into()) },
    }
    tell_device(shared, &device, json!({ "endpoint": "skip_next" })).await?;
    super::until_in(shared, SHOWS_IN, plays).await.map_err(|()| "the device went on to another song".into())
}

#[cfg(test)]
mod tests {
    use super::super::take_in;
    use super::super::tests::{Stage, cluster};
    use super::*;

    /// `a +b | -x *c`: a plus was queued by hand, a star is a suggestion, a line is the mark between rounds and a minus is hidden.
    fn list(songs: &str) -> Vec<ProvidedTrack> {
        let one = |(i, s): (usize, &str)| {
            let named = s.trim_start_matches(['+', '*', '-']);
            let mut t = ProvidedTrack {
                uri: format!("spotify:track:{}", named.trim_end_matches('\'')),
                uid: format!("u-{named}"),
                provider: "context".into(),
                ..Default::default()
            };
            t.metadata.insert("title".into(), named.into());
            t.metadata.insert("context_index".into(), i.to_string());
            match s.chars().next() {
                Some('+') => {
                    t.provider = "queue".into();
                    t.metadata.insert("is_queued".into(), "true".into());
                }
                Some('*') => t.provider = "autoplay".into(),
                Some('-') => drop(t.metadata.insert("hidden".into(), "true".into())),
                Some('|') => (t.uri, t.uid) = ("spotify:delimiter".into(), "delimiter0".into()),
                _ => {}
            }
            t.removed = vec!["context/spotify:playlist:p".into()];
            t
        };
        songs.split_whitespace().enumerate().map(one).collect()
    }

    fn words(next: &[ProvidedTrack]) -> String {
        let one = |t: &ProvidedTrack| match t.uid.strip_prefix("u-") {
            None => "|".to_string(),
            Some(n) => format!(
                "{}{n}",
                if t.metadata.contains_key("hidden") {
                    "-"
                } else if t.provider == "queue" {
                    "+"
                } else if t.provider == "autoplay" {
                    "*"
                } else {
                    ""
                }
            ),
        };
        next.iter().map(one).collect::<Vec<_>>().join(" ")
    }

    fn named(n: usize, song: &str) -> Named {
        (n, format!("spotify:track:{}", song.trim_end_matches('\'')), format!("u-{song}"))
    }

    fn removal(songs: Vec<Named>) -> Change {
        Change::Remove { songs, first: 1, left: HashMap::new() }
    }

    fn movement(n: usize, song: &str, to: usize) -> Change {
        Change::Move { song: named(n, song), to, before: None }
    }

    fn after(change: &mut Change, songs: &str) -> String {
        words(&change.apply(&list(songs), "k", &is_song).0)
    }

    #[test]
    fn a_song_goes_and_everything_else_stays_as_spotify_had_it() {
        let all = list("+a b -x | c *d");
        let (left, taken) = removal(vec![named(2, "c"), named(0, "a")]).apply(&all, "k", &is_song);
        assert_eq!(left, [&all[1], &all[2], &all[3], &all[5]].map(Clone::clone));
        assert_eq!(taken.iter().map(|t| (t.asked, t.place)).collect::<Vec<_>>(), [(1, 4), (2, 0)]);
        // With all that Spotify says of each, and its own revision.
        let theirs = Theirs { next: all.clone(), previous: list("p"), revision: "7".into(), playing: Name::default() };
        let command = theirs.command(&left);
        assert_eq!((command["queue_revision"].as_str(), command["prev_tracks"].as_array().map(Vec::len)), (Some("7"), Some(1)));
        assert_eq!(
            command["next_tracks"][1],
            json!({ "uri": "spotify:track:x", "uid": "u-x", "provider": "context", "metadata": { "title": "x", "context_index": "2", "hidden": "true" }, "removed": ["context/spotify:playlist:p"] })
        );
        assert_eq!(command["next_tracks"][2]["uri"], "spotify:delimiter");
    }

    #[test]
    fn a_change_is_worked_out_again_on_the_queue_as_it_is_by_then() {
        // The same song in the next round isn't taken for the one that is out.
        let mut change = removal(vec![named(1, "b")]);
        assert_eq!(after(&mut change, "a b | a b"), "a | a b");
        assert_eq!(after(&mut change, "a | a b"), "a | a b");
        // The first song started, and one was queued on another device.
        let mut change = movement(3, "d", 1);
        assert_eq!(after(&mut change, "a b c d e"), "a d b c e");
        assert_eq!(after(&mut change, "+q b c d e"), "+q d b c e");
        // It started before the window's request came.
        assert_eq!(after(&mut movement(3, "d", 1), "b c d e"), "d b c e");
        assert_eq!(after(&mut movement(0, "a", 4), "a b c d e"), "b c d e a");
        assert_eq!(after(&mut movement(0, "z", 2), "a b"), "a b");
        // The one it was to come before has started. It stays where it is.
        let mut change = movement(3, "d", 0);
        assert_eq!(after(&mut change, "a b c d"), "d a b c");
        assert_eq!(after(&mut change, "b c d"), "b c d");
        // Before others queued by hand it is one of them.
        assert_eq!(after(&mut movement(2, "c", 0), "+a b c"), "+c +a b");
        // The window counts past what it isn't shown.
        assert_eq!(after(&mut movement(2, "c", 1), "a -x | b c"), "a -x | c b");
    }

    #[test]
    fn a_device_took_the_queue_when_it_has_it_from_some_song_on() {
        let sent = list("a b c");
        let out = [name(&list("d")[0])];
        for (now, yes) in
            [("a b c", true), ("a b c e f", true), ("b c e", true), ("a b", true), ("a b c d", false), ("a c b", false), ("d a b c", false), ("", false)]
        {
            assert_eq!(took(&list(now), &sent, &out), yes, "{now}");
        }
        assert!(took(&list("e"), &[], &out) && took(&[], &[], &out) && !took(&list("d"), &[], &out));
    }

    /// Has the device show these songs, while `playing` plays.
    fn has(s: &Stage, songs: &str, playing: &str) {
        let mut all = cluster("k");
        let state = all.player_state.mut_or_insert_default();
        state.next_tracks = list(songs);
        state.queue_revision = songs.into();
        state.track.mut_or_insert_default().uri = format!("spotify:track:{playing}");
        take_in(&s.shared, &all);
    }

    /// What was sent since, as the device and the songs of a queue or what else it was told.
    async fn sent(s: &Stage) -> Vec<String> {
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(3)).await;
            let all = s.bodies();
            if !all.is_empty() {
                return all
                    .iter()
                    .map(|(to, body)| {
                        let command = &body["command"];
                        let Some(next) = command["next_tracks"].as_array() else { return format!("{to} {}", command["endpoint"].as_str().unwrap()) };
                        format!(
                            "{to} {} [{}]",
                            next.iter().map(|t| t["uid"].as_str().unwrap().trim_start_matches("u-").to_string()).collect::<Vec<_>>().join(" "),
                            command["queue_revision"].as_str().unwrap()
                        )
                    })
                    .collect();
            }
        }
        Vec::new()
    }

    fn shown(s: &Stage) -> String {
        let known = lock(&s.shared.others.known);
        known.shown.iter().flatten().map(|q| q.uid.trim_start_matches("u-").to_string()).collect::<Vec<_>>().join(" ")
    }

    fn unqueue(n: u32, song: &str, asked: u64) -> Ask {
        let (_, uri, uid) = named(0, song);
        Ask::RemoveFromQueue { n, uri, uid, asked }
    }

    #[tokio::test]
    async fn songs_leave_the_queue_of_the_device_that_plays_and_come_back() {
        let s = Stage::set();
        has(&s, "+a b | c", "now");
        let songs = [(2, "c"), (0, "a")].map(|(n, song)| (n, named(0, song).1, named(0, song).2)).to_vec();
        s.ask(Ask::RemoveAllFromQueue { songs, asked: 1 });
        assert_eq!(sent(&s).await, ["k b delimiter0 [+a b | c]"]);
        // Any other news of it isn't the answer.
        has(&s, "+a b | c", "now");
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(lock(&s.shared.others.line).busy);
        has(&s, "b | e", "now");
        s.done().await;
        assert_eq!(shown(&s), "b e");
        s.ask(Ask::PutAllBack { removed: vec![2, 1], asked: 3 });
        assert_eq!(sent(&s).await, ["k a b delimiter0 c e [b | e]"]);
        has(&s, "+a b | c e", "now");
        s.done().await;
        assert_eq!(shown(&s), "a b c e");
        // It can't be brought back twice.
        s.ask(Ask::PutBack { removed: 1, asked: 5 });
        s.done().await;
        assert!(s.nothing_asked());
    }

    #[tokio::test]
    async fn a_song_the_device_forgot_is_queued_and_moved_to_its_place() {
        let s = Stage::set();
        has(&s, "a b c", "now");
        s.ask(unqueue(1, "b", 1));
        assert_eq!(sent(&s).await, ["k a c [a b c]"]);
        has(&s, "a c", "now");
        s.done().await;
        s.ask(Ask::PutBack { removed: 1, asked: 2 });
        assert_eq!(sent(&s).await, ["k a b c [a c]"]);
        // It leaves it out without a word.
        tokio::time::sleep(SHOWS_IN).await;
        assert_eq!(sent(&s).await, ["k add_to_queue"]);
        // It has another name now.
        has(&s, "+b' a c", "now");
        assert_eq!(sent(&s).await, ["k a b' c [+b' a c]"]);
        has(&s, "a +b' c", "now");
        s.done().await;
        assert_eq!(shown(&s), "a b' c");
    }

    #[tokio::test]
    async fn a_song_is_moved_also_when_the_queue_changed_meanwhile() {
        let s = Stage::set();
        has(&s, "a b c d", "now");
        s.ask(Ask::MoveInQueue { n: 3, uri: "spotify:track:d".into(), uid: "u-d".into(), to: 1, asked: 1 });
        assert_eq!(sent(&s).await, ["k a d b c [a b c d]"]);
        // Someone queued a song there, and ours was sent for the queue before.
        has(&s, "+q a b c d", "now");
        assert_eq!(sent(&s).await, ["k q a d b c [+q a b c d]"]);
        // The first one started since.
        has(&s, "a d b c", "q");
        s.done().await;
        assert_eq!(shown(&s), "a d b c");
    }

    #[tokio::test]
    async fn a_song_plays_from_the_queue_and_those_before_it_still_come() {
        let s = Stage::set();
        has(&s, "a b c", "now");
        s.ask(Ask::PlayFromQueue { n: 2, uri: "spotify:track:c".into(), uid: "u-c".into(), asked: 1 });
        assert_eq!(sent(&s).await, ["k c a b [a b c]"]);
        has(&s, "c a b", "now");
        assert_eq!(sent(&s).await, ["k skip_next"]);
        has(&s, "a b", "c");
        s.done().await;
        assert_eq!(shown(&s), "a b");
    }

    #[tokio::test]
    async fn of_a_song_that_comes_twice_the_picked_one_plays() {
        let s = Stage::set();
        has(&s, "a b a'", "now");
        s.ask(Ask::PlayFromQueue { n: 2, uri: "spotify:track:a".into(), uid: "u-a'".into(), asked: 1 });
        assert_eq!(sent(&s).await, ["k a' a b [a b a']"]);
        has(&s, "a' a b", "now");
        assert_eq!(sent(&s).await, ["k skip_next"]);
        has(&s, "a b", "a");
        s.done().await;
    }

    #[tokio::test]
    async fn of_the_rounds_of_a_list_on_repeat_the_picked_one_plays() {
        let s = Stage::set();
        has(&s, "a b | a b", "now");
        s.ask(Ask::PlayFromQueue { n: 2, uri: "spotify:track:a".into(), uid: "u-a".into(), asked: 1 });
        assert_eq!(sent(&s).await, ["k a a b delimiter0 b [a b | a b]"]);
        has(&s, "a a b | b", "now");
        assert_eq!(sent(&s).await, ["k skip_next"]);
        has(&s, "a b | b", "a");
        s.done().await;
    }

    #[tokio::test]
    async fn a_song_on_repeat_by_itself_plays_without_a_change() {
        let s = Stage::set();
        has(&s, "a | a", "now");
        s.ask(Ask::PlayFromQueue { n: 1, uri: "spotify:track:a".into(), uid: "u-a".into(), asked: 1 });
        assert_eq!(sent(&s).await, ["k skip_next"]);
        has(&s, "a", "a");
        s.done().await;
    }

    #[tokio::test]
    async fn songs_are_never_brought_back_to_another_device() {
        let s = Stage::set();
        has(&s, "a b c", "now");
        s.ask(unqueue(1, "b", 1));
        assert_eq!(sent(&s).await.len(), 1);
        has(&s, "a c", "now");
        s.done().await;
        s.ask(Ask::PutBack { removed: 1, asked: 2 });
        assert_eq!(sent(&s).await, ["k a b c [a c]"]);
        // The music goes elsewhere before that shows.
        let mut all = cluster("p");
        all.player_state.mut_or_insert_default().next_tracks = list("x y");
        take_in(&s.shared, &all);
        s.done().await;
        assert!(s.nothing_asked());
    }

    #[tokio::test]
    async fn a_refusal_leaves_the_queue_as_it_was() {
        let s = Stage::set();
        has(&s, "a b", "now");
        // It says yes and does nothing.
        s.ask(unqueue(0, "a", 1));
        s.done().await;
        assert_eq!((sent(&s).await.len(), shown(&s)), (1, "a b".into()));
        s.refuses();
        s.ask(unqueue(0, "a", 2));
        s.done().await;
        assert_eq!((sent(&s).await.len(), shown(&s)), (1, "a b".into()));
    }

    #[tokio::test]
    async fn a_queue_only_goes_to_the_device_that_has_the_music() {
        let s = Stage::set();
        has(&s, "a b", "now");
        // It is on its way elsewhere.
        lock(&s.shared.others.known).told.moving = Some("p".into());
        s.ask(unqueue(0, "a", 1));
        s.done().await;
        // Spotify isn't heard, so that what is known may be old.
        lock(&s.shared.others.known).told.moving = None;
        lock(&s.shared.others.known).live = false;
        s.ask(unqueue(0, "a", 2));
        s.done().await;
        assert!(s.nothing_asked());
        // It went to the phone while the answer was waited for. Nothing is sent there.
        has(&s, "a b", "now");
        s.ask(unqueue(0, "a", 3));
        assert_eq!(sent(&s).await, ["k b [a b]"]);
        take_in(&s.shared, &cluster("p"));
        s.done().await;
        assert!(s.nothing_asked());
    }
}
