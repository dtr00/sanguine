//! What each request from the window does. Slow work is handed to a task of its own, so the next
//! request never waits on it.

use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use librespot_core::Session;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::playback::{self, begin, carry_on, stopped};
use crate::protocol::{Ask, Part, Settled, Status, Tell};
use crate::sync::{self, change, like, send_playlists};
use crate::{
    Shared, ahead, blocked, cache, cover, failed, find, holders, library, lock, lyrics, many, news, now_ms, others, own_cover, queue, save_volume, settings,
    tell,
};

pub const UNREACHED: (&str, &str) = ("No connection", "Check your internet");

fn unreached() -> String {
    format!("{}. {}.", UNREACHED.0, UNREACHED.1)
}

/// Carries out one request. What has to happen in the order it was asked for is put in order here,
/// before anything waits.
pub fn answer(shared: &Arc<Shared>, ask: Ask) {
    if !others::takes(shared, &ask) {
        answer_here(shared, ask);
    }
}

/// The same with the music on this computer.
pub fn answer_here(shared: &Arc<Shared>, ask: Ask) {
    if shared.session().is_some_and(|s| s.is_invalid()) {
        shared.poke.notify_one();
    }
    match ask {
        Ask::Cover { key, url, download } => shared.spawn(cover::fetch(shared.clone(), key, url, download)),
        Ask::Load { id } => shared.spawn(sync::load(shared.clone(), id)),
        Ask::Maker { id } => shared.spawn(sync::send_maker(shared.clone(), id)),
        Ask::Face { id } => shared.spawn(sync::send_face(shared.clone(), id)),
        Ask::Listeners { id } => shared.spawn(sync::send_listeners(shared.clone(), id)),
        Ask::Lyrics { uri } => shared.spawn(lyrics::send(shared.clone(), uri)),
        Ask::Person { id } => shared.spawn(sync::send_person(shared.clone(), id)),
        Ask::Radio { of } => shared.spawn(sync::radio(shared.clone(), of)),
        Ask::Guess { id } => shared.spawn(ahead::guess(shared.clone(), id)),
        Ask::Holders { uri } => shared.spawn(holders::answer(shared.clone(), holders::Wanted::one(&uri))),
        Ask::HoldersOf { uris, asked } => shared.spawn(holders::answer(shared.clone(), holders::Wanted::many(&uris, asked))),
        Ask::QueueAll { uris, asked } => many::queue(shared, uris, asked),
        Ask::Warm { ids, seen, front, open, held } => ahead::wish(shared, ids, seen, front, open, held),
        // Taken here, so that the newest words win whichever task runs first.
        Ask::Search { q, part: Part::Songs } => shared.spawn(sync::search(shared.clone(), q, shared.searches.songs.take())),
        Ask::Search { q, part: Part::Rest } => shared.spawn(find::find(shared.clone(), q, shared.searches.rest.take())),
        Ask::SearchMore { q, part: Part::Songs } => shared.spawn(sync::search_more(shared.clone(), q)),
        Ask::SearchMore { q, part: Part::Rest } => shared.spawn(find::more(shared.clone(), q)),
        Ask::NameBlocked => shared.spawn(blocked::name(shared.clone())),
        Ask::WarmSearch => shared.spawn(find::warm(shared.clone())),
        Ask::RemoveFromQueue { n, uri, uid, asked } => queue::remove(shared, &[(n, uri, uid)], asked),
        Ask::RemoveAllFromQueue { songs, asked } => queue::remove(shared, &songs, asked),
        Ask::PutBack { removed, asked } => queue::put_back(shared, &[removed], asked),
        Ask::PutAllBack { removed, asked } => queue::put_back(shared, &removed, asked),
        Ask::MoveInQueue { n, uri, uid, to, asked } => queue::reorder(shared, n as usize, &uri, &uid, to as usize, asked),
        Ask::PlayFromQueue { n, uri, uid, asked } => queue::play(shared, n as usize, &uri, &uid, asked),
        Ask::Play { .. } => {
            let Some((plan, song)) = plan(shared, &ask) else { return };
            let number = shared.next_play(false);
            playback::intend(shared, &plan, &song);
            show_loading(shared);
            let owner = shared;
            let shared = shared.clone();
            owner.spawn(async move {
                match shared.session_soon().await {
                    Some(session) => begin(&shared, &session, number, plan).await,
                    None => stopped(&shared, number, &unreached()),
                }
            });
        }
        Ask::AddTo { .. }
        | Ask::RemoveFrom { .. }
        | Ask::Put { .. }
        | Ask::InsertIn { .. }
        | Ask::MoveIn { .. }
        | Ask::Rename { .. }
        | Ask::SetCover { .. }
        | Ask::RemoveCover { .. }
        | Ask::MovePlaylist { .. }
        | Ask::NewPlaylist { .. }
        | Ask::Keep { .. }
        | Ask::DeletePlaylist { .. }
        | Ask::BringBack { .. }
        | Ask::Like { .. }
        | Ask::PutAll { .. }
        | Ask::RemoveRows { .. }
        | Ask::LikeAll { .. }
        | Ask::Restore { .. }
        | Ask::Block { .. } => {
            if let Some(work) = lock(&shared.work).as_ref() {
                shared.known.asked.fetch_add(1, SeqCst);
                if let Some(id) = subject(&ask) {
                    ahead::change_begins(shared, id);
                }
                let _ = work.changes.send(ask);
            } else if let Ask::NewPlaylist { name } = ask {
                tell(Tell::NotCreated { name, why: unreached() });
            }
        }
        Ask::CatchUp { open } => {
            crate::update::came_back();
            news::pass_on(shared, news::Change::Missed { open });
        }
        Ask::LookAt { id } => {
            let owner = shared;
            let shared = shared.clone();
            owner.spawn(async move {
                if let Some(session) = shared.session().filter(|s| !s.is_invalid()) {
                    news::look_at_list(&shared, &session, &id).await;
                }
            });
        }
        ask => control(shared, ask),
    }
}

