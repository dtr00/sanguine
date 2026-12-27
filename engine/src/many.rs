//! Changes of many songs at once: in a playlist, in Liked Songs and in the queue. Each is sent in as few requests as it takes,
//! one after another, and stops at the first that fails. What was really done is remembered, to be taken back exactly.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use librespot_core::Session;
use librespot_protocol::collection2v2::CollectionItem;
use serde_json::json;

use crate::library::{self, Edit, RowList, Run};
use crate::protocol::{Ask, Queued, Tell};
use crate::{Shared, holders, lock, now_ms, playback, queue, sync, tell};

/// Songs in one change of a playlist, and in one of Liked Songs.
const AT_ONCE: usize = 100;

/// Changes that can still be taken back.
const REMEMBERED: usize = 32;

/// What a change did, by the window's number for it.
#[derive(Default)]
pub struct Made(VecDeque<(u64, What)>);

#[derive(Clone, Debug, PartialEq)]
enum What {
    Added(Vec<String>),
    Removed(Vec<Run>),
    Liked(Vec<String>),
    /// With when each was liked, where that is known.
    Unliked(Vec<(String, Option<i64>)>),
}

impl Made {
    fn note(&mut self, asked: u64, what: What) {
        self.0.retain(|m| m.0 != asked);
        if self.0.len() == REMEMBERED {
            self.0.pop_front();
        }
        self.0.push_back((asked, what));
    }

    fn take(&mut self, asked: u64) -> Option<What> {
        self.0.remove(self.0.iter().position(|m| m.0 == asked)?).map(|m| m.1)
    }
}

fn over(asked: u64, made: usize, all: usize, offline: bool) {
    tell(Tell::Many { asked, made, left: all - made, offline });
}

/// The rows at `places`, which go up, in changes of `AT_ONCE`: the last of them first, so that those before keep their names.
fn removals(rows: &RowList, places: &[usize]) -> Vec<Edit> {
    places.rchunks(AT_ONCE).map(|part| Edit::RemoveAll(rows.names(part))).collect()
}

fn insertions(songs: &[(usize, String)]) -> Vec<Edit> {
    songs.chunks(AT_ONCE).map(|part| Edit::InsertAll(part.to_vec())).collect()
}

/// Makes `steps` one after another, for a caller that has the playlist's turn, and shows how it stands then. Answers how many were made.
async fn make(shared: &Shared, session: &Session, id: &str, steps: Vec<Edit>) -> usize {
    let (mut rows, mut made) = (None, 0);
    for step in &steps {
        match sync::edit_playlist(shared, session, id, step).await {
            Ok(now) => (rows, made) = (now.or(rows), made + 1),
            Err(e) => {
                log::error!("change of many, step {} of {}: {e}", made + 1, steps.len());
                sync::show_unchanged(shared, session, id).await;
                return made;
            }
        }
    }
    sync::show_changed(shared, session, id, rows).await;
    holders::tell_of(shared, id);
    made
}

/// Shows a playlist as it was, when it couldn't be changed.
async fn unread(shared: &Shared, session: &Session, id: &str, e: library::Fail) {
    log::error!("change of many: {e}");
    sync::show_unchanged(shared, session, id).await;
}

/// The rows of a playlist, or nothing when it couldn't be looked at, and then it shows as it was.
async fn rows(shared: &Shared, session: &Session, id: &str) -> Option<RowList> {
    match sync::rows_now(shared, session, id).await {
        Ok(rows) => Some(rows.uris),
        Err(e) => {
            unread(shared, session, id, e).await;
            None
        }
    }
}

