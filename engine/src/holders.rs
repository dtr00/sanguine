//! Which of the account's own playlists a song is in, and how many songs each has. It is told from what was read
//! or saved before. A playlist nothing is known of, or that changed on another device, is read a little later.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use librespot_core::Session;

use crate::budget::{self, For};
use crate::library::{self, Edit, Row, RowList, Standing};
use crate::protocol::{Holder, Tell};
use crate::{Shared, ahead, cache, lock, news, now_ms, tell};

/// The songs a question is about: one, or several under the window's number for that.
#[derive(Clone, Default)]
pub struct Wanted {
    uri: String,
    many: Option<(u64, Arc<HashSet<Row>>)>,
}

impl Wanted {
    pub fn one(uri: &str) -> Wanted {
        Wanted { uri: uri.into(), many: None }
    }

    pub fn many(uris: &[String], asked: u64) -> Wanted {
        Wanted { uri: String::new(), many: Some((asked, Arc::new(uris.iter().map(|u| Row::new(u)).collect()))) }
    }

    fn count(&self, rows: &RowList) -> (usize, usize) {
        match &self.many {
            Some((_, wanted)) => rows.count_of(wanted),
            None => rows.count(&self.uri),
        }
    }

    fn tell(self, lists: Vec<Holder>) {
        match self.many {
            Some((asked, _)) => tell(Tell::Among { asked, lists }),
            None => tell(Tell::Holders { uri: self.uri, lists }),
        }
    }
}

#[derive(Default)]
pub struct Holders {
    /// What was last asked about.
    wanted: Mutex<Wanted>,
    /// When playlists may be read for this again, in Unix ms. Held while they are.
    due: tokio::sync::Mutex<u64>,
}

impl Holders {
    pub async fn forget(&self) {
        *lock(&self.wanted) = Wanted::default();
        *self.due.lock().await = 0;
    }
}

/// How many playlists are read in one go, how long after each the next one is, and how long until there may be more.
const AT_MOST: usize = 10;
const BETWEEN: Duration = Duration::from_secs(1);
const NEXT_MS: u64 = 5 * 60_000;

/// Says which playlists hold what is `wanted`, then reads a few of those that couldn't be told about.
pub async fn answer(shared: Arc<Shared>, wanted: Wanted) {
    *lock(&shared.holders.wanted) = wanted.clone();
    let mine = tokio::task::spawn_blocking(|| cache::playlists().unwrap_or_default().into_iter().filter(|p| p.mine).map(|p| p.id).collect());
    let Ok(mine) = mine.await else { return };
    let (lists, unread) = look(&shared, mine, &wanted).await;
    wanted.tell(lists);
    read_some(&shared, unread).await;
}

/// What is known of the playlists `mine` and what is `wanted`, and those of them worth reading.
async fn look(shared: &Shared, mine: Vec<String>, wanted: &Wanted) -> (Vec<Holder>, Vec<String>) {
    let read: HashSet<String> = lock(&shared.rows).keys().cloned().collect();
    let own = lock(&shared.own).clone();
    let song = wanted.clone();
    let saved = tokio::task::spawn_blocking(move || {
        mine.into_iter().map(|id| if read.contains(&id) { (id, None, false) } else { from_disk(id, &song, &own) }).collect::<Vec<_>>()
    });
    let (mut lists, mut unread) = (Vec::new(), Vec::new());
    // One that was changed while the files were read is newer here.
    let rows = |id: &str| lock(&shared.rows).get(id).map(|r| holder(id, &r.uris, wanted));
    for (id, saved, worth) in saved.await.unwrap_or_default() {
        let read = rows(&id);
        if worth && read.is_none() {
            unread.push(id);
        }
        lists.extend(read.or(saved));
    }
    (lists, unread)
}

fn holder(id: &str, rows: &RowList, wanted: &Wanted) -> Holder {
    let (songs, has) = wanted.count(rows);
    Holder { id: id.into(), songs, has: Some(has) }
}