/// How to ask for what `play` names, and the song that is first then.
pub fn plan(shared: &Shared, ask: &Ask) -> Option<(serde_json::Value, String)> {
    let Ask::Play { context, uri, uris, at, copy, found_by } = ask else { return None };
    let uris = if found_by.is_empty() { uris.clone() } else { shared.searches.with_the_rest(found_by, uris.clone()) };
    let (uris, at) = without_blocked(shared, uris, *at);
    // The first copy is where Spotify starts by itself.
    let row = if *copy > 0 { known_row(shared, context, uri, *copy) } else { None };
    let song = uris.get(at as usize).unwrap_or(uri).clone();
    Some((playback::play(context, uri, row, uris, at), song))
}

/// The songs that the player doesn't pass over, and where the one at `at` is among them. That one stays in any case. With others
/// left in, the player may count to another song.
fn without_blocked(shared: &Shared, uris: Vec<String>, at: u32) -> (Vec<String>, u32) {
    let blocked = shared.blocked.ids();
    if blocked.is_empty() {
        return (uris, at);
    }
    let songs = lock(&shared.songs);
    let plays = |uri: &str| !songs.get(uri).is_some_and(|s| blocked.contains(&s.song().artist_uri));
    let (mut kept, mut place) = (Vec::new(), at);
    for (i, uri) in uris.into_iter().enumerate() {
        if i == at as usize {
            place = kept.len() as u32;
        } else if !plays(&uri) {
            continue;
        }
        kept.push(uri);
    }
    (kept, place)
}

fn show_loading(shared: &Shared) {
    shared.change(|p| (p.status, p.error) = (Status::Loading, String::new()));
}

/// Which row of `list`, counted over everything in it, is the `copy`-th to hold `uri`.
fn known_row(shared: &Shared, list: &str, uri: &str, copy: u32) -> Option<usize> {
    lock(&shared.rows).get(list)?.uris.row_of(uri, copy)
}

/// The page that a change asked for here is of.
fn subject(ask: &Ask) -> Option<&str> {
    match ask {
        Ask::Like { .. } | Ask::LikeAll { .. } => Some("liked"),
        Ask::AddTo { id, .. }
        | Ask::RemoveFrom { id, .. }
        | Ask::Put { id, .. }
        | Ask::InsertIn { id, .. }
        | Ask::MoveIn { id, .. }
        | Ask::Rename { id, .. }
        | Ask::SetCover { id, .. }
        | Ask::RemoveCover { id }
        | Ask::Keep { id, .. }
        | Ask::DeletePlaylist { id }
        | Ask::BringBack { id, .. }
        | Ask::PutAll { id, .. }
        | Ask::RemoveRows { id, .. }
        | Ask::Restore { id, .. } => Some(id),
        Ask::MovePlaylist { .. } | Ask::NewPlaylist { .. } => Some(ahead::LIBRARY),
        Ask::Block { .. } => Some(ahead::BLOCKED),
        _ => None,
    }
}

/// How long it may take until what follows a change is asked for: once a playlist is made, the window puts the song in it, and
/// once an artist is blocked, it asks for the next song.
const FOLLOWS_WITHIN: Duration = Duration::from_secs(1);

/// Returns once every change to the account that was asked for is made, or couldn't be, and what follows had time to start.
pub async fn changes_made(shared: &Shared) {
    const STEP: Duration = Duration::from_millis(50);
    // The last one may have been made just now.
    let mut quiet = Duration::ZERO;
    loop {
        // The settings that Spotify keeps don't wait their turn among the other changes.
        if shared.known.busy() || shared.tuning.busy() || shared.quality.try_lock().is_err() {
            quiet = Duration::ZERO;
        } else if quiet >= FOLLOWS_WITHIN {
            return;
        } else {
            // More may be asked for meanwhile.
            quiet += STEP;
        }
        tokio::time::sleep(STEP).await;
    }
}