/// Carries out one of the changes this file is for. Any other is passed over.
pub async fn change(shared: &Shared, session: &Session, ask: Ask) {
    match ask {
        Ask::PutAll { id, uris, on, asked } => {
            let _turn = shared.turn(&id).await;
            let Some(rows) = rows(shared, session, &id).await else { return over(asked, 0, uris.len(), false) };
            if on {
                let lacking = rows.lacks(&uris);
                let steps = lacking.chunks(AT_ONCE).map(|part| Edit::Add(part.to_vec())).collect();
                let made = (make(shared, session, &id, steps).await * AT_ONCE).min(lacking.len());
                lock(&shared.made).note(asked, What::Added(lacking[..made].to_vec()));
                over(asked, made, lacking.len(), false);
            } else {
                remove(shared, session, &id, &rows, rows.holding(&uris), asked).await;
            }
        }
        Ask::RemoveRows { id, rows: named, asked } => {
            let _turn = shared.turn(&id).await;
            let Some(rows) = rows(shared, session, &id).await else { return over(asked, 0, named.len(), false) };
            match rows.places(&named) {
                Some(mut places) => {
                    places.sort_unstable();
                    places.dedup();
                    remove(shared, session, &id, &rows, places, asked).await;
                }
                None => {
                    unread(shared, session, &id, "some of the songs are no longer in the playlist".into()).await;
                    over(asked, 0, named.len(), false);
                }
            }
        }
        Ask::LikeAll { uris, on, asked } => like(shared, session, uris, on, asked).await,
        Ask::Restore { id, asked } => {
            let what = lock(&shared.made).take(asked);
            let done = match what {
                Some(what) => restore(shared, session, &id, what).await,
                // It came to nothing, and the window shows it as taken back all the same.
                None => {
                    if id == "liked" {
                        sync::send_list(shared, session, &id).await
                    } else {
                        drop(sync::show_again(shared, &id).await)
                    }
                    true
                }
            };
            if !done {
                let fix = if id == "liked" { "Check Liked Songs" } else { "Check the playlist" };
                tell(Tell::Notice { why: "Couldn’t undo all of it", fix, of: None });
            }
        }
        _ => {}
    }
}

/// Takes the rows at `places` of `rows` out of a playlist.
async fn remove(shared: &Shared, session: &Session, id: &str, rows: &RowList, places: Vec<usize>, asked: u64) {
    let steps = removals(rows, &places);
    let made = (make(shared, session, id, steps).await * AT_ONCE).min(places.len());
    lock(&shared.made).note(asked, What::Removed(rows.runs(&places[places.len() - made..])));
    over(asked, made, places.len(), false);
}

/// Takes back what a change did. Answers whether all of it could be.
async fn restore(shared: &Shared, session: &Session, id: &str, what: What) -> bool {
    let runs = match what {
        What::Liked(uris) => {
            let done = write_likes(session, uris.iter().map(|uri| unliked(uri))).await;
            sync::save_likes(shared, &uris[..done], false).await;
            sync::send_list(shared, session, id).await;
            return done == uris.len();
        }
        What::Unliked(songs) => {
            let done = write_likes(session, songs.iter().zip(times()).map(|((uri, at), now)| liked(uri, at.unwrap_or(now)))).await;
            let uris: Vec<String> = songs.iter().take(done).map(|s| s.0.clone()).collect();
            sync::save_likes(shared, &uris, true).await;
            // They go back where they were, which only the list from Spotify says.
            sync::send_list(shared, session, id).await;
            return done == songs.len();
        }
        What::Added(uris) => {
            let _turn = shared.turn(id).await;
            let Some(rows) = rows(shared, session, id).await else { return false };
            let steps = removals(&rows, &last_copies(&rows, &uris));
            let all = steps.len();
            return make(shared, session, id, steps).await == all;
        }
        What::Removed(runs) => runs,
    };
    let _turn = shared.turn(id).await;
    let Some(rows) = rows(shared, session, id).await else { return false };
    let steps = insertions(&rows.put_back(&runs));
    let all = steps.len();
    make(shared, session, id, steps).await == all
}

/// Where the last copy of each of `uris` is. Added at the end, that is the one that was.
fn last_copies(rows: &RowList, uris: &[String]) -> Vec<usize> {
    let held = rows.holding(uris);
    let last: HashMap<String, usize> = rows.names(&held).into_iter().zip(&held).map(|((uri, _), at)| (uri, *at)).collect();
    let mut places: Vec<usize> = last.into_values().collect();
    places.sort_unstable();
    places
}

/// Now, and a second earlier for each after that: Liked Songs are in the order of when they were liked.
fn times() -> impl Iterator<Item = i64> {
    (0..=(now_ms() / 1000) as i64).rev()
}

fn liked(uri: &str, at: i64) -> CollectionItem {
    CollectionItem { uri: uri.into(), added_at: at, is_removed: false, ..Default::default() }
}

fn unliked(uri: &str) -> CollectionItem {
    CollectionItem { uri: uri.into(), is_removed: true, ..Default::default() }
}

/// Writes `items` to Liked Songs. Answers how many were, which are the first.
async fn write_likes(session: &Session, items: impl Iterator<Item = CollectionItem>) -> usize {
    let items: Vec<CollectionItem> = items.collect();
    let mut made = 0;
    for part in items.chunks(AT_ONCE) {
        if let Err(e) = library::asked(session.spclient().write_collection("collection", part.to_vec())).await {
            log::error!("liking many: {e}");
            break;
        }
        made += part.len();
    }
    made
}

