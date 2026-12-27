//! What Spotify says by itself when the account is changed elsewhere: on a phone, on its website, in its own app. It
//! comes over a line that is only listened to, and each piece of news is taken in after the changes asked for here, so
//! that an older state never shows over a newer one. After a break in the line, and when the person comes back to the
//! window, it is looked whether anything was missed.
//!
//! The log says which kinds came and how many, never whose or which.

use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use librespot_core::Session;
use librespot_protocol::playlist4_external::{PlaylistModificationInfo, RootlistModificationInfo};
use protobuf::Message as _;
use serde_json::Value;
use tokio::time::Instant;

use crate::library::{self, Fail};
use crate::protocol::Ask;
use crate::ws::Frame;
use crate::{Shared, ahead, blocked, cache, holders, lock, now_ms, quality, sync, tuning};

/// Something that isn't as it was.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// The list of playlists, which now has this revision. Empty when that wasn't said.
    Library(Vec<u8>),
    /// Playlist `id`: its songs, its name or its picture.
    List { id: String, revision: Vec<u8> },
    /// Songs were liked or unliked, or something else happened to the collection when it can't be read.
    Likes(Option<Vec<(String, bool)>>),
    /// Artists were blocked or unblocked.
    Blocked,
    /// What Spotify keeps of the account's settings.
    Account,
    /// Nobody knows. `open` is the page on screen.
    Missed { open: String },
}

/// What is needed to know news from what is known already.
#[derive(Default)]
pub struct Known {
    /// The revision of the list of playlists as last read, and where Spotify's record of the liked songs was.
    pub root: Mutex<Vec<u8>>,
    pub likes: Mutex<String>,
    /// What was made of songs' hearts here in this run. Spotify tells of these too.
    pub hearts: Mutex<HashMap<String, bool>>,
    /// Whether the saved copy of the liked songs couldn't follow one of those.
    pub unsaved: std::sync::atomic::AtomicBool,
    /// Changes asked for here that aren't done yet.
    pub asked: std::sync::atomic::AtomicUsize,
    /// When it was last looked whether anything was missed, and how each playlist stood, in Unix ms.
    looked: Mutex<u64>,
    lists: Mutex<HashMap<String, u64>>,
    /// Since when Spotify tells of changes, in Unix ms, or 0 while it doesn't, and the playlists of the library, of which it does.
    pub since: std::sync::atomic::AtomicU64,
    pub listed: Mutex<std::collections::HashSet<String>>,
}

impl Known {
    pub fn forget(&self) {
        lock(&self.root).clear();
        lock(&self.likes).clear();
        lock(&self.hearts).clear();
        lock(&self.lists).clear();
        lock(&self.listed).clear();
        *lock(&self.looked) = 0;
        // Until the line of the next account is open, nothing is told of its lists.
        self.since.store(0, SeqCst);
        self.unsaved.store(false, SeqCst);
        // What was still to be done went with the account.
        self.asked.store(0, SeqCst);
    }

    pub fn busy(&self) -> bool {
        self.asked.load(SeqCst) > 0
    }
}

/// How long news waits for more of the same, and at most. Spotify tells of one change in several pieces.
const SETTLES: Duration = Duration::from_millis(300);
const WAITS: Duration = Duration::from_secs(2);

/// Spotify closes a line on which nothing is said for much longer than this.
pub const PING: Duration = Duration::from_secs(30);

/// How long after a look the next one is worth it, in ms.
const LOOK_AGAIN: u64 = 60_000;

#[derive(serde::Deserialize)]
pub struct Said {
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub uri: String,
    #[serde(default)]
    payloads: Vec<Value>,
}