fn from_disk(id: String, wanted: &Wanted, own: &HashMap<String, Standing>) -> (String, Option<Holder>, bool) {
    let saved = match cache::rows(&id) {
        Some(rows) => Some((rows.uris, Some(rows.revision))),
        None => cache::addresses(&id).map(|rows| (rows, None)),
    };
    let (holder, worth) = judge(&id, wanted, saved, own.get(&id));
    (id, holder, worth)
}

/// What the saved rows of a playlist, and their revision if that was saved too, say now that it stands as `now`, and
/// whether it is worth reading. With another number of rows than now it isn't known what is in it.
fn judge(id: &str, wanted: &Wanted, saved: Option<(RowList, Option<Vec<u8>>)>, now: Option<&Standing>) -> (Option<Holder>, bool) {
    let unknown = now.map(|n| Holder { id: id.into(), songs: n.length, has: None });
    let Some((rows, revision)) = saved else { return (unknown, true) };
    let as_long = now.is_none_or(|n| n.length == rows.len());
    let same = now.is_none_or(|n| revision.map_or(as_long, |r| r == n.revision));
    (if as_long { Some(holder(id, &rows, wanted)) } else { unknown }, !same)
}

/// Reads a few of `unread`, one after another, unless that was done a short while ago.
async fn read_some(shared: &Shared, unread: Vec<String>) {
    if unread.is_empty() {
        return;
    }
    let Ok(mut due) = shared.holders.due.try_lock() else { return };
    let Some(session) = shared.session().filter(|s| !s.is_invalid()) else { return };
    if now_ms() < *due {
        return;
    }
    *due = now_ms() + NEXT_MS;
    for (i, id) in unread.iter().take(AT_MOST).enumerate() {
        if i > 0 {
            tokio::time::sleep(BETWEEN).await;
        }
        let _turn = shared.turn(id).await;
        let Ok(list) = library::playlist_id(id) else { continue };
        // It was opened or changed meanwhile.
        if lock(&shared.rows).contains_key(id) {
            continue;
        }
        match library::rows(&session, &list).await {
            Ok(rows) => {
                cache::save_rows(id, &rows);
                let wanted = lock(&shared.holders.wanted).clone();
                let lists = vec![holder(id, &rows.uris, &wanted)];
                wanted.tell(lists);
                lock(&shared.own).insert(id.clone(), Standing { revision: rows.revision, length: rows.uris.len() });
            }
            // Spotify has trouble, so it is left alone.
            Err(e) => return log::warn!("what is in a playlist: {e}"),
        }
    }
}

/// Finds out how the account's own playlists stand, which the window is told where it is new, and reads what is in those that nothing
/// is known of or that changed, as many as may be asked for now.
pub async fn read_changed(shared: &Shared, session: &Session) -> Result<bool, library::Fail> {
    if !news::look_at_library(shared, session).await? {
        return Ok(false);
    }
    let own = lock(&shared.own).clone();
    let unread = tokio::task::spawn_blocking(move || {
        let short = own.iter().filter(|(_, s)| s.length <= LONGEST_AHEAD);
        short.filter(|(id, _)| from_disk(id.to_string(), &Wanted::default(), &own).2).map(|(id, _)| id.clone()).collect::<Vec<_>>()
    });
    for id in unread.await? {
        if budget::may(For::Screen).is_err() {
            break;
        }
        let _turn = shared.turn(&id).await;
        let then = ahead::now_is(shared, &id);
        let rows = library::rows(session, &library::playlist_id(&id)?).await?;
        if !ahead::as_it_was(shared, &id, then) {
            continue;
        }
        cache::save_rows(&id, &rows);
        // One that was opened is changed from what is in memory.
        lock(&shared.rows).remove(&id);
    }
    Ok(true)
}

/// Songs in a playlist that is still read for this ahead of time: each 500 are a request.
const LONGEST_AHEAD: usize = 2000;

/// Says that a `put` of `id` is over, after how the playlist stands now, if that is known. Any other edit isn't told of.
pub fn put_over(shared: &Shared, id: &str, edit: &Edit) {
    let Edit::Put { uri, .. } = edit else { return };
    tell_wanted(shared, id, Wanted::one(uri));
    tell(Tell::Put { id: id.into(), uri: uri.clone() });
}