async fn like(shared: &Shared, session: &Session, uris: Vec<String>, on: bool, asked: u64) {
    // When they were liked is where they are in the list, for putting them back. Without it they can still be unliked.
    let when: HashMap<String, i64> =
        if on { HashMap::new() } else { library::read(session, || library::liked_when(session)).await.map(|l| l.0.into_iter().collect()).unwrap_or_default() };
    let made = if on {
        write_likes(session, uris.iter().zip(times()).map(|(uri, at)| liked(uri, at))).await
    } else {
        write_likes(session, uris.iter().map(|uri| unliked(uri))).await
    };
    let done = &uris[..made];
    let what = if on { What::Liked(done.to_vec()) } else { What::Unliked(done.iter().map(|uri| (uri.clone(), when.get(uri).copied())).collect()) };
    lock(&shared.made).note(asked, what);
    if made > 0 {
        sync::save_likes(shared, done, on).await;
    }
    over(asked, made, uris.len(), false);
}

/// Takes back what the window shows as done, when Spotify can't be reached to do it.
pub async fn refuse(shared: &Shared, ask: &Ask) {
    let (id, asked, all) = match ask {
        Ask::PutAll { id, uris, asked, .. } => (id.as_str(), *asked, uris.len()),
        Ask::RemoveRows { id, rows, asked } => (id.as_str(), *asked, rows.len()),
        Ask::LikeAll { uris, asked, .. } => ("", *asked, uris.len()),
        Ask::Restore { id, .. } => {
            tell(Tell::Notice { why: "Couldn’t undo it", fix: "Check your internet", of: None });
            return drop(sync::show_again(shared, id).await);
        }
        _ => return,
    };
    over(asked, 0, all, true);
    if !id.is_empty() {
        sync::show_again(shared, id).await;
    }
}

/// Queues songs in their order: the player takes one after another.
pub fn queue(shared: &Arc<Shared>, uris: Vec<String>, asked: u64) {
    {
        let mut queue = lock(&shared.queue);
        uris.iter().for_each(|uri| queue.queues(uri));
    }
    if lock(&shared.nap).is_some() {
        let owner = shared;
        let shared = shared.clone();
        return owner.spawn(async move { queue_for_later(&shared, uris, asked).await });
    }
    to_player(shared, &uris, asked);
}

fn to_player(shared: &Shared, uris: &[String], asked: u64) {
    let Some(line) = lock(&shared.line).clone() else { return over(asked, 0, uris.len(), false) };
    uris.iter().for_each(|uri| line.command("add_to_queue", json!({ "uri": uri })));
    over(asked, uris.len(), uris.len(), false);
}