impl Said {
    /// What it carries: protobuf or JSON, unpacked.
    pub fn payload(&self) -> Option<Vec<u8>> {
        let bytes = match self.payloads.first()? {
            // Collection updates are JSON as it is, in a string.
            Value::String(text) => match base64::engine::general_purpose::STANDARD.decode(text) {
                Ok(bytes) => bytes,
                Err(_) => return Some(text.clone().into_bytes()),
            },
            other => return serde_json::to_vec(other).ok(),
        };
        if !self.headers.iter().any(|(name, value)| name.eq_ignore_ascii_case("transfer-encoding") && value == "gzip") {
            return Some(bytes);
        }
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(&bytes[..]).take(16 << 20).read_to_end(&mut out).ok()?;
        Some(out)
    }
}

/// What a message is about, or nothing when that is no concern of ours. One that can't be read says only that something
/// of its kind changed, which is then looked up.
fn meant(said: &Said) -> Option<Change> {
    if said.uri.starts_with("spotify:user:attributes:") {
        return Some(Change::Account);
    }
    let path: Vec<&str> = said.uri.strip_prefix("hm://")?.trim_end_matches('/').split('/').collect();
    let payload = || said.payload().unwrap_or_default();
    match path[..] {
        ["playlist", .., "playlist", id] => {
            let info = PlaylistModificationInfo::parse_from_bytes(&payload()).unwrap_or_default();
            let named = String::from_utf8_lossy(info.uri()).into_owned();
            let id = if library::playlist_id(&named).is_ok() { named } else { format!("spotify:playlist:{id}") };
            library::playlist_id(&id).ok()?;
            Some(Change::List { id, revision: info.new_revision().to_vec() })
        }
        ["playlist", .., "rootlist"] => {
            let info = RootlistModificationInfo::parse_from_bytes(&payload()).unwrap_or_default();
            // Told in the shape of a playlist's news, its first field is an address.
            let revision = if info.new_revision().starts_with(b"spotify:") {
                PlaylistModificationInfo::parse_from_bytes(&payload()).unwrap_or_default().new_revision().to_vec()
            } else {
                info.new_revision().to_vec()
            };
            Some(Change::Library(revision))
        }
        // Of its sets only this one has the liked songs. Artists and podcasts that are followed aren't shown here.
        ["collection", "collection", ..] => {
            let read = hearts(&payload());
            // Albums are in it too.
            if read.as_ref().is_some_and(Vec::is_empty) { None } else { Some(Change::Likes(read)) }
        }
        // Each change is told of twice, once with `json` at the end. Who it is about is looked up.
        ["collection", "artistban", ..] => Some(Change::Blocked),
        _ => None,
    }
}

/// The songs in an update of the collection and whether each is in it now, or nothing when it has another shape.
fn hearts(update: &[u8]) -> Option<Vec<(String, bool)>> {
    let update: Value = serde_json::from_slice(update).ok()?;
    let mut songs = Vec::new();
    for item in update["items"].as_array()? {
        let (kind, id) = (item["type"].as_str(), item["identifier"].as_str());
        let uri = match (item["uri"].as_str(), kind, id) {
            (Some(uri), ..) => uri.to_string(),
            (None, Some(kind), Some(id)) => format!("spotify:{}:{id}", kind.to_ascii_lowercase()),
            _ => return None,
        };
        if uri.starts_with("spotify:track:") {
            songs.push((uri, !item["removed"].as_bool().unwrap_or(false)));
        }
    }
    Some(songs)
}

/// Adds `change` to those that wait. Of two about the same thing the later one counts.
fn gather(due: &mut Vec<Change>, change: Change) {
    match (&change, due.iter_mut().find(|d| same(d, &change))) {
        (Change::Likes(more), Some(Change::Likes(had))) => match (had.as_mut(), more) {
            (Some(had), Some(more)) => had.extend(more.iter().cloned()),
            _ => *had = None,
        },
        (_, Some(old)) => *old = change,
        (_, None) => due.push(change),
    }
}