/// Makes changes to the account as they are asked for, each once the one before is done.
pub async fn make_changes(shared: Arc<Shared>, mut asked: UnboundedReceiver<Ask>) {
    while let Some(ask) = asked.recv().await {
        let session = shared.session_soon().await;
        if let Ask::Changed(change) = ask {
            // Without a connection there is a look for what was missed once there is one.
            if session.is_some() {
                news::take_in(&shared, change);
            }
            continue;
        }
        let id = subject(&ask).map(String::from);
        match session {
            Some(session) => make_change(&shared, &session, ask).await,
            None => refuse(&shared, ask).await,
        }
        if let Some(id) = id {
            ahead::change_ends(&shared, &id);
        }
        shared.known.asked.fetch_sub(1, SeqCst);
    }
}

async fn make_change(shared: &Shared, session: &Session, ask: Ask) {
    if of_many(&ask) {
        return many::change(shared, session, ask).await;
    }
    let of = ask.clone();
    match ask {
        Ask::AddTo { id, uris } => drop(change(shared, session, &id, library::Edit::Add(uris), "Couldn’t add the song", of).await),
        Ask::RemoveFrom { id, uri, copy, asked } => {
            let done = change(shared, session, &id, library::Edit::Remove { uri, copy }, "Couldn’t remove the song", of).await;
            note_taken(shared, Taken::Song(asked), done);
        }
        Ask::Put { id, uri, on } => {
            let sorry = if on { "Couldn’t add the song" } else { "Couldn’t remove the song" };
            change(shared, session, &id, library::Edit::Put { uri, on }, sorry, of).await;
        }
        // Added again it would be there twice.
        Ask::InsertIn { id, removed, .. } if lock(&shared.stayed).contains(&Taken::Song(removed)) => drop(sync::show_again(shared, &id).await),
        Ask::InsertIn { id, uri, before, before_copy, .. } => {
            change(shared, session, &id, library::Edit::Insert { uri, before, before_copy }, "Couldn’t put the song back", of).await;
        }
        Ask::MoveIn { id, uri, copy, before, before_copy } => {
            change(shared, session, &id, library::Edit::Move { uri, copy, before, before_copy }, "Couldn’t move the song", of).await;
        }
        Ask::Rename { id, name } => {
            let done = change(shared, session, &id, library::Edit::Rename(name.trim().into()), "Couldn’t rename the playlist", of).await;
            tell(Tell::Settled { id, what: Settled::Name });
            show_playlists(shared, session, done).await;
        }
        Ask::SetCover { id, made } => {
            let done = own_cover::set(shared, session, &id, &made, of).await;
            if done {
                tell(Tell::CoverTaken { id: id.clone(), made: made.clone() });
            }
            tell(Tell::Settled { id, what: Settled::Cover });
            if show_playlists(shared, session, done).await && done {
                own_cover::forget(&made);
            }
        }
        Ask::RemoveCover { id } => {
            let done = change(shared, session, &id, library::Edit::Cover(None), "Couldn’t remove the cover", of).await;
            tell(Tell::Settled { id, what: Settled::Cover });
            show_playlists(shared, session, done).await;
        }
        Ask::MovePlaylist { id, before } => {
            let done = library::move_playlist(session, &id, &before).await;
            let moved = done.is_ok();
            if let Err(e) = done {
                failed("move", e, "Couldn’t move the playlist", of);
            }
            tell(Tell::Moved { id });
            show_playlists(shared, session, moved).await;
        }
        Ask::NewPlaylist { name } => {
            let public = lock(&shared.settings).publish;
            match library::create(session, name.trim(), public).await {
                Ok(id) => {
                    send_playlists(shared, session).await;
                    tell(Tell::Created { id });
                }
                Err(e) => {
                    log::error!("create: {e}");
                    tell(Tell::NotCreated { name, why: "Couldn’t create the playlist. Check your library, then try again.".into() });
                }
            }
        }
        Ask::Keep { id, on } => {
            let (done, sorry) = if on {
                (library::keep(session, &id, false).await, "Couldn’t add the playlist")
            } else {
                (library::delete(session, &id).await, "Couldn’t remove the playlist")
            };
            let kept = done.is_ok();
            if !on {
                note_taken(shared, Taken::Playlist(id.clone()), kept);
            }
            if let Err(e) = done {
                failed("library", e, sorry, of);
            }
            if !on {
                tell(Tell::Settled { id, what: Settled::Gone });
            }
            show_playlists(shared, session, kept).await;
        }
        Ask::DeletePlaylist { id } => {
            // Looked at first: once it is gone, nothing says whether it was on the profile.
            if let Some(public) = library::is_public(session, &id).await {
                note_public(shared, &id, public);
            }
            let done = library::delete(session, &id).await;
            let deleted = done.is_ok();
            note_taken(shared, Taken::Playlist(id.clone()), deleted);
            match done {
                Ok(()) => sync::drop_thing(shared, &id),
                Err(e) => failed("delete", e, "Couldn’t delete the playlist", of),
            }
            tell(Tell::Settled { id, what: Settled::Gone });
            show_playlists(shared, session, deleted).await;
        }
        Ask::BringBack { id, before } => {
            let done = bring_back(shared, session, &id, &before).await;
            let back = done.is_ok();
            if back {
                sync::bring_thing(shared, &id);
            }
            if let Err(e) = done {
                failed("bring back", e, "Couldn’t put the playlist back", of);
            }
            tell(Tell::Moved { id });
            show_playlists(shared, session, back).await;
        }
        Ask::Like { uri, on } => like(shared, session, uri, on).await,
        Ask::Block { id, on, at } => blocked::change(shared, session, id, on, at).await,
        _ => {}
    }
}

