//! The artists the person blocked. Spotify keeps them for the account, and its player passes over their songs: it stays silent, or
//! plays another song of the list. So it has to be known before one is asked for. The list only has addresses; who they are is
//! looked up once someone looks at it.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use librespot_core::Session;
use librespot_protocol::collection2v2::CollectionItem;
use serde::{Deserialize, Serialize};

use crate::protocol::Tell;
use crate::{Shared, ahead, cache, library, lock, now_ms, tell};

/// What Spotify calls its list of them.
const SET: &str = "artistban";

/// How long after an artist was unblocked the player may not have heard of it, in ms. It takes some 3 seconds.
const HEARD_IN: u64 = 10_000;

/// A blocked artist, since `at` in Unix seconds. `gone` when Spotify has nobody at that address.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Ban {
    pub id: String,
    pub at: i64,
    pub name: String,
    pub photo: String,
    pub gone: bool,
}

#[derive(Default)]
pub struct Blocked {
    /// The one blocked last first.
    list: Mutex<Vec<Ban>>,
    /// Whether Spotify's own list was read, now or when it was saved.
    here: AtomicBool,
    /// Held while they are looked up, so that nobody is twice.
    naming: tokio::sync::Mutex<()>,
    /// When artists were unblocked here, in Unix ms.
    freed: Mutex<HashMap<String, u64>>,
}

impl Blocked {
    pub fn has(&self, artist: &str) -> bool {
        lock(&self.list).iter().any(|b| b.id == artist)
    }

    pub fn ids(&self) -> HashSet<String> {
        lock(&self.list).iter().map(|b| b.id.clone()).collect()
    }

    /// Whether the player may still think that `artist` is blocked.
    pub fn just_freed(&self, artist: &str) -> bool {
        lock(&self.freed).get(artist).is_some_and(|at| now_ms() < at + HEARD_IN)
    }

    /// Takes in Spotify's list. What is known of who they are stays.
    fn take(&self, fresh: Vec<(String, i64)>) {
        let mut list = lock(&self.list);
        let mut had: HashMap<String, Ban> = list.drain(..).map(|b| (b.id.clone(), b)).collect();
        list.extend(fresh.into_iter().map(|(id, at)| Ban { at, ..had.remove(&id).unwrap_or(Ban { id, ..Default::default() }) }));
        sort(&mut list);
        self.here.store(true, SeqCst);
    }

    fn change(&self, id: &str, on: bool, at: i64) {
        let mut list = lock(&self.list);
        list.retain(|b| b.id != id);
        if on {
            list.push(Ban { id: id.into(), at, ..Default::default() });
            sort(&mut list);
            lock(&self.freed).remove(id);
        } else {
            lock(&self.freed).insert(id.into(), now_ms());
        }
    }

    /// Those nobody has looked up yet.
    fn nameless(&self) -> Vec<String> {
        lock(&self.list).iter().filter(|b| b.name.is_empty() && !b.gone).map(|b| b.id.clone()).collect()
    }

    fn name(&self, known: &library::Artists) {
        for b in lock(&self.list).iter_mut() {
            if let Some((name, photo)) = known.found.get(&b.id) {
                (b.name, b.photo) = (name.clone(), photo.clone());
            } else if known.gone.contains(&b.id) {
                b.gone = true;
            }
        }
    }

    #[cfg(test)]
    pub fn block(&self, artist: &str) {
        self.change(artist, true, 1);
    }

    pub fn forget(&self) {
        lock(&self.list).clear();
        lock(&self.freed).clear();
        self.here.store(false, SeqCst);
    }
}

fn sort(list: &mut [Ban]) {
    list.sort_by_key(|b| std::cmp::Reverse(b.at));
}

/// Shows who was blocked the last time, before there is a connection.
pub fn show_saved(shared: &Shared) {
    if let Some(list) = cache::blocked() {
        *lock(&shared.blocked.list) = list;
        shared.blocked.here.store(true, SeqCst);
        show(shared, false);
    }
}

fn show(shared: &Shared, failed: bool) {
    tell(Tell::Blocked { list: lock(&shared.blocked.list).clone(), here: shared.blocked.here.load(SeqCst), failed });
}

/// Keeps them for the next start, unless Spotify's list never came: then this is only a part of it.
fn save(shared: &Shared) {
    if shared.blocked.here.load(SeqCst) {
        cache::save_blocked(&lock(&shared.blocked.list));
    }
}