fn same(a: &Change, b: &Change) -> bool {
    match (a, b) {
        (Change::List { id, .. }, Change::List { id: other, .. }) => id == other,
        _ => std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

/// The kind of a message that isn't read, without anything that may be a name.
fn kind(uri: &str) -> String {
    let (scheme, rest) = uri.split_once(':').unwrap_or(("", uri));
    let first = rest.trim_start_matches('/').split(['/', ':']).next().unwrap_or_default();
    let plain = first.len() < 24 && first.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
    format!("{scheme}:{}", if plain { first } else { "…" })
}

/// Listens for as long as there is an account.
pub async fn stay(shared: Arc<Shared>) {
    let (mut misses, mut ever) = (0u64, false);
    loop {
        let session = loop {
            // Listening before looking, so one that comes up in between isn't slept through.
            let up = shared.up.notified();
            tokio::pin!(up);
            up.as_mut().enable();
            if let Some(session) = shared.session().filter(|s| !s.is_invalid()) {
                break session;
            }
            up.await;
        };
        let mut live = false;
        let ended = hear(&shared, &session, ever, &mut live).await;
        ahead::listening(&shared, false);
        ever |= live;
        misses = if live { 1 } else { misses + 1 };
        log::warn!("news from Spotify: {ended}");
        tokio::time::sleep(Duration::from_secs((misses * 2).min(60))).await;
    }
}

/// Listens until the line breaks, and answers why it did. `again` when there was one before, since which something may
/// have been missed.
async fn hear(shared: &Shared, session: &Session, again: bool, live: &mut bool) -> Fail {
    let (mut heard, mut talk) = match crate::net::dealer(session).await {
        Ok(line) => line,
        Err(e) => return e,
    };
    let mut ping = tokio::time::interval_at(Instant::now() + PING, PING);
    let (mut answered, mut pinged) = (true, now_ms());
    let (mut due, mut since): (Vec<Change>, Option<Instant>) = (Vec::new(), None);
    let mut quiet = Instant::now();
    loop {
        tokio::select! {
            _ = ping.tick() => {
                // The computer slept, and the line didn't survive that.
                let slept = now_ms().saturating_sub(pinged) > 2 * PING.as_millis() as u64;
                if slept || !std::mem::replace(&mut answered, false) {
                    return "the line went quiet".into();
                }
                pinged = now_ms();
                if talk.ping().await.is_err() {
                    return "the line broke".into();
                }
            }
            () = tokio::time::sleep_until(quiet), if since.is_some() => {
                since = None;
                due.drain(..).for_each(|change| pass_on(shared, change));
            }
            said = heard.next() => {
                answered = true;
                let text = match said {
                    Some(Ok(Frame::Text(text))) => text,
                    Some(Ok(Frame::Ping(body))) => match talk.pong(&body).await {
                        Ok(()) => continue,
                        Err(_) => return "the line broke".into(),
                    },
                    None => return "Spotify closed the line".into(),
                    Some(Ok(Frame::Other)) => continue,
                    Some(Err(_)) => return "the line broke".into(),
                };
                let Ok(said) = serde_json::from_str::<Said>(&text) else {
                    log::info!("news: unreadable");
                    continue;
                };
                if said.uri.starts_with("hm://pusher/v1/connections/") {
                    log::info!("news: listening");
                    *live = true;
                    ahead::listening(shared, true);
                    if again {
                        pass_on(shared, Change::Missed { open: String::new() });
                    }
                    continue;
                }
                let Some(change) = meant(&said) else {
                    log::info!("news: {} passed over", kind(&said.uri));
                    continue;
                };
                log::info!("news: {}", change.word());
                gather(&mut due, change);
                let began = *since.get_or_insert_with(Instant::now);
                quiet = (Instant::now() + SETTLES).min(began + WAITS);
            }
        }
    }
}

impl Change {
    /// What the log calls it.
    fn word(&self) -> String {
        match self {
            Change::Library(_) => "the library".into(),
            Change::List { .. } => "a playlist".into(),
            Change::Likes(None) => "liked songs, in a shape that isn't known".into(),
            Change::Likes(Some(songs)) => format!("{} liked songs", songs.len()),
            Change::Blocked => "the blocked artists".into(),
            Change::Account => "the account's settings".into(),
            Change::Missed { .. } => "a look for what was missed".into(),
        }
    }
}

/// Has `change` taken in once the changes asked for before are done.
pub fn pass_on(shared: &Shared, change: Change) {
    if let Some(work) = lock(&shared.work).as_ref() {
        let _ = work.changes.send(Ask::Changed(change));
    }
}

/// Brings the window up to date with `change`. With something asked for here meanwhile it waits until that is done too.
pub fn take_in(shared: &Shared, change: Change) {
    if shared.known.busy() {
        return pass_on(shared, change);
    }
    // None of it is read here: nobody waits for it, so it passes the budget, and many changes come to a few reads.
    match change {
        Change::Library(revision) if !revision.is_empty() && *lock(&shared.known.root) == revision => log::info!("news: the library is as known"),
        Change::Library(_) => ahead::look_soon(shared, ahead::LIBRARY),
        Change::List { id, revision } => {
            if as_known(shared, &id, &revision) {
                return log::info!("news: the playlist is as known");
            }
            if let Some(own) = lock(&shared.own).get_mut(&id) {
                own.revision = revision;
            }
            ahead::list_changed(shared, &id);
            // Its name and its picture are said in the list of playlists.
            if lock(&shared.known.listed).contains(&id) {
                ahead::look_soon(shared, ahead::LIBRARY);
            }
        }
        Change::Likes(songs) => {
            let ours = songs.is_some_and(|songs| {
                let hearts = lock(&shared.known.hearts);
                songs.iter().all(|(uri, on)| hearts.get(uri) == Some(on))
            });
            if ours {
                return log::info!("news: the liked songs are as known");
            }
            ahead::look_soon(shared, ahead::LIKED);
        }
        Change::Blocked => ahead::look_soon(shared, ahead::BLOCKED),
        Change::Account => ahead::look_soon(shared, ahead::SETTINGS),
        Change::Missed { open } => {
            {
                let mut looked = lock(&shared.known.looked);
                if now_ms() < *looked + LOOK_AGAIN {
                    return;
                }
                *looked = now_ms();
            }
            for what in [ahead::LIBRARY, ahead::LIKES, ahead::ME, ahead::BLOCKED] {
                ahead::look_soon(shared, what);
            }
            if library::playlist_id(&open).is_ok() {
                ahead::look_soon(shared, &format!("{}{open}", ahead::LOOK));
            }
        }
    }
}

/// Whether playlist `id` was last read or left at `revision`.
fn as_known(shared: &Shared, id: &str, revision: &[u8]) -> bool {
    if revision.is_empty() {
        return false;
    }
    let read = lock(&shared.rows).get(id).map(|r| r.revision == revision);
    read.unwrap_or_else(|| !cache::in_doubt(id) && cache::rows(id).is_some_and(|r| r.revision == revision))
}

/// Reads `what` news said changed: a playlist by its address, or one of the names in `ahead`. Answers whether that is known now; when
/// something was changed here meanwhile it isn't, and is read again later.
pub async fn read(shared: &Shared, session: &Session, what: &str) -> Result<bool, Fail> {
    if let Some(id) = what.strip_prefix(ahead::LOOK) {
        look_at_list(shared, session, id).await;
        return Ok(true);
    }
    match what {
        ahead::LIBRARY => look_at_library(shared, session).await,
        ahead::LIKES => {
            let had = lock(&shared.known.likes).clone();
            if library::likes_mark(session).await? != had || had.is_empty() {
                ahead::look_soon(shared, ahead::LIKED);
            }
            Ok(true)
        }
        ahead::SETTINGS => {
            tokio::join!(quality::show(shared), tuning::show(shared));
            Ok(true)
        }
        ahead::BLOCKED => blocked::read(shared, session).await,
        ahead::ME => {
            sync::send_me(session.clone()).await;
            Ok(true)
        }
        id => {
            let read = sync::read_shown(shared, session, id).await?;
            if read && id != ahead::LIKED {
                holders::tell_of(shared, id);
            }
            Ok(read)
        }
    }
}

/// Reads the list of playlists and has the window show what is new. Answers whether it is known now.
pub async fn look_at_library(shared: &Shared, session: &Session) -> Result<bool, Fail> {
    let then = ahead::now_is(shared, ahead::LIBRARY);
    let root = library::root(session).await?;
    Ok(take_library(shared, root, then))
}

/// Takes in the list of playlists, read since `then`, unless something was asked for here meanwhile: that shows already and isn't in it.
fn take_library(shared: &Shared, root: library::Root, then: u64) -> bool {
    if shared.known.busy() || !ahead::as_it_was(shared, ahead::LIBRARY, then) {
        return false;
    }
    let had = lock(&shared.own).clone();
    let moved = |(id, now): &(&String, &library::Standing)| {
        let before = had.get(*id).map(|s| s.revision.clone()).or_else(|| lock(&shared.rows).get(*id).map(|r| r.revision.clone()));
        !now.revision.is_empty() && before.is_some_and(|b| b != now.revision) && !as_known(shared, id, &now.revision)
    };
    let stale: Vec<String> = root.own.iter().filter(moved).map(|(id, _)| id.clone()).collect();
    let new = sync::take_root(shared, root, false);
    log::info!("news: the library was read, {}, {} playlists changed", if new { "it is new" } else { "it is the same" }, stale.len());
    stale.iter().for_each(|id| ahead::list_changed(shared, id));
    true
}

/// Reads playlist `id`, which was opened again, afresh, and says how it stands to the song that was last asked about.
async fn read_again(shared: &Shared, session: &Session, id: &str) {
    sync::send_list(shared, session, id).await;
    holders::tell_of(shared, id);
}

/// Looks whether playlist `id`, which shows, is another one now. Spotify needn't tell of one that isn't in the library.
pub async fn look_at_list(shared: &Shared, session: &Session, id: &str) {
    let Ok(list) = library::playlist_id(id) else { return };
    // It is known to have changed, or not to have.
    if cache::in_doubt(id) {
        return read_again(shared, session, id).await;
    }
    if cache::list_read(id).is_some_and(|at| ahead::told_of(shared, id, at)) {
        return;
    }
    let Some(had) = lock(&shared.rows).get(id).map(|r| r.revision.clone()) else { return };
    {
        let mut lists = lock(&shared.known.lists);
        if lists.get(id).is_some_and(|at| now_ms() < at + LOOK_AGAIN) {
            return;
        }
        lists.insert(id.into(), now_ms());
    }
    if library::revision(session, &list).await.is_ok_and(|now| now != had) {
        read_again(shared, session, id).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use librespot_core::cache::Cache;
    use serde_json::json;

    const LIST: &str = "spotify:playlist:37i9dQZF1E8NOzUOZDpgOW";

    fn said(uri: &str, payload: Value) -> Option<Change> {
        meant(&serde_json::from_value(json!({ "type": "message", "uri": uri, "headers": {}, "payloads": [payload] })).unwrap())
    }

    fn packed(message: &impl protobuf::Message) -> Value {
        base64::engine::general_purpose::STANDARD.encode(message.write_to_bytes().unwrap()).into()
    }

    fn list_news(uri: &str, revision: u8) -> PlaylistModificationInfo {
        let mut info = PlaylistModificationInfo::new();
        info.set_uri(uri.as_bytes().to_vec());
        info.set_new_revision(vec![revision]);
        info
    }

    #[test]
    fn a_playlist_and_the_list_of_them_are_known_by_their_address() {
        let changed = |revision: &[u8]| Some(Change::List { id: LIST.into(), revision: revision.to_vec() });
        let at = "hm://playlist/v2/playlist/37i9dQZF1E8NOzUOZDpgOW";
        assert_eq!(said(at, packed(&list_news(LIST, 7))), changed(&[7]));
        // Without a payload that can be read, the address says which.
        assert_eq!(said(at, json!("bm90IGEgbWVzc2FnZQ==")), changed(&[]));
        assert_eq!(said(at, json!({ "odd": 1 })), changed(&[]));
        assert_eq!(said("hm://playlist/v2/playlist/odd", json!("")), None);
        let mut root = RootlistModificationInfo::new();
        root.set_new_revision(vec![9]);
        let at = "hm://playlist/v2/user/some.one/rootlist";
        assert_eq!(said(at, packed(&root)), Some(Change::Library(vec![9])));
        assert_eq!(said(at, packed(&list_news("spotify:user:some.one:rootlist", 8))), Some(Change::Library(vec![8])));
        assert_eq!(said(at, json!("")), Some(Change::Library(Vec::new())));
        let empty = serde_json::from_value(json!({ "uri": at })).unwrap();
        assert_eq!(meant(&empty), Some(Change::Library(Vec::new())));
    }

    #[test]
    fn songs_liked_elsewhere_are_read_and_an_unknown_shape_has_them_looked_up() {
        let at = "hm://collection/collection/some.one/json";
        let update = json!({ "items": [
            { "type": "track", "identifier": "a", "removed": false, "addedAt": 5 }, { "type": "TRACK", "identifier": "b", "removed": true },
            { "uri": "spotify:track:c" }, { "type": "album", "identifier": "d" },
        ]});
        let songs = Some(Change::Likes(Some(vec![("spotify:track:a".into(), true), ("spotify:track:b".into(), false), ("spotify:track:c".into(), true)])));
        assert_eq!(said(at, json!(update.to_string())), songs);
        assert_eq!(said(at, update), songs);
        // Only an album: nothing here shows it.
        assert_eq!(said(at, json!({ "items": [{ "type": "album", "identifier": "d" }] })), None);
        for odd in [json!({ "items": [{ "what": 1 }] }), json!({ "songs": [] }), json!("AAEC"), json!([])] {
            assert_eq!(said(at, odd), Some(Change::Likes(None)));
        }
        assert_eq!(said("hm://collection/artistban/some.one/json", json!("AAEC")), Some(Change::Blocked));
        assert_eq!(said("hm://collection/artist/some.one/json", json!({ "items": [] })), None);
    }

    #[test]
    fn packed_news_is_unpacked_and_the_rest_is_passed_over_without_a_name_in_the_log() {
        use std::io::Write;
        let mut zip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        zip.write_all(&list_news(LIST, 3).write_to_bytes().unwrap()).unwrap();
        let zipped = base64::engine::general_purpose::STANDARD.encode(zip.finish().unwrap());
        let news: Said =
            serde_json::from_value(json!({ "uri": "hm://playlist/v2/playlist/x", "headers": { "Transfer-Encoding": "gzip" }, "payloads": [zipped] })).unwrap();
        assert_eq!(meant(&news), Some(Change::List { id: LIST.into(), revision: vec![3] }));
        assert_eq!(said("spotify:user:attributes:mutated", json!("")), Some(Change::Account));
        assert_eq!(said("hm://connect-state/v1/cluster", json!("")), None);
        assert_eq!(
            ["hm://connect-state/v1/cluster", "hm://Some.One/x", "spotify:user:some.one", "odd"].map(kind),
            ["hm:connect-state", "hm:…", "spotify:user", ":odd"]
        );
    }

    #[test]
    fn several_pieces_about_one_thing_are_one() {
        let mut due = Vec::new();
        let list = |id: &str, r: u8| Change::List { id: id.into(), revision: vec![r] };
        for change in [list("a", 1), Change::Library(vec![1]), list("b", 1), list("a", 2), Change::Library(vec![2])] {
            gather(&mut due, change);
        }
        assert_eq!(due, [list("a", 2), Change::Library(vec![2]), list("b", 1)]);
        let mut twice = Vec::new();
        for at in ["hm://collection/artistban/some.one/json", "hm://collection/artistban/some.one"] {
            gather(&mut twice, said(at, json!("")).unwrap());
        }
        assert_eq!(twice, [Change::Blocked]);
        let songs = |id: &str| Change::Likes(Some(vec![(id.into(), true)]));
        let mut due = vec![songs("a")];
        gather(&mut due, songs("b"));
        assert_eq!(due, [Change::Likes(Some(vec![("a".into(), true), ("b".into(), true)]))]);
        gather(&mut due, Change::Likes(None));
        gather(&mut due, songs("c"));
        assert_eq!(due, [Change::Likes(None)]);
    }

    /// Without a connection, so anything that asked Spotify would fail and be seen in what is known.
    #[tokio::test]
    async fn what_was_changed_here_is_no_news_and_news_waits_for_what_was_asked_here() {
        let shared = shared();
        *lock(&shared.known.root) = vec![1];
        lock(&shared.rows).insert(LIST.into(), library::Rows { revision: vec![2], name: String::new(), uris: Default::default() });
        lock(&shared.known.hearts).insert("spotify:track:a".into(), true);
        let ours = [Change::Library(vec![1]), Change::List { id: LIST.into(), revision: vec![2] }, Change::Likes(Some(vec![("spotify:track:a".into(), true)]))];
        for change in ours.clone() {
            take_in(&shared, change);
        }
        assert!(ahead::waiting(&shared).is_empty(), "it would ask Spotify");
        let (changes, mut queued) = tokio::sync::mpsc::unbounded_channel();
        *lock(&shared.work) = Some(crate::Work { tasks: tokio::task::JoinSet::new(), changes });
        shared.known.asked.store(1, SeqCst);
        take_in(&shared, ours[0].clone());
        assert_eq!(queued.try_recv().unwrap(), Ask::Changed(ours[0].clone()));
    }

    fn list(n: usize) -> String {
        format!("spotify:playlist:{n:022}")
    }

    fn shared() -> Arc<Shared> {
        Arc::new(Shared::new(Cache::new(None::<&str>, None, None, None).unwrap(), 50))
    }

    /// The list of playlists as Spotify might have it: `own` of them at revision `at`.
    fn root(own: usize, at: u8) -> library::Root {
        let playlists = (0..own).map(|n| crate::protocol::Playlist { id: list(n), name: format!("Old {n}"), mine: true, ..Default::default() }).collect();
        let standing = |n| (list(n), library::Standing { revision: vec![at], length: 1 });
        library::Root { revision: vec![at], rows: Vec::new(), playlists, own: (0..own).map(standing).collect(), public: Default::default() }
    }

    #[tokio::test]
    async fn a_playlist_that_changed_elsewhere_is_in_doubt_and_read_at_once_only_where_it_shows() {
        let shared = shared();
        for n in 0..4 {
            cache::save_list(&list(n), "", &[], &[]);
        }
        ahead::wish(&shared, Vec::new(), true, true, list(0), vec![list(1)]);
        for n in 0..3 {
            take_in(&shared, Change::List { id: list(n), revision: vec![9] });
        }
        assert_eq!(ahead::waiting(&shared), [list(0), list(1)]);
        // All three are in doubt: opened, they are asked about. The one nothing was said of isn't.
        assert_eq!([0, 1, 2, 3].map(|n| cache::in_doubt(&list(n))), [true, true, true, false]);
        assert_eq!([2, 3].map(|n| ahead::is_fresh(&shared, &list(n), cache::list_read(&list(n)))), [false, true]);
        // Its name is in the list of playlists, where it is in the library.
        lock(&shared.known.listed).insert(list(2));
        take_in(&shared, Change::List { id: list(2), revision: vec![10] });
        assert_eq!(ahead::waiting(&shared)[2..], [ahead::LIBRARY]);
        take_in(&shared, Change::Likes(None));
        take_in(&shared, Change::Account);
        assert_eq!(ahead::waiting(&shared)[3..], [ahead::LIKED, ahead::SETTINGS]);
        ahead::forget(&shared);
        ahead::wish(&shared, Vec::new(), true, true, "home".into(), Vec::new());
        // Two hundred playlists at once: the list of them is read, and none of these.
        (0..200).for_each(|n| lock(&shared.known.listed).extend([list(n)]));
        (0..200).for_each(|n| take_in(&shared, Change::List { id: list(n), revision: vec![11] }));
        assert_eq!(ahead::waiting(&shared), [ahead::LIBRARY]);
    }

    #[tokio::test]
    async fn the_list_of_playlists_read_before_a_change_made_here_is_dropped() {
        let shared = shared();
        let deleted = Ask::DeletePlaylist { id: list(1) };
        assert!(take_library(&shared, root(3, 1), ahead::now_is(&shared, ahead::LIBRARY)));
        let names = || cache::playlists().unwrap().len();
        assert_eq!(names(), 3);
        // It was read, then the playlist was deleted here, and only then the answer came.
        let then = ahead::now_is(&shared, ahead::LIBRARY);
        crate::open_work(&shared);
        crate::requests::answer(&shared, deleted);
        assert!(!take_library(&shared, root(4, 2), then));
        // Also once that is done, as the answer is from before.
        shared.known.asked.store(0, SeqCst);
        ahead::change_ends(&shared, &list(1));
        assert!(!take_library(&shared, root(4, 2), then));
        assert_eq!((names(), lock(&shared.known.root).clone()), (3, vec![1]));
        assert!(take_library(&shared, root(2, 3), ahead::now_is(&shared, ahead::LIBRARY)));
        assert_eq!(names(), 2);
    }

    #[tokio::test]
    async fn the_library_says_which_playlists_changed_and_what_was_changed_here_is_none_of_them() {
        let shared = shared();
        (0..3).for_each(|n| cache::save_list(&list(n), "", &[], &[]));
        assert!(take_library(&shared, root(3, 1), 0));
        // This one was left at the new revision by a change made here.
        lock(&shared.rows).insert(list(0), library::Rows { revision: vec![2], name: String::new(), uris: Default::default() });
        assert!(take_library(&shared, root(3, 2), 0));
        assert_eq!([0, 1, 2].map(|n| cache::in_doubt(&list(n))), [false, true, true]);
    }
}

/// Listens to a real account, and only by hand: `SANGUINE_LOGIN` is the engine's folder, which is read and never written, and
/// `SANGUINE_LISTEN` says for how many seconds. Prints kinds and counts, never whose or which.
#[cfg(test)]
mod on_the_account {
    use super::*;

    #[tokio::test]
    #[ignore = "needs a real login"]
    async fn listen() {
        let Some(folder) = std::env::var_os("SANGUINE_LOGIN") else { return println!("SANGUINE_LOGIN must name the engine's folder") };
        let login = std::fs::read(std::path::Path::new(&folder).join("credentials.json"));
        let Some(login) = login.ok().and_then(|l| serde_json::from_slice(&l).ok()) else { return println!("no login there") };
        let session = Session::new(librespot_core::SessionConfig::default(), None);
        if library::in_time(session.connect(login, false)).await.is_err() {
            return println!("couldn't connect");
        }
        let (mut heard, _talk) = match crate::net::dealer(&session).await {
            Ok(line) => line,
            Err(e) => return println!("{e}"),
        };
        let seconds = std::env::var("SANGUINE_LISTEN").ok().and_then(|s| s.parse().ok()).unwrap_or(15);
        let (end, began) = (Instant::now() + Duration::from_secs(seconds), Instant::now());
        while let Ok(Some(Ok(message))) = tokio::time::timeout_at(end, heard.next()).await {
            let Frame::Text(text) = message else { continue };
            let Ok(said) = serde_json::from_str::<Said>(&text) else { continue };
            let what = if said.uri.starts_with("hm://pusher/v1/connections/") {
                "listening".into()
            } else {
                meant(&said).map_or_else(|| format!("{} passed over", kind(&said.uri)), |c| c.word())
            };
            println!("{:4} s  {what}", began.elapsed().as_secs());
        }
        session.shutdown();
        println!("done");
    }
}