/// Whether it is about several songs, which says itself how it went.
fn of_many(ask: &Ask) -> bool {
    matches!(ask, Ask::PutAll { .. } | Ask::RemoveRows { .. } | Ask::LikeAll { .. } | Ask::Restore { .. })
}

/// Something the person took out and may want back: a song, by the window's number for that, or a playlist.
#[derive(Debug, PartialEq, Eq, Hash)]
pub enum Taken {
    Song(u64),
    Playlist(String),
}

fn note_taken(shared: &Shared, what: Taken, done: bool) {
    let mut stayed = lock(&shared.stayed);
    if done {
        stayed.remove(&what)
    } else {
        stayed.insert(what)
    };
}

/// It may have been made private since it was last looked at.
fn note_public(shared: &Shared, id: &str, public: bool) {
    let mut known = lock(&shared.public);
    if public {
        known.insert(id.into())
    } else {
        known.remove(id)
    };
}

/// Puts a playlist back in the library where it was. It counts once Spotify lists it again.
async fn bring_back(shared: &Shared, session: &Session, id: &str, before: &str) -> Result<(), library::Fail> {
    let listed = || async {
        let root = library::read(session, || library::root(session)).await?;
        Ok::<_, library::Fail>(root.playlists.iter().any(|p| p.id == id))
    };
    let stayed = lock(&shared.stayed).contains(&Taken::Playlist(id.into()));
    if stayed && listed().await? {
        return Ok(());
    }
    // Forgotten only once it is back, as this may be tried again.
    let public = lock(&shared.public).contains(id);
    library::keep(session, id, public).await?;
    // The one it was before may be gone, which leaves it first.
    if let Err(e) = library::move_playlist(session, id, before).await {
        log::warn!("where a playlist was: {e}");
    }
    if !listed().await? {
        return Err("Spotify took the request and the playlist stayed away".into());
    }
    lock(&shared.public).remove(id);
    Ok(())
}

/// Puts back what the window already shows as done, when Spotify can't be reached to do it.
async fn refuse(shared: &Shared, ask: Ask) {
    if of_many(&ask) {
        return many::refuse(shared, &ask).await;
    }
    let of = ask.clone();
    match &ask {
        Ask::RemoveFrom { asked, .. } => note_taken(shared, Taken::Song(*asked), false),
        Ask::Keep { id, on: false } | Ask::DeletePlaylist { id } => note_taken(shared, Taken::Playlist(id.clone()), false),
        _ => {}
    }
    match ask {
        Ask::Like { uri, on } => tell(Tell::Liked { uri, on: !on }),
        Ask::RemoveFrom { id, .. } | Ask::MoveIn { id, .. } | Ask::InsertIn { id, .. } => {
            sync::show_again(shared, &id).await;
        }
        Ask::Put { id, uri, .. } => {
            tell(Tell::Put { id: id.clone(), uri });
            sync::show_again(shared, &id).await;
        }
        Ask::MovePlaylist { id, .. } | Ask::BringBack { id, .. } => {
            tell(Tell::Moved { id });
            show_saved_playlists();
        }
        Ask::Rename { id, .. } => {
            tell(Tell::Settled { id, what: Settled::Name });
            show_saved_playlists();
        }
        Ask::SetCover { id, .. } | Ask::RemoveCover { id } => {
            tell(Tell::Settled { id, what: Settled::Cover });
            show_saved_playlists();
        }
        Ask::Keep { id, .. } | Ask::DeletePlaylist { id } => {
            tell(Tell::Settled { id, what: Settled::Gone });
            show_saved_playlists();
        }
        // The window says why itself.
        Ask::Block { id, on, .. } => return tell(Tell::BlockOver { id, on, done: false, offline: true }),
        // The window says why where the name is typed.
        Ask::NewPlaylist { name } => return tell(Tell::NotCreated { name, why: unreached() }),
        _ => {}
    }
    tell(Tell::Notice { why: UNREACHED.0, fix: UNREACHED.1, of: Some(of) });
}