/// Says how a playlist stands to what was last asked about.
pub fn tell_of(shared: &Shared, id: &str) {
    let wanted = lock(&shared.holders.wanted).clone();
    if !wanted.uri.is_empty() || wanted.many.is_some() {
        tell_wanted(shared, id, wanted);
    }
}

fn tell_wanted(shared: &Shared, id: &str, wanted: Wanted) {
    let known = lock(&shared.rows).get(id).map(|r| holder(id, &r.uris, &wanted));
    if let Some(known) = known {
        wanted.tell(vec![known]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::Rows;

    fn rows(uris: &[&str]) -> RowList {
        uris.iter().map(|u| format!("spotify:track:{u}")).collect()
    }

    fn told(songs: usize, has: Option<usize>) -> Option<Holder> {
        Some(Holder { id: "p".into(), songs, has })
    }

    #[test]
    fn a_playlist_that_changed_elsewhere_says_only_how_many_songs_it_has() {
        let now = |revision: u8, length| Standing { revision: vec![revision], length };
        let judged = |saved: Option<Option<u8>>, now: Option<Standing>| {
            judge("p", &Wanted::one("spotify:track:a"), saved.map(|r| (rows(&["a", "b", "a"]), r.map(|r| vec![r]))), now.as_ref())
        };
        // Saved, and nothing says otherwise.
        assert_eq!(judged(Some(Some(1)), None), (told(3, Some(2)), false));
        assert_eq!(judged(Some(None), None), (told(3, Some(2)), false));
        assert_eq!(judged(Some(Some(1)), Some(now(1, 3))), (told(3, Some(2)), false));
        assert_eq!(judged(Some(None), Some(now(1, 3))), (told(3, Some(2)), false));
        // Renamed or put in another order, most likely: taken as it is, and read to be sure.
        assert_eq!(judged(Some(Some(1)), Some(now(2, 3))), (told(3, Some(2)), true));
        // Something was added.
        assert_eq!(judged(Some(Some(1)), Some(now(2, 4))), (told(4, None), true));
        assert_eq!(judged(Some(None), Some(now(2, 4))), (told(4, None), true));
        // Never saved.
        assert_eq!(judged(None, Some(now(1, 5))), (told(5, None), true));
        assert_eq!(judged(None, None), (None, true));
    }

    #[tokio::test]
    async fn what_was_just_changed_counts_before_what_was_saved() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let ids: Vec<String> = ["changed", "saved", "listed", "never"].iter().map(|n| format!("spotify:playlist:{n}{}", std::process::id())).collect();
        let kept = |uris: &[&str]| Rows { revision: vec![1], name: "P".into(), uris: rows(uris) };
        cache::save_rows(&ids[0], &kept(&["b"]));
        lock(&shared.rows).insert(ids[0].clone(), kept(&["b", "a"]));
        cache::save_rows(&ids[1], &kept(&["a"]));
        cache::save_list(&ids[2], "P", &["spotify:track:b".to_string()], &[]);
        let (lists, unread) = look(&shared, ids.clone(), &Wanted::one("spotify:track:a")).await;
        let short: Vec<_> = lists.iter().map(|h| (h.id.as_str(), h.songs, h.has)).collect();
        assert_eq!(short, [(ids[0].as_str(), 2, Some(1)), (&ids[1], 1, Some(1)), (&ids[2], 1, Some(0))]);
        assert_eq!(unread, ids[3..]);
        // Of several songs each counts once, however often it is there.
        lock(&shared.rows).insert(ids[0].clone(), kept(&["b", "a", "b"]));
        let several = Wanted::many(&["a", "b", "c", "a"].map(|u| format!("spotify:track:{u}")), 7);
        let (lists, _) = look(&shared, ids[..3].to_vec(), &several).await;
        assert_eq!(lists.iter().map(|h| (h.songs, h.has)).collect::<Vec<_>>(), [(3, Some(2)), (1, Some(1)), (1, Some(1))]);
        // Without a connection nothing is read, and the next time isn't put off.
        read_some(&shared, unread).await;
        assert_eq!(*shared.holders.due.lock().await, 0);
    }
}