fn save_and_show(shared: &Shared, failed: bool) {
    save(shared);
    show(shared, failed);
}

/// Reads who is blocked. Answers whether that is known now: when it was changed here meanwhile it isn't.
pub async fn read(shared: &Shared, session: &Session) -> Result<bool, library::Fail> {
    let then = ahead::now_is(shared, ahead::BLOCKED);
    let fresh = library::collection(session, SET).await?.0;
    if !ahead::as_it_was(shared, ahead::BLOCKED, then) {
        return Ok(false);
    }
    shared.blocked.take(fresh.into_iter().filter(|(uri, _)| uri.starts_with("spotify:artist:")).collect());
    save_and_show(shared, false);
    Ok(true)
}

/// Looks up who they are, and first the list itself where it never came.
pub async fn name(shared: Arc<Shared>) {
    let shared = &*shared;
    let _one = shared.blocked.naming.lock().await;
    let named = async {
        let session = shared.session_soon().await.ok_or("no connection to Spotify")?;
        if !shared.blocked.here.load(SeqCst) {
            library::read(&session, || read(shared, &session)).await?;
        }
        let mut whole = true;
        for part in shared.blocked.nameless().chunks(library::BATCH) {
            let known = library::read(&session, || library::artists(&session, part)).await?;
            whole &= known.found.len() + known.gone.len() == part.len();
            shared.blocked.name(&known);
        }
        Ok::<_, library::Fail>(whole)
    };
    let failed = match named.await {
        Ok(whole) => !whole,
        Err(e) => {
            log::warn!("who is blocked: {e}");
            true
        }
    };
    save_and_show(shared, failed);
}

/// Blocks artist `id`, since `at`, or unblocks them.
pub async fn change(shared: &Shared, session: &Session, id: String, on: bool, at: i64) {
    let item = CollectionItem { uri: id.clone(), added_at: if on { at } else { 0 }, is_removed: !on, ..Default::default() };
    let done = library::asked(session.spclient().write_collection(SET, vec![item])).await;
    if let Err(e) = &done {
        log::error!("blocking: {e}");
    } else {
        shared.blocked.change(&id, on, at);
        save(shared);
    }
    tell(Tell::BlockOver { id, on, done: done.is_ok(), offline: false });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(b: &Blocked) -> Vec<String> {
        lock(&b.list).iter().map(|b| b.id.clone()).collect()
    }

    #[test]
    fn a_fresh_list_keeps_the_names_and_goes_by_when_they_were_blocked() {
        let b = Blocked::default();
        b.take(vec![("a".into(), 5), ("b".into(), 9), ("c".into(), 7)]);
        assert_eq!(ids(&b), ["b", "c", "a"]);
        let found = [("a".to_string(), ("Ann".to_string(), "photo".to_string()))].into();
        b.name(&library::Artists { found, gone: ["b".to_string()].into() });
        assert_eq!(b.nameless(), ["c"]);
        b.take(vec![("a".into(), 5), ("b".into(), 9), ("d".into(), 1)]);
        assert_eq!((ids(&b), b.nameless()), (vec!["b".into(), "a".into(), "d".into()], vec!["d".into()]));
        assert_eq!(lock(&b.list)[1], Ban { id: "a".into(), at: 5, name: "Ann".into(), photo: "photo".into(), gone: false });
    }

    /// Someone was blocked here before Spotify's list came.
    #[test]
    fn a_part_of_the_list_is_not_kept_for_the_whole() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        cache::clear();
        shared.blocked.block("a");
        save(&shared);
        assert_eq!(cache::blocked(), None);
        shared.blocked.take(vec![("a".into(), 1), ("b".into(), 2)]);
        save(&shared);
        assert_eq!(cache::blocked().map(|list| list.len()), Some(2));
        cache::clear();
    }

    #[test]
    fn one_who_was_just_unblocked_is_known_as_such_until_blocked_again() {
        let b = Blocked::default();
        b.take(vec![("a".into(), 5), ("b".into(), 9)]);
        assert!(b.has("a") && !b.just_freed("a"));
        b.change("a", false, 0);
        assert!(!b.has("a") && b.just_freed("a") && !b.just_freed("b"));
        b.change("a", true, 12);
        assert!(!b.just_freed("a"));
        // In the place it had by then.
        assert_eq!(ids(&b), ["a", "b"]);
        b.forget();
        assert!(ids(&b).is_empty() && !b.here.load(SeqCst));
    }
}