/// Shows the playlists after a change. When they can't be read and it wasn't made, the saved ones take
/// back what the window already shows as done. Answers whether they could be read.
async fn show_playlists(shared: &Shared, session: &Session, changed: bool) -> bool {
    let read = send_playlists(shared, session).await;
    if !read && !changed {
        show_saved_playlists();
    }
    read
}

fn show_saved_playlists() {
    if let Some(list) = cache::playlists() {
        tell(Tell::Playlists { list });
    }
}

/// Carries out a request that only the player is needed for, asleep or awake.
fn control(shared: &Arc<Shared>, ask: Ask) {
    // The desktop's own controls can still ask for one.
    if matches!(ask, Ask::Volume { .. }) && settings::volume_fixed(shared) {
        return;
    }
    if let Ask::Pause = ask {
        // A song still being started gives way, and one already heard is stopped.
        shared.next_play(true);
        if let Some(nap) = lock(&shared.nap).as_mut() {
            nap.skips.clear();
        }
        if let Some(line) = lock(&shared.line).clone() {
            line.command("pause", json!({}));
        }
        return shared.change(|p| {
            if p.status == Status::Loading {
                p.status = Status::Paused;
            }
        });
    }
    if let Ask::Resume = ask {
        // One that was paused while it started needn't be caught any more.
        shared.wanted.send_modify(|w| w.quiet = false);
    }
    if let Ask::Queue { uri } = &ask {
        lock(&shared.queue).queues(uri);
    }
    let Some(ask) = napping(shared, ask) else { return };
    let Some(line) = lock(&shared.line).clone() else {
        return tell(Tell::Notice { why: "The sound isn’t ready yet", fix: "Try again in a moment", of: None });
    };
    match ask {
        Ask::ShowQueue => line.queue(),
        Ask::SkipTo { n } => playback::skip_to(shared, &line, n),
        Ask::Resume => playback::go_on(shared, &line),
        Ask::Next => playback::next(shared, &line),
        Ask::Previous => line.command("skip_prev", json!({})),
        Ask::Seek { ms } => line.command("seek", json!({ "position_ms": ms })),
        Ask::Volume { percent } => {
            let percent = percent.min(100);
            // While a song starts, the held volume is put back over any other.
            lock(&shared.hold_volume).0 = percent;
            line.command("set_volume", json!({ "volume": percent }));
            save_volume(percent);
        }
        Ask::Queue { uri } => line.command("add_to_queue", json!({ "uri": uri })),
        Ask::Shuffle { on } => {
            lock(&shared.queue).shuffled();
            line.shuffle(on);
        }
        Ask::Repeat { mode } => line.repeat(&mode),
        _ => {}
    }
}