/// Adds songs to what a sleeping player has coming up.
async fn queue_for_later(shared: &Shared, uris: Vec<String>, asked: u64) {
    let Some(session) = shared.session_soon().await else { return over(asked, 0, uris.len(), true) };
    let mut songs = HashMap::new();
    for part in uris.chunks(library::BATCH) {
        match sync::known_songs(shared, &session, part).await {
            Ok((found, _)) => songs.extend(found.into_iter().map(|s| (s.uri.clone(), s))),
            Err(e) => {
                log::error!("queueing many: {e}");
                return over(asked, 0, uris.len(), false);
            }
        }
    }
    let found: Vec<Queued> =
        uris.iter().filter_map(|uri| songs.get(uri)).map(|song| Queued { song: song.clone(), from: "queue".into(), uid: String::new() }).collect();
    let upcoming = {
        let mut nap = lock(&shared.nap);
        nap.as_mut().map(|nap| {
            let at = playback::after_queued(&nap.upcoming);
            nap.upcoming.splice(at..at, found.iter().cloned());
            nap.upcoming.clone()
        })
    };
    match upcoming {
        Some(upcoming) => {
            queue::show(shared, upcoming);
            over(asked, found.len(), uris.len(), false);
        }
        // It woke up meanwhile.
        None => to_player(shared, &uris, asked),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn songs(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("spotify:track:{i:022}")).collect()
    }

    fn list(uris: &[String]) -> RowList {
        uris.iter().collect()
    }

    /// How a playlist stands after `steps`, each made on what the one before left. Counts its changes and the most songs in one.
    fn after(rows: &RowList, steps: Vec<Edit>) -> (RowList, usize, usize) {
        let (mut rows, count, mut most) = (rows.clone(), steps.len(), 0);
        for step in steps {
            most = most.max(match &step {
                Edit::Add(uris) => uris.len(),
                Edit::RemoveAll(named) => named.len(),
                Edit::InsertAll(songs) => songs.len(),
                _ => unreachable!(),
            });
            let (ops, now) = library::plan(&rows, &step).unwrap().unwrap();
            assert_eq!(library::done(&rows, &ops), now, "what is sent isn't what is shown");
            rows = now;
        }
        (rows, count, most)
    }

    #[test]
    fn many_songs_go_out_and_come_back_to_their_places() {
        let all = songs(2_000);
        // Every song there is twice.
        let twice: Vec<String> = all.iter().chain(&all).cloned().collect();
        for (from, picked) in [
            (&all[..5], vec![4]),
            (&all[..5], vec![0, 1]),
            (&all[..5], (0..5).collect()),
            (&all[..300], (100..150).collect()),
            (&all[..], (0..2_000).step_by(2).collect::<Vec<_>>()),
            (&all[..], (0..2_000).collect()),
            (&twice[..], (1_999..3_000).collect()),
        ] {
            let rows = list(from);
            let (left, requests, most) = after(&rows, removals(&rows, &picked));
            assert_eq!((left.len(), requests), (rows.len() - picked.len(), picked.len().div_ceil(AT_ONCE)));
            assert!(most <= AT_ONCE);
            let (back, requests, _) = after(&left, insertions(&left.put_back(&rows.runs(&picked))));
            assert_eq!((back, requests), (rows, picked.len().div_ceil(AT_ONCE)));
        }
    }

    #[test]
    fn songs_come_back_beside_the_ones_they_were_beside_when_the_list_changed_since() {
        let s = songs(9);
        let rows = list(&s[..6]);
        let runs = rows.runs(&[1, 2, 5]);
        // Song 0 went and 8 came in front. The last one had none after it.
        let now = list(&[s[8].clone(), s[3].clone(), s[4].clone(), s[7].clone()]);
        let (back, ..) = after(&now, insertions(&now.put_back(&runs)));
        assert_eq!(back, list(&[8, 1, 2, 3, 4, 7, 5].map(|i| s[i].clone())));
        // The one after them is gone too: as far down as they were.
        let now = list(&[s[8].clone(), s[4].clone()]);
        let (back, ..) = after(&now, insertions(&now.put_back(&runs[..1])));
        assert_eq!(back, list(&[8, 1, 2, 4].map(|i| s[i].clone())));
    }

    #[test]
    fn only_songs_that_are_missing_are_added_and_only_those_are_taken_back() {
        let s = songs(2_010);
        let rows = list(&s[..10]);
        let lacking = rows.lacks(&[&s[5..], &s[8..12]].concat());
        assert_eq!(lacking, s[10..]);
        let (full, requests, most) = after(&rows, lacking.chunks(AT_ONCE).map(|part| Edit::Add(part.to_vec())).collect());
        assert_eq!((full.len(), requests, most), (2_010, 20, AT_ONCE));
        // One of them is there before that as well by now.
        let more = list(&[&s[15..16], &s[..]].concat());
        let (left, ..) = after(&more, removals(&more, &last_copies(&more, &lacking)));
        assert_eq!(left, list(&[&s[15..16], &s[..10]].concat()));
    }

    #[test]
    fn songs_are_queued_in_their_order() {
        let shared = Arc::new(Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50));
        let (line, mut told) = crate::sound::Line::to_nobody();
        *lock(&shared.line) = Some(line);
        for n in [1, 2, 50, 2_000] {
            let uris = songs(n);
            crate::requests::answer(&shared, Ask::QueueAll { uris: uris.clone(), asked: 1 });
            let sent: Vec<String> = std::iter::from_fn(|| told.try_recv().ok()).map(|c| c["uri"].as_str().unwrap().to_string()).collect();
            assert_eq!(sent, uris);
        }
    }

    #[test]
    fn a_change_is_taken_back_once_and_old_ones_are_forgotten() {
        let mut made = Made::default();
        for n in 0..REMEMBERED as u64 + 3 {
            made.note(n, What::Added(songs(1)));
        }
        assert_eq!((made.take(2), made.take(3)), (None, Some(What::Added(songs(1)))));
        assert!(made.take(3).is_none() && made.0.len() == REMEMBERED - 1);
    }

    #[test]
    fn the_first_song_liked_is_the_newest() {
        let at: Vec<i64> = times().take(3).collect();
        assert_eq!((at[0] - at[1], at[1] - at[2]), (1, 1));
    }
}