/// Answers while the player sleeps or wakes, and gives the request back when it does neither. Most
/// are noted for when it is heard again; the ones that need sound also wake it.
fn napping(shared: &Arc<Shared>, ask: Ask) -> Option<Ask> {
    // Held until the request is noted, so the player can't be given its things back without it.
    let mut sleeping = lock(&shared.nap);
    let Some(nap) = sleeping.as_mut() else { return Some(ask) };
    match ask {
        Ask::Volume { percent } => {
            let percent = percent.min(100);
            lock(&shared.hold_volume).0 = percent;
            save_volume(percent);
            shared.change(|p| p.volume = percent);
        }
        Ask::Shuffle { on } => {
            nap.shuffle = on;
            shared.change(|p| p.shuffle = on);
        }
        Ask::Repeat { mode } => {
            nap.repeat = mode.clone();
            shared.change(|p| p.repeat = mode);
        }
        Ask::Seek { ms } => {
            (nap.position_ms, nap.seek) = (ms, Some(ms));
            shared.change(|p| (p.position_ms, p.at_ms) = (ms, now_ms()));
        }
        Ask::ShowQueue => queue::show(shared, nap.upcoming.clone()),
        Ask::Queue { uri } => {
            let owner = shared;
            let shared = shared.clone();
            owner.spawn(async move { playback::queue_for_later(&shared, uri).await });
        }
        // A player that never played has nothing to carry on with.
        _ if nap.track.uri.is_empty() => {}
        ask => {
            if !matches!(ask, Ask::Resume) {
                nap.skips.push(ask);
            }
            drop(sleeping);
            let number = shared.next_wake();
            show_loading(shared);
            let owner = shared;
            let shared = shared.clone();
            owner.spawn(async move { carry_on(&shared, number).await });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Song;
    use crate::sound::Nap;

    /// An engine with no account, whose player sleeps in the song "old".
    fn asleep() -> Arc<Shared> {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let track = Song { uri: "old".into(), ..Default::default() };
        *lock(&shared.nap) = Some(Nap { track, position_ms: 9_000, shuffle: false, repeat: "off".into(), upcoming: Vec::new(), seek: None, skips: Vec::new() });
        shared.asleep.send_replace(true);
        Arc::new(shared)
    }

    fn click(song: &str) -> Ask {
        Ask::Play { context: "liked".into(), uri: song.into(), uris: Vec::new(), at: 0, copy: 0, found_by: String::new() }
    }

    #[tokio::test]
    async fn an_update_waits_for_a_block_too() {
        let shared = asleep();
        crate::open_work(&shared);
        // Without a connection it stays on its way.
        answer(&shared, Ask::Block { id: "spotify:artist:ann".into(), on: true, at: 1 });
        assert!(shared.known.busy());
    }

    #[test]
    fn a_list_of_songs_goes_without_those_of_blocked_artists_and_still_starts_at_the_chosen_one() {
        let shared = asleep();
        for (uri, artist) in [("a", "ann"), ("b", "bob"), ("c", "ann"), ("d", "bob")] {
            lock(&shared.songs).learn(Song { uri: uri.into(), title: "T".into(), artist_uri: artist.into(), ..Default::default() });
        }
        let sent = |at: u32| {
            let uris = ["a", "b", "c", "d", "unknown"].map(String::from).to_vec();
            let (plan, song) = plan(&shared, &Ask::Play { context: String::new(), uri: String::new(), uris, at, copy: 0, found_by: String::new() }).unwrap();
            (plan["uris"].clone(), plan["index"].clone(), song)
        };
        assert_eq!(sent(3), (json!(["a", "b", "c", "d", "unknown"]), json!(3), "d".into()));
        shared.blocked.block("ann");
        assert_eq!(sent(3), (json!(["b", "d", "unknown"]), json!(1), "d".into()));
        // The chosen one stays, or another would start in its place.
        assert_eq!(sent(2), (json!(["b", "c", "d", "unknown"]), json!(1), "c".into()));
    }

    /// The song a sleeping player will wake in, where in it, and how many skips follow.
    fn waiting(shared: &Shared) -> (String, u32, usize) {
        let nap = lock(&shared.nap);
        let nap = nap.as_ref().unwrap();
        (nap.track.uri.clone(), nap.position_ms, nap.skips.len())
    }

    #[test]
    fn the_volume_set_before_resuming_is_held_while_the_song_starts() {
        let shared = asleep();
        *lock(&shared.nap) = None;
        let (line, mut told) = crate::sound::Line::to_nobody();
        *lock(&shared.line) = Some(line);
        answer(&shared, Ask::Resume);
        assert_eq!(told.try_recv().unwrap()["command"], "play");
        let (keep, until) = *lock(&shared.hold_volume);
        assert_eq!(keep, crate::saved_volume());
        assert!(until > now_ms());
    }

    #[test]
    fn skips_asked_of_a_sleeping_player_add_up_until_a_pause() {
        let shared = asleep();
        answer(&shared, Ask::Next);
        answer(&shared, Ask::Next);
        assert_eq!((waiting(&shared).2, lock(&shared.player).status), (2, Status::Loading));
        answer(&shared, Ask::Pause);
        assert_eq!((waiting(&shared).2, lock(&shared.player).status), (0, Status::Paused));
        answer(&shared, Ask::Resume);
        assert_eq!(waiting(&shared), ("old".into(), 9_000, 0));
    }

    #[test]
    fn a_song_removed_while_the_player_sleeps_does_not_come_back() {
        use crate::protocol::Queued;
        let shared = asleep();
        let song = |uri: &str, from: &str| Queued { song: Song { uri: uri.into(), ..Default::default() }, from: from.into(), uid: uri.into() };
        let all = [song("q", "queue"), song("b", "context"), song("c", "context")];
        lock(&shared.nap).as_mut().unwrap().upcoming = all.to_vec();
        answer(&shared, Ask::RemoveFromQueue { n: 1, uri: "b".into(), uid: "b".into(), asked: 1 });
        answer(&shared, Ask::RemoveFromQueue { n: 0, uri: "q".into(), uid: "q".into(), asked: 2 });
        assert_eq!(lock(&shared.nap).as_ref().unwrap().upcoming, all[2..]);
        // Awake again it has them all, and keeps none.
        let mut queue = lock(&shared.queue);
        queue.listed(all.to_vec(), Vec::new(), "old", true);
        assert_eq!(queue.shown(true), all[2..]);
    }

    #[test]
    fn a_song_chosen_while_the_player_wakes_leaves_the_queue_its_order() {
        use crate::protocol::Queued;
        let shared = asleep();
        let song = |uri: &str| Queued { song: Song { uri: uri.into(), ..Default::default() }, from: "queue".into(), uid: uri.into() };
        lock(&shared.nap).as_mut().unwrap().upcoming = vec![song("p"), song("q")];
        lock(&shared.queue).restarted(true);
        playback::intend(&shared, &json!({ "context_uri": "liked" }), "new");
        answer(&shared, Ask::PlayFromQueue { n: 1, uri: "q".into(), uid: "q".into(), asked: 1 });
        let mut queue = lock(&shared.queue);
        // The first list has only one of them, and the other is queued again after that.
        queue.listed(vec![song("p")], Vec::new(), "new", true);
        queue.listed(vec![song("p"), song("q")], Vec::new(), "new", true);
        assert_eq!(queue.shown(true), [song("q"), song("p")]);
    }

    #[test]
    fn an_undone_removal_from_a_sleeping_player_is_there_when_it_wakes() {
        use crate::protocol::Queued;
        let shared = asleep();
        let song = |uri: &str, uid: &str| Queued { song: Song { uri: uri.into(), ..Default::default() }, from: "context".into(), uid: uid.into() };
        lock(&shared.nap).as_mut().unwrap().upcoming = vec![song("a", "a"), song("b", "b")];
        answer(&shared, Ask::RemoveFromQueue { n: 1, uri: "b".into(), uid: "b".into(), asked: 1 });
        answer(&shared, Ask::PutBack { removed: 1, asked: 2 });
        assert_eq!(lock(&shared.nap).as_ref().unwrap().upcoming.len(), 2);
        let mut queue = lock(&shared.queue);
        queue.restarted(true);
        queue.listed(vec![song("a", "1"), song("b", "2")], Vec::new(), "old", true);
        assert_eq!(queue.shown(true), [song("a", "1"), song("b", "2")]);
    }

    #[tokio::test]
    async fn what_could_not_be_taken_out_is_not_put_back_a_second_time() {
        let shared = asleep();
        let session = Session::new(librespot_core::SessionConfig::default(), None);
        let id = format!("spotify:playlist:stays{}", std::process::id());
        let rows = || library::Rows { revision: vec![1], name: "P".into(), uris: ["a", "b"].map(String::from).into_iter().collect() };
        lock(&shared.rows).insert(id.clone(), rows());
        refuse(&shared, Ask::RemoveFrom { id: id.clone(), uri: "a".into(), copy: 0, asked: 1 }).await;
        let undo = Ask::InsertIn { id: id.clone(), uri: "a".into(), before: "b".into(), before_copy: 0, removed: 1 };
        // At once and with nothing changed: a change would ask Spotify, and forget the rows when that fails.
        tokio::time::timeout(std::time::Duration::from_secs(5), make_change(&shared, &session, undo)).await.unwrap();
        assert_eq!(lock(&shared.rows).get(&id), Some(&rows()));
        // One that did go is to be put back.
        note_taken(&shared, Taken::Song(1), true);
        assert!(lock(&shared.stayed).is_empty());
        refuse(&shared, Ask::DeletePlaylist { id: id.clone() }).await;
        assert!(lock(&shared.stayed).contains(&Taken::Playlist(id.clone())));
        // One made private after that isn't put back on the profile.
        note_public(&shared, &id, true);
        note_public(&shared, &id, false);
        assert!(lock(&shared.public).is_empty());
    }

    #[test]
    fn a_song_moved_while_the_player_sleeps_is_there_when_it_wakes() {
        use crate::protocol::Queued;
        let shared = asleep();
        let song = |uri: &str, from: &str, uid: &str| Queued { song: Song { uri: uri.into(), ..Default::default() }, from: from.into(), uid: uid.into() };
        lock(&shared.nap).as_mut().unwrap().upcoming =
            vec![song("q", "queue", "q"), song("b", "context", "b"), song("c", "context", "c"), song("d", "context", "d")];
        let names = |songs: &[Queued]| songs.iter().map(|q| q.song.uri.clone()).collect::<String>();
        answer(&shared, Ask::MoveInQueue { n: 2, uri: "c".into(), uid: "c".into(), to: 0, asked: 1 });
        answer(&shared, Ask::MoveInQueue { n: 3, uri: "d".into(), uid: "d".into(), to: 2, asked: 2 });
        let slept = lock(&shared.nap).as_ref().unwrap().upcoming.clone();
        assert_eq!((names(&slept), playback::by_hand(&slept).join("")), ("cqdb".into(), "cq".into()));
        // Those queued by hand are queued again, and its list is as it was at first.
        let mut queue = lock(&shared.queue);
        queue.restarted(true);
        queue.listed(Vec::new(), Vec::new(), "old", true);
        queue.listed(
            vec![song("c", "queue", "1"), song("q", "queue", "2"), song("b", "context", "b"), song("c", "context", "c"), song("d", "context", "d")],
            Vec::new(),
            "old",
            true,
        );
        assert_eq!(names(&queue.shown(true)), "cqdb");
    }

    #[tokio::test(start_paused = true)]
    async fn an_update_waits_for_a_like_that_is_on_its_way_and_what_follows() {
        let shared = asleep();
        let began = tokio::time::Instant::now();
        // Nothing is on its way, but what follows a change made just before may be.
        let follows = async {
            tokio::time::sleep(FOLLOWS_WITHIN / 2).await;
            shared.known.asked.store(1, SeqCst);
            tokio::time::sleep(FOLLOWS_WITHIN).await;
            shared.known.asked.store(0, SeqCst);
        };
        tokio::join!(follows, changes_made(&shared));
        assert!(began.elapsed() >= 5 * FOLLOWS_WITHIN / 2, "{:?}", began.elapsed());
        crate::open_work(&shared);
        // Without a connection it stays on its way.
        answer(&shared, Ask::Like { uri: "spotify:track:a".into(), on: true });
        let changes = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            shared.known.asked.store(0, SeqCst);
            // Another one just after, which is over before the time for what follows the first is.
            tokio::time::sleep(FOLLOWS_WITHIN / 2).await;
            shared.known.asked.store(1, SeqCst);
            tokio::time::sleep(FOLLOWS_WITHIN / 4).await;
            shared.known.asked.store(0, SeqCst);
            tokio::time::Instant::now()
        };
        let (last, ()) = tokio::join!(changes, changes_made(&shared));
        assert!(last.elapsed() >= FOLLOWS_WITHIN, "{:?}", last.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn an_update_waits_for_the_settings_that_spotify_keeps() {
        let shared = asleep();
        crate::open_work(&shared);
        for quality in [true, false] {
            let account = shared.clone();
            let change = tokio::spawn(async move {
                if quality {
                    crate::quality::choose(&account, 3).await;
                } else {
                    crate::tuning::choose(&account, crate::protocol::Tune::Gapless(true)).await;
                }
            });
            tokio::task::yield_now().await;
            // Without a connection it is given up after 30 seconds.
            changes_made(&shared).await;
            assert!(change.is_finished(), "quality: {quality}");
        }
    }

    #[test]
    fn a_song_clicked_with_no_connection_is_the_one_carried_on_with() {
        let shared = asleep();
        answer(&shared, Ask::Next);
        answer(&shared, click("new"));
        assert_eq!(waiting(&shared), ("new".into(), 0, 0));
        answer(&shared, Ask::Next);
        answer(&shared, Ask::Seek { ms: 5_000 });
        assert_eq!(waiting(&shared), ("new".into(), 5_000, 1));
        let last = lock(&shared.last_play).clone();
        assert_eq!(playback::resume(last.as_ref(), "new", 0)["context_uri"], "liked");
    }

    #[test]
    fn a_song_that_starts_late_leaves_the_newer_one_its_place() {
        let shared = asleep();
        *lock(&shared.line) = Some(crate::sound::Line::to_nobody().0);
        answer(&shared, click("a"));
        let older = shared.wanted.borrow().number;
        answer(&shared, click("b"));
        answer(&shared, Ask::Next);
        assert!(playback::settle(&shared, older).is_none());
        assert_eq!(waiting(&shared), ("b".into(), 0, 1));
        let newest = shared.wanted.borrow().number;
        // The older song is heard just now; that doesn't make it the newer one.
        shared.change(|p| p.status = Status::Playing);
        playback::expect_sound(&shared, older);
        assert_eq!(lock(&shared.player).status, Status::Playing);
        playback::expect_sound(&shared, newest);
        assert_eq!(lock(&shared.player).status, Status::Loading);
        assert_eq!(playback::settle(&shared, newest).map(|n| n.track.uri), Some("b".into()));
        assert!(lock(&shared.nap).is_none());
    }

    #[tokio::test]
    async fn an_older_song_is_taken_for_a_late_one_until_time_is_up() {
        let shared = asleep();
        answer(&shared, click("b"));
        let number = shared.wanted.borrow().number;
        let report = |song: &str| shared.change(|p| (p.status, p.track.uri, p.at_ms) = (Status::Playing, song.into(), now_ms()));
        let older = ["a".to_string()];
        let heard = async |limit: u64| {
            let began = std::time::Instant::now();
            let heard = playback::playing_by(&shared, number, now_ms(), tokio::time::Instant::now() + std::time::Duration::from_millis(limit), &older).await;
            (heard, began.elapsed().as_millis() as u64 >= limit)
        };
        // Still playing when time is up, it is what there is to hear.
        report("a");
        assert_eq!(heard(250).await, (true, true));
        // Another version of the song that was asked for counts at once.
        report("b, live");
        assert_eq!(heard(5_000).await, (true, false));
        // After a pause, whatever starts has to be stopped, and at once.
        report("a");
        answer(&shared, Ask::Pause);
        assert_eq!(heard(5_000).await, (true, false));
        // Once another song is wanted, this one is given up, heard or not.
        answer(&shared, click("c"));
        report("b");
        assert_eq!(heard(5_000).await, (false, false));
    }

    #[test]
    fn only_the_newest_request_says_what_went_wrong() {
        let shared = asleep();
        answer(&shared, click("a"));
        let older = shared.wanted.borrow().number;
        answer(&shared, click("b"));
        stopped(&shared, older, "too late");
        assert_eq!(lock(&shared.player).status, Status::Loading);
        stopped(&shared, older + 1, "no luck");
        let player = lock(&shared.player).clone();
        assert_eq!((player.status, player.error.as_str()), (Status::Paused, "no luck"));
    }
}
