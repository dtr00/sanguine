//! Keeping the window's library in step with Spotify: sending playlists and their songs, asking
//! only for what isn't known yet, changing playlists, searching and liking.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;

use librespot_core::Session;

use crate::protocol::{Album, Ask, Maker, Me, Part, Playlist, Song, Tell, Thing};
use crate::requests::UNREACHED;
use crate::{OFFLINE, Shared, account, ahead, cache, desktop, failed, holders, library, lock, now_ms, tell};

/// Reads the playlists afresh, shows them and saves them. Answers whether that worked.
pub async fn send_playlists(shared: &Shared, session: &Session) -> bool {
    match library::read(session, || library::root(session)).await {
        Ok(root) => {
            take_root(shared, root, true);
            true
        }
        Err(e) => {
            log::error!("playlists: {e}");
            false
        }
    }
}

/// Takes in the list of playlists as Spotify has it now, and shows it when it is new or `always`. Answers whether it is new.
pub fn take_root(shared: &Shared, root: library::Root, always: bool) -> bool {
    let library::Root { playlists: list, own, revision, .. } = root;
    let had = cache::playlists();
    let new = had.as_ref() != Some(&list);
    // One of the account's own that is gone was deleted, here or elsewhere, and leaves Home with it.
    for old in had.unwrap_or_default().iter().filter(|p| p.mine && !list.iter().any(|now| now.id == p.id)) {
        drop_thing(shared, &old.id);
    }
    *lock(&shared.known.root) = revision;
    *lock(&shared.known.listed) = list.iter().map(|p| p.id.clone()).collect();
    *lock(&shared.own) = own;
    if new {
        cache::save_playlists(&list);
    }
    if new || always {
        tell(Tell::Playlists { list });
    }
    new
}

/// Takes a deleted playlist off the saved home page, and remembers what was there.
pub fn drop_thing(shared: &Shared, id: &str) {
    let gone = (crate::plays::drop_thing(id), crate::home::drop_thing(id));
    if !gone.0.is_empty() || !gone.1.is_empty() {
        lock(&shared.dropped).insert(id.into(), gone);
    }
}

/// Puts back what `drop_thing` took.
pub fn bring_thing(shared: &Shared, id: &str) {
    if let Some((plays, home)) = lock(&shared.dropped).remove(id) {
        crate::plays::bring_things(plays);
        crate::home::bring_things(home);
    }
}

/// Shows whose account it is. Nothing goes wrong without it, so nobody is told when it doesn't come.
pub async fn send_me(session: Session) {
    match library::me(&session).await {
        Ok(me) => {
            if cache::me().as_ref() != Some(&me) {
                cache::save_me(&me);
                tell(Tell::Me(me));
            }
        }
        // The error may hold the account's id, which stays out of the log.
        Err(_) => log::warn!("the account's name and picture didn't come"),
    }
}

pub async fn open_library(shared: Arc<Shared>, session: Session) {
    if send_playlists(&shared, &session).await {
        // An earlier try may have said otherwise since.
        account("in", "");
        return send_list(&shared, &session, "liked").await;
    }
    // With a saved copy on show, a slow start is no reason to turn the person away.
    if cache::playlists().is_none() {
        account("failed", "Spotify didn’t send your playlists. Try again.");
    }
}

/// Tries once more to read the library over a connection that is already kept.
pub async fn open_again(shared: Arc<Shared>) {
    account("connecting", "");
    match shared.session_soon().await {
        Some(session) => {
            account("in", "");
            open_library(shared, session).await
        }
        None => account("failed", OFFLINE),
    }
}

/// Shows the saved copy of a list, the first time it is asked for in a run, for a caller that has the list's turn.
/// The file is read on a thread of its own and its songs go to the window a part at a time, so what else is
/// asked for meanwhile, such as the covers of the first page, doesn't wait for the last of thousands of songs.
async fn show_saved(shared: &Shared, id: &str) -> Option<cache::List> {
    show_saved_to(
        shared,
        id,
        |name, first, last, songs| {
            if last { crate::tell_songs(id, name, first, true, songs) } else { crate::tell_songs_soon(id, name, first, songs) }
        },
    )
    .await
}

/// `told` gets the name of the list, whether a part is its first and its last, and the part's songs as written.
async fn show_saved_to(shared: &Shared, id: &str, mut told: impl FnMut(&str, bool, bool, &[u8])) -> Option<cache::List> {
    let show = !lock(&shared.shown).contains(id);
    let (parts, mut read) = tokio::sync::mpsc::channel::<(String, Vec<Song>)>(1);
    let file = id.to_string();
    let reading = tokio::task::spawn_blocking(move || {
        let (mut part, mut called) = (Vec::with_capacity(library::BATCH), String::new());
        // Nobody listens any more once the account is logged out, and the rest is read for nothing.
        let saved = cache::list(&file, |name, song| {
            if part.len() == library::BATCH {
                let _ = parts.blocking_send((name.into(), std::mem::replace(&mut part, Vec::with_capacity(library::BATCH))));
            }
            if part.is_empty() {
                called = name.into();
            }
            part.push(song);
        });
        let _ = parts.blocking_send((called, part));
        saved
    });
    // Each part waits here until it is known whether it is the last. It is written out already, as another request
    // may make room among the known songs meanwhile.
    let mut held: Option<Vec<u8>> = None;
    let (mut name, mut first) = (String::new(), true);
    while let Some((called, songs)) = read.recv().await {
        if let Some(part) = held.take() {
            told(&name, first, false, &part);
            first = false;
        }
        name = called;
        let uris: Vec<String> = songs.iter().map(|s| s.uri.clone()).collect();
        {
            let mut known = lock(&shared.songs);
            songs.into_iter().for_each(|s| known.learn(s));
            held = show.then(|| known.written(&uris));
        }
        // The next part may be here already, and then waiting for it lets nobody else in.
        tokio::task::yield_now().await;
    }
    // A broken file answers nothing, and the window drops what it was told of it when the list comes from Spotify.
    let saved = reading.await.ok()??;
    if show {
        lock(&shared.shown).insert(id.into());
        told(&saved.name, first, true, &held.unwrap_or_default());
    }
    Some(saved)
}

/// Shows the saved Liked Songs when the engine starts.
pub async fn show_first(shared: Arc<Shared>) {
    let _turn = shared.turn("liked").await;
    show_saved(&shared, "liked").await;
}

/// Shows the saved copy of a list the window had before and let go of, once nothing more of it is on its way.
pub async fn show_again(shared: &Shared, id: &str) -> Option<cache::List> {
    let _turn = shared.turn(id).await;
    lock(&shared.shown).remove(id);
    show_saved(shared, id).await
}

/// Shows what is known of a page beside its songs, without asking Spotify: who made it, and an artist's photo and releases.
pub fn show_known(shared: &Shared, id: &str) {
    if let Some(maker) = known_maker(shared, id) {
        tell(Tell::Maker { id: id.into(), maker: as_me(shared, maker) });
    }
    show_saved_albums(id);
}

fn show_saved_albums(id: &str) {
    if id.starts_with("spotify:artist:")
        && let Some((photo, albums)) = cache::albums(id)
    {
        tell(Tell::Albums { id: id.into(), photo, albums });
    }
}

/// Reads page `id`, which shows or is held in the window, or the liked songs, again because it changed elsewhere. Answers whether that
/// is what shows now. What was changed here meanwhile isn't undone: then what was read is dropped.
pub async fn read_shown(shared: &Shared, session: &Session, id: &str) -> Result<bool, library::Fail> {
    let _turn = shared.turn(id).await;
    let then = ahead::now_is(shared, id);
    let (listed, mark) = if id == "liked" {
        let (uris, mark) = library::liked(session).await?;
        (library::Listed { name: "Liked Songs".into(), uris, rows: None }, mark)
    } else {
        (library::list(session, id).await?, String::new())
    };
    // Before the last look at what was changed here, so that nothing is waited for after it.
    for batch in listed.uris.chunks(library::BATCH) {
        if !ask_about(shared, session, batch).await? {
            return Err("some songs didn't come".into());
        }
    }
    Ok(take_shown(shared, session, id, then, listed, mark).await)
}

/// Shows and saves what was read of `id` since `then`, unless something happened to it.
async fn take_shown(shared: &Shared, session: &Session, id: &str, then: u64, listed: library::Listed, mark: String) -> bool {
    let file = id.to_string();
    let saved = tokio::task::spawn_blocking(move || cache::list(&file, |_, _| {})).await.ok().flatten();
    if !ahead::as_it_was(shared, id, then) {
        return false;
    }
    let mut current = true;
    if id == "liked" {
        *lock(&shared.known.likes) = mark;
        lock(&shared.known.hearts).clear();
        current = !shared.known.unsaved.swap(false, SeqCst);
    }
    if let Some(rows) = listed.rows {
        note_rows(shared, id, rows);
    }
    if current && saved.is_some_and(|s| s.is_still(&listed.uris)) {
        cache::still(id);
        return true;
    }
    lock(&shared.shown).insert(id.into());
    show(shared, session, id, &listed.name, &listed.uris).await;
    true
}

/// Reads page `id` ahead of time, asking Spotify for each part of it once, and saves it. With `show` the window is told of it
/// too, on top of what it had of it, and also when it was opened before in this run: it has it still. Answers whether all of it is
/// saved; a long list is left for when it is opened.
pub async fn read_page(shared: &Shared, session: &Session, id: &str, show: bool) -> Result<bool, library::Fail> {
    let before = cache::list_read(id).is_some();
    let artist = async {
        if !id.starts_with("spotify:artist:") {
            return Ok(());
        }
        // Beside the page and not part of it: it is no trouble when this doesn't come.
        listeners_ahead(shared, session, id, show).await;
        if is_fresh(cache::albums_read(id), ahead::life(id)) {
            return Ok(());
        }
        let (photo, albums) = library::albums(session, id).await?;
        if show {
            keep_albums(shared, id, photo, albums);
        } else {
            keep_photo(shared, id, &photo);
            cache::save_albums(id, &photo, &albums);
        }
        Ok::<_, library::Fail>(())
    };
    let ((), whole) = tokio::try_join!(artist, read_songs(shared, session, id, show))?;
    if whole {
        cache::note_ahead(id, before);
    }
    Ok(whole)
}

fn is_fresh(read: Option<u64>, life: u64) -> bool {
    read.is_some_and(|at| now_ms() < at + life)
}

/// Keeps how a playlist stands, for changing it and for the next run to know what is in it.
pub fn note_rows(shared: &Shared, id: &str, rows: library::Rows) {
    cache::save_rows(id, &rows);
    lock(&shared.rows).insert(id.into(), rows);
}

async fn read_songs(shared: &Shared, session: &Session, id: &str, show: bool) -> Result<bool, library::Fail> {
    let _turn = shared.turn(id).await;
    let read = cache::list_read(id);
    if if show { ahead::is_fresh(shared, id, read) } else { is_fresh(read, ahead::life(id)) } {
        return Ok(true);
    }
    let then = ahead::now_is(shared, id);
    let show = show || lock(&shared.shown).contains(id);
    let file = id.to_string();
    let (saved, rows) = tokio::task::spawn_blocking(move || (cache::list(&file, |_, _| {}), cache::rows(&file))).await?;
    // Whether a playlist changed takes a smaller answer than what is in it, and of the account's own it is known already.
    if let (Some(saved), Some(rows), Ok(list)) = (&saved, rows, library::playlist_id(id)) {
        let known = lock(&shared.own).get(id).map(|s| s.revision.clone());
        let now = match known {
            Some(now) => now,
            None => library::revision(session, &list).await?,
        };
        if saved.is_whole() && now == rows.revision && ahead::as_it_was(shared, id, then) {
            cache::still(id);
            return Ok(true);
        }
    }
    let Some(listed) = library::short_list(session, id).await? else { return Ok(false) };
    // Put together apart from the songs that are known, which would grow with every page that is read ahead.
    let mut songs = crate::songs::Known::default();
    for batch in listed.uris.chunks(library::BATCH) {
        known(shared, batch).into_iter().for_each(|s| songs.learn(s));
        let missing = unknown(shared, batch);
        if missing.is_empty() {
            continue;
        }
        let (found, failed) = library::songs(session, &missing).await?;
        found.into_iter().for_each(|s| songs.replace(s));
        if !failed.is_empty() {
            return Err("some songs didn't come".into());
        }
    }
    Ok(take_page(shared, id, then, listed, &songs, saved, show))
}

/// Saves what was read of page `id` since `then`, unless something happened to it, and has the window `show` it.
fn take_page(shared: &Shared, id: &str, then: u64, listed: library::Listed, songs: &crate::songs::Known, saved: Option<cache::List>, show: bool) -> bool {
    if !ahead::as_it_was(shared, id, then) {
        return false;
    }
    if let Some(rows) = listed.rows {
        // Kept in memory only for those that were opened.
        if show || lock(&shared.rows).contains_key(id) { note_rows(shared, id, rows) } else { cache::save_rows(id, &rows) }
    }
    if saved.is_some_and(|s| s.is_still(&listed.uris)) {
        cache::still(id);
        return true;
    }
    let written = songs.written(&listed.uris);
    cache::save_list(id, &listed.name, &listed.uris, &written);
    if show {
        lock(&shared.shown).insert(id.into());
        listed.uris.iter().filter_map(|u| songs.get(u).map(|s| s.song())).for_each(|s| lock(&shared.songs).replace(s));
        crate::tell_songs(id, &listed.name, true, true, &written);
    } else {
        // What the window is shown next is the newer file.
        lock(&shared.shown).remove(id);
    }
    true
}

/// Finds out who made page `id`, and tells the window with `show`.
pub async fn know_maker(shared: &Shared, id: &str, show: bool) {
    if known_maker(shared, id).is_some() || !(id.starts_with("spotify:album:") || library::playlist_id(id).is_ok()) {
        return;
    }
    if let Ok(maker) = maker(shared, id).await
        && show
    {
        tell(Tell::Maker { id: id.into(), maker });
    }
}

/// Shows a list: the saved copy at once, then what Spotify has, unless that was read a short while ago.
pub async fn load(shared: Arc<Shared>, id: String) {
    ahead::opened(&shared, &id);
    show_saved_albums(&id);
    let seen = lock(&shared.shown).contains(&id);
    let saved = if seen {
        show_again(&shared, &id).await
    } else {
        let _turn = shared.turn(&id).await;
        show_saved(&shared, &id).await
    };
    let artist = id.starts_with("spotify:artist:");
    let fresh = |read| id != "liked" && ahead::is_fresh(&shared, &id, read);
    let songs_here = saved.as_ref().is_some_and(cache::List::is_whole) && fresh(cache::list_read(&id));
    let albums_here = !artist || fresh(cache::albums_read(&id));
    // For changing it, and for telling which copy of a song is played.
    if songs_here
        && library::playlist_id(&id).is_ok()
        && !lock(&shared.rows).contains_key(&id)
        && let Some(rows) = cache::rows(&id)
    {
        lock(&shared.rows).insert(id.clone(), rows);
    }
    if songs_here && albums_here {
        return;
    }
    let Some(session) = shared.session_soon().await else {
        if artist {
            tell(Tell::AlbumsFailed { id: id.clone() });
        }
        if saved.is_none() {
            tell(Tell::SongsFailed { id, why: "Can’t reach Spotify. Open this page again to retry.".into() });
        }
        return;
    };
    if !albums_here {
        shared.spawn(send_albums(shared.clone(), session.clone(), id.clone()));
    }
    if !songs_here {
        send_list(&shared, &session, &id).await;
    }
}

pub async fn send_list(shared: &Shared, session: &Session, id: &str) {
    let _turn = shared.turn(id).await;
    refresh(shared, session, id).await;
}

/// The work of `send_list`, for a caller that has the list's turn.
async fn refresh(shared: &Shared, session: &Session, id: &str) {
    let told = ahead::told(shared, id);
    refresh_now(shared, session, id).await;
    ahead::saved_since(shared, id, told);
}

async fn refresh_now(shared: &Shared, session: &Session, id: &str) {
    let saved = show_saved(shared, id).await;
    let read = if id == "liked" {
        library::read(session, || library::liked(session)).await.map(|(uris, mark)| {
            *lock(&shared.known.likes) = mark;
            library::Listed { name: "Liked Songs".into(), uris, rows: None }
        })
    } else {
        library::read(session, || library::list(session, id)).await
    };
    match read {
        Ok(listed) => {
            match listed.rows {
                Some(rows) => note_rows(shared, id, rows),
                None => drop(lock(&shared.rows).remove(id)),
            }
            // Nothing changed since it was saved: what is on show is right.
            let current = id != "liked" || !shared.known.unsaved.swap(false, SeqCst);
            if current && saved.is_some_and(|s| s.is_still(&listed.uris)) {
                cache::still(id);
                return;
            }
            // From here on the saved copy is older than what is on show.
            lock(&shared.shown).insert(id.into());
            show(shared, session, id, &listed.name, &listed.uris).await;
        }
        Err(e) => {
            log::error!("list {id}: {e}");
            if saved.is_none() {
                tell(Tell::SongsFailed { id: id.into(), why: "Couldn’t load these songs. Open this page again.".into() });
            }
        }
    }
}

/// Batches of song details asked of Spotify at once.
pub const AT_ONCE: usize = 3;

/// Songs remembered at once. Past this the memory is emptied and fills again as lists are opened.
pub const MOST_KNOWN: usize = 30_000;

/// Details for `uris`, in their order, asking Spotify only for the songs not already known. Songs
/// Spotify no longer has are left out. Also answers whether that is all of them, or Spotify had trouble
/// with some just now.
pub async fn known_songs(shared: &Shared, session: &Session, uris: &[String]) -> Result<(Vec<Song>, bool), library::Fail> {
    let whole = ask_about(shared, session, uris).await?;
    Ok((known(shared, uris), whole))
}

/// The same, written as the window and the saved library take them.
async fn written_songs(shared: &Shared, session: &Session, uris: &[String]) -> Result<(Vec<u8>, bool), library::Fail> {
    let whole = ask_about(shared, session, uris).await?;
    Ok((lock(&shared.songs).written(uris), whole))
}

/// Asks Spotify about the songs of `uris` that aren't known yet. Answers whether it had no trouble with any.
async fn ask_about(shared: &Shared, session: &Session, uris: &[String]) -> Result<bool, library::Fail> {
    loop {
        let missing = unknown(shared, uris);
        log::debug!("songs: {} wanted, {} asked of Spotify", uris.len(), missing.len());
        if missing.is_empty() {
            return Ok(true);
        }
        let (found, failed) = library::read(session, || library::songs(session, &missing)).await?;
        remember(shared, uris, missing, found, &failed);
        if !failed.is_empty() {
            return Ok(false);
        }
        // Looked at again: another request may have made room among the known songs meanwhile.
    }
}

/// The songs of `uris` nothing is known about yet, each once.
fn unknown(shared: &Shared, uris: &[String]) -> Vec<String> {
    let known = lock(&shared.songs);
    let mut asked = std::collections::HashSet::new();
    uris.iter().filter(|u| known.get(*u).is_none_or(|s| s.explicit.is_none()) && asked.insert(u.as_str())).cloned().collect()
}

/// What is known about `uris`, in their order, without the songs Spotify no longer has.
fn known(shared: &Shared, uris: &[String]) -> Vec<Song> {
    lock(&shared.songs).songs(uris)
}

/// Keeps what Spotify said about the songs in `missing`, asked for because of `uris`.
fn remember(shared: &Shared, uris: &[String], missing: Vec<String>, found: Vec<Song>, failed: &std::collections::HashSet<String>) {
    let mut known = lock(&shared.songs);
    if known.len() > MOST_KNOWN {
        // Only what this request needs has to survive.
        known.forget_all_but(uris);
    }
    found.into_iter().for_each(|s| known.replace(s));
    // Remembered as gone, so a song Spotify dropped isn't asked for every time.
    for uri in missing.into_iter().filter(|u| !failed.contains(u)) {
        let was = known.get(&uri).map(|s| s.song()).unwrap_or_default();
        if was.explicit.is_none() {
            known.replace(Song { uri, explicit: Some(false), ..was });
        }
    }
}

/// Sends the songs of a list to the window and saves the list. Songs go in batches, in order, as
/// their details arrive, so the first show quickly; a few batches are asked for at once.
pub async fn show(shared: &Shared, session: &Session, id: &str, name: &str, uris: &[String]) {
    use futures_util::StreamExt;
    let batches: Vec<&[String]> = uris.chunks(library::BATCH).collect();
    if batches.is_empty() {
        tell(Tell::Songs { id: id.into(), name: name.into(), songs: Vec::new(), first: true, done: true });
        return cache::save_list(id, name, uris, &[]);
    }
    let last = batches.len() - 1;
    // Every song as it goes into the saved library.
    let mut all = Vec::new();
    type Batch<'a> = std::pin::Pin<Box<dyn Future<Output = Result<(Vec<u8>, bool), library::Fail>> + Send + 'a>>;
    let mut waiting = batches.into_iter();
    let mut arriving = futures_util::stream::FuturesOrdered::<Batch>::new();
    for batch in waiting.by_ref().take(AT_ONCE) {
        arriving.push_back(Box::pin(written_songs(shared, session, batch)));
    }
    let (mut i, mut whole) = (0, true);
    while let Some(songs) = arriving.next().await {
        if let Some(batch) = waiting.next() {
            arriving.push_back(Box::pin(written_songs(shared, session, batch)));
        }
        match songs {
            Ok((songs, all_there)) => {
                whole &= all_there;
                crate::tell_songs(id, name, i == 0, i == last, &songs);
                if !all.is_empty() && !songs.is_empty() {
                    all.push(b',');
                }
                all.extend_from_slice(&songs);
            }
            Err(e) => {
                log::error!("songs of {id}: {e}");
                return tell(Tell::SongsFailed { id: id.into(), why: "Couldn’t load some songs. Open this page again.".into() });
            }
        }
        i += 1;
    }
    // Saved with songs missing, the list would look complete the next time.
    if whole {
        cache::save_list(id, name, uris, &all);
    }
}

/// Makes one change to a playlist, as `of` asked, and shows how the playlist now stands. Answers
/// whether it worked; when it didn't, says `sorry` and shows the playlist as Spotify has it.
pub async fn change(shared: &Shared, session: &Session, id: &str, edit: library::Edit, sorry: &'static str, of: Ask) -> bool {
    let _turn = shared.turn(id).await;
    match edit_playlist(shared, session, id, &edit).await {
        Ok(None) if matches!(edit, library::Edit::Put { .. }) => {
            // It was so already, which the window didn't know.
            holders::put_over(shared, id, &edit);
            refresh(shared, session, id).await;
            true
        }
        Ok(rows) => {
            holders::put_over(shared, id, &edit);
            show_changed(shared, session, id, rows.filter(|_| !matches!(edit, library::Edit::Rename(_) | library::Edit::Cover(_)))).await;
            true
        }
        Err(e) => {
            if matches!(edit, library::Edit::Cover(_)) && library::forbidden(&e) {
                log::error!("change: {e}");
                tell(Tell::Notice { why: "You can’t change this playlist’s cover", fix: "", of: None });
            } else {
                failed("change", e, sorry, of);
            }
            holders::put_over(shared, id, &edit);
            show_unchanged(shared, session, id).await;
            false
        }
    }
}

/// Shows how a playlist stands after a change, if its songs did.
pub async fn show_changed(shared: &Shared, session: &Session, id: &str, rows: Option<library::Rows>) {
    if let Some(rows) = rows {
        let songs: Vec<String> = rows.uris.songs().collect();
        lock(&shared.shown).insert(id.into());
        show(shared, session, id, &rows.name, &songs).await;
    }
    // Spotify fits a change in with ones made on other devices, and doesn't say so.
    let ours = lock(&shared.rows).get(id).map(|r| r.revision.clone());
    let now = match library::playlist_id(id) {
        Ok(list) => library::read(session, || library::revision(session, &list)).await.ok(),
        Err(_) => None,
    };
    if now != ours {
        log::debug!("playlist read again: it changed elsewhere too");
        refresh(shared, session, id).await;
    }
}

/// Shows a playlist as Spotify has it after a change that couldn't be made.
pub async fn show_unchanged(shared: &Shared, session: &Session, id: &str) {
    lock(&shared.rows).remove(id);
    // The window has already made the change on screen, so it needs the list again even when
    // nothing about it is new.
    lock(&shared.shown).remove(id);
    refresh(shared, session, id).await;
    holders::tell_of(shared, id);
}

/// A playlist as it was last seen, or as Spotify has it when it wasn't.
pub async fn rows_now(shared: &Shared, session: &Session, id: &str) -> Result<library::Rows, library::Fail> {
    if let Some(rows) = lock(&shared.rows).get(id).cloned() {
        return Ok(rows);
    }
    let list = library::playlist_id(id)?;
    let rows = library::read(session, || library::rows(session, &list)).await?;
    note_rows(shared, id, rows.clone());
    Ok(rows)
}

/// Sends one change to Spotify and answers the playlist's rows afterwards, or nothing when there
/// was nothing to change. What was last seen of the playlist is used when there is something, so
/// it needn't be read again; when Spotify says it has changed since, songs
/// are still added and names changed, but a row picked from the old list is not touched.
pub async fn edit_playlist(shared: &Shared, session: &Session, id: &str, edit: &library::Edit) -> Result<Option<library::Rows>, library::Fail> {
    let list = library::playlist_id(id)?;
    let mut tries = 0;
    loop {
        tries += 1;
        let remembered = lock(&shared.rows).get(id).cloned();
        let fresh = remembered.is_none();
        let before = match remembered {
            Some(rows) => rows,
            None => {
                log::debug!("playlist read before changing it");
                library::read(session, || library::rows(session, &list)).await?
            }
        };
        // Which copy of a song was meant is only certain in the rows it was picked from.
        let again = !fresh
            && tries == 1
            && matches!(
                edit,
                library::Edit::Add(_) | library::Edit::Insert { .. } | library::Edit::Rename(_) | library::Edit::Cover(_) | library::Edit::Put { .. }
            );
        let (ops, after) = match library::plan(&before.uris, edit) {
            Ok(Some(planned)) => planned,
            // The window wouldn't have asked, so it is what is remembered that is wrong.
            Ok(None) if !fresh && tries == 1 && matches!(edit, library::Edit::Put { .. }) => {
                lock(&shared.rows).remove(id);
                continue;
            }
            Ok(None) => return Ok(None),
            Err(e) => return Err(e),
        };
        let revision = match library::change(session, &list, &before.revision, ops).await {
            Ok(revision) => revision,
            Err(e) if again && library::out_of_date(&e) => {
                lock(&shared.rows).remove(id);
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        let name = if let library::Edit::Rename(name) = edit { name.clone() } else { before.name };
        let now = library::Rows { revision, name, uris: after };
        note_rows(shared, id, now.clone());
        return Ok(Some(now));
    }
}

/// Shows an artist's photo and releases, and saves them for the next time.
fn keep_albums(shared: &Shared, id: &str, photo: String, albums: Vec<Album>) {
    keep_photo(shared, id, &photo);
    cache::save_albums(id, &photo, &albums);
    tell(Tell::Albums { id: id.into(), photo, albums });
}

/// Remembers an artist's photo, or that there is none any more.
fn keep_photo(shared: &Shared, id: &str, photo: &str) {
    let mut photos = lock(&shared.photos);
    cache::thin(&mut photos, |_| true);
    if set_photo(&mut photos, id, photo) {
        cache::save_photos(&photos);
    }
}

/// Shows the picture of a person or an artist, and remembers it. It is only a small one beside a name, so it is tried once.
pub async fn send_face(shared: Arc<Shared>, id: String) {
    let Some(session) = shared.session_soon().await else { return };
    match library::face(&session, &id).await {
        Ok(photo) => {
            keep_photo(&shared, &id, &photo);
            tell(Tell::Face { id, photo });
        }
        Err(e) => log::warn!("face: {e}"),
    }
}

/// Answers whether that changed anything.
fn set_photo(photos: &mut HashMap<String, String>, id: &str, photo: &str) -> bool {
    let was = if photo.is_empty() { photos.remove(id) } else { photos.insert(id.into(), photo.into()) };
    was.as_deref().unwrap_or_default() != photo
}

pub async fn send_albums(shared: Arc<Shared>, session: Session, id: String) {
    match library::read(&session, || library::albums(&session, &id)).await {
        Ok((photo, albums)) => {
            keep_albums(&shared, &id, photo, albums);
        }
        Err(e) => {
            log::error!("albums of {id}: {e}");
            tell(Tell::AlbumsFailed { id });
        }
    }
}

/// How long the number of listeners is good for, in ms. Spotify counts them once a day.
const LISTENERS_KEEP: u64 = 24 * 3_600_000;

/// Says how many people listen to an artist: at once what is known, and what Spotify says now when that is a day old.
pub async fn send_listeners(shared: Arc<Shared>, id: String) {
    // One who comes while it is being asked finds the answer.
    let _turn = shared.turn(&format!("listeners {id}")).await;
    let known = lock(&shared.listeners).get(&id).copied();
    if let Some((count, at)) = known {
        tell(Tell::Listeners { id: id.clone(), count });
        if now_ms() < at + LISTENERS_KEEP {
            return;
        }
    }
    let Some(session) = shared.session_soon().await else { return };
    if let Err(e) = ask_listeners(&shared, &session, &id, true).await {
        log::warn!("listeners of {id}: {e}");
    }
}

/// The same ahead of time.
async fn listeners_ahead(shared: &Shared, session: &Session, id: &str, show: bool) {
    let _turn = shared.turn(&format!("listeners {id}")).await;
    let known = lock(&shared.listeners).get(id).copied();
    match known {
        Some((count, at)) if now_ms() < at + LISTENERS_KEEP => {
            if show {
                tell(Tell::Listeners { id: id.into(), count });
            }
        }
        _ => drop(ask_listeners(shared, session, id, show).await),
    }
}

async fn ask_listeners(shared: &Shared, session: &Session, id: &str, show: bool) -> Result<(), library::Fail> {
    let count = desktop::listeners(session, id).await?;
    let mut all = lock(&shared.listeners);
    cache::thin(&mut all, |_| true);
    all.insert(id.into(), (count, now_ms()));
    cache::save_listeners(&all);
    if show {
        tell(Tell::Listeners { id: id.into(), count });
    }
    Ok(())
}

/// Shows someone's profile. The log says nothing about who.
pub async fn send_person(shared: Arc<Shared>, id: String) {
    let saved = cache::person(&id);
    let shown = saved.is_some();
    if let Some(them) = saved {
        tell_person(&id, them);
        if ahead::is_fresh(&shared, &id, cache::person_read(&id)) {
            return;
        }
    }
    let got = match shared.session_soon().await {
        Some(session) => library::read(&session, || library::person(&session, &id)).await.ok(),
        None => None,
    };
    match got {
        Some(them) => {
            if id == format!("{}me", library::USER) {
                let known = cache::me().unwrap_or_default();
                cache::save_me(&Me { name: them.0.name.clone(), cover: them.0.cover.clone(), ..known });
            }
            cache::save_person(&id, &them);
            tell_person(&id, them);
        }
        None => {
            log::warn!("a profile didn't come");
            // What is on show is from before, which is better than being told that nothing is.
            if !shown {
                tell(Tell::Notice { why: "Couldn’t open the profile", fix: "Try again", of: Some(Ask::Person { id }) });
            }
        }
    }
}

fn tell_person(id: &str, (me, lists, total): (Me, Vec<Thing>, u64)) {
    tell(Tell::Person { id: id.into(), name: me.name, cover: me.cover, lists, total });
}

/// Says who made a page that was opened, or nothing about it when that can't be had now.
pub async fn send_maker(shared: Arc<Shared>, id: String) {
    let maker = maker(&shared, &id).await.unwrap_or_else(|_| {
        // The error may hold someone's id, which stays out of the log.
        log::warn!("who made a page didn't come");
        Maker::default()
    });
    tell(Tell::Maker { id, maker: as_me(&shared, maker) });
}

/// The account's own address is the same for everyone in the window, so that its profile is one page and not two.
fn as_me(shared: &Shared, maker: Maker) -> Maker {
    let own = shared.session().is_some_and(|s| maker.by_uri.strip_prefix(library::USER) == Some(&s.username()));
    if own { Maker { by_uri: format!("{}me", library::USER), ..maker } } else { maker }
}

/// Tells the radio of `of`. Spotify's answer is always the same playlist, so it is asked once a week.
pub async fn radio(shared: Arc<Shared>, of: String) {
    if let Some(list) = known_radio(&shared, &of) {
        return tell(Tell::Radio { of, list });
    }
    let Some(session) = shared.session_soon().await else {
        return tell(Tell::NoRadio { of, why: UNREACHED.0, fix: UNREACHED.1 });
    };
    match find_radio(&shared, &session, &of).await {
        Ok(Some(list)) => tell(Tell::Radio { of, list }),
        Ok(None) => tell(Tell::NoRadio { of, why: "No radio for this", fix: "Try another one" }),
        Err(e) => {
            log::error!("radio: {e}");
            tell(Tell::NoRadio { of, why: "Couldn’t get the radio", fix: "Try again" });
        }
    }
}

fn known_radio(shared: &Shared, of: &str) -> Option<Playlist> {
    let radios = lock(&shared.radios);
    let (list, at) = radios.get(of)?;
    is_fresh(Some(*at), ahead::life("radio ")).then(|| list.clone())
}

/// Finds the radio of `of`. Without its name and picture it can still be opened.
pub async fn find_radio(shared: &Shared, session: &Session, of: &str) -> Result<Option<Playlist>, library::Fail> {
    let _turn = shared.turn(&format!("radio {of}")).await;
    if let Some(list) = known_radio(shared, of) {
        return Ok(Some(list));
    }
    let Some(id) = library::read(session, || library::radio(session, of)).await? else { return Ok(None) };
    match library::about(session, &id).await {
        Ok(list) => {
            let mut radios = lock(&shared.radios);
            cache::thin(&mut radios, |_| true);
            radios.insert(of.into(), (list.clone(), now_ms()));
            cache::save_radios(&radios);
            Ok(Some(list))
        }
        Err(e) => {
            log::warn!("about a radio: {e}");
            Ok(Some(Playlist { id, ..Default::default() }))
        }
    }
}

async fn maker(shared: &Shared, id: &str) -> Result<Maker, library::Fail> {
    if library::playlist_id(id).is_err() {
        return named(shared, id, None).await;
    }
    let list = whose(shared, id).await?;
    // Told together: a word that changed once the name is there would be seen changing.
    let (named, public) = tokio::join!(named(shared, id, Some(&list.owner)), public(shared, id, &list));
    Ok(Maker { public, ..named? })
}

/// Spotify is asked once for each album and each person, however many of their playlists are opened.
async fn named(shared: &Shared, id: &str, owner: Option<&str>) -> Result<Maker, library::Fail> {
    let key = maker_key(id, owner);
    let _turn = shared.turn(&format!("maker {key}")).await;
    if let Some(known) = lock(&shared.makers).get(&key) {
        return Ok(with_address(known.clone(), owner));
    }
    let session = shared.session_soon().await.ok_or("no connection to Spotify")?;
    let maker = match owner {
        Some(owner) => library::owner(&session, owner).await?,
        None => library::album_maker(&session, id).await?,
    };
    let mut makers = lock(&shared.makers);
    cache::thin(&mut makers, |key| !key.starts_with("user "));
    makers.insert(key, maker.clone());
    cache::save_makers(&makers);
    Ok(with_address(maker, owner))
}

/// How long the name of who made a playlist waits for whether that is public.
const PUBLIC_IN: std::time::Duration = std::time::Duration::from_secs(3);

/// Whether playlist `id` is public, where that is known. Spotify is asked once for each, and only about other people's.
async fn public(shared: &Shared, id: &str, list: &Playlist) -> Option<bool> {
    if !asks_public(list) {
        return list.public;
    }
    let _turn = shared.turn(&format!("public {id}")).await;
    if let Some(known) = known_public(shared, id) {
        return known;
    }
    let asked = async { library::visibility(&shared.session_soon().await.ok_or(library::Unsaid::Unreached)?, id).await };
    let said = tokio::time::timeout(PUBLIC_IN, asked).await.unwrap_or(Err(library::Unsaid::Unreached));
    if let Err(why) = &said {
        log::warn!("whether a playlist is public: {why}");
    }
    let settled = said.as_ref().err().is_none_or(library::Unsaid::lasts);
    let public = said.ok();
    if settled {
        let mut makers = lock(&shared.makers);
        makers.insert(id.into(), Maker { public, ..Default::default() });
        cache::save_makers(&makers);
    }
    public
}

/// Whether only Spotify can say if `list` is public: the library says it of the account's own, and it means nothing for Spotify's.
fn asks_public(list: &Playlist) -> bool {
    !list.mine && list.owner != library::SPOTIFY
}

/// What Spotify said when it was asked whether playlist `id` is public, if it was.
fn known_public(shared: &Shared, id: &str) -> Option<Option<bool>> {
    lock(&shared.makers).get(id).map(|m| m.public)
}

/// What a maker is kept under: an album's address, or who owns a playlist.
fn maker_key(id: &str, owner: Option<&str>) -> String {
    owner.map_or_else(|| id.to_string(), |o| format!("user {o}"))
}

/// A person's address isn't kept with their name: it is in the key.
fn with_address(maker: Maker, owner: Option<&str>) -> Maker {
    match owner {
        Some(o) => Maker { by_uri: format!("{}{o}", library::USER), ..maker },
        None => maker,
    }
}

/// Who made page `id`, if all there is to say of that was asked before.
fn known_maker(shared: &Shared, id: &str) -> Option<Maker> {
    if library::playlist_id(id).is_err() {
        return lock(&shared.makers).get(id).cloned();
    }
    let list = owned(cache::playlists(), id).or_else(|| known_owner(shared, id))?;
    let public = if asks_public(&list) { known_public(shared, id)? } else { list.public };
    let known = lock(&shared.makers).get(&maker_key(id, Some(&list.owner))).cloned()?;
    Some(Maker { public, ..with_address(known, Some(&list.owner)) })
}

/// Playlist `id` with the account that made it, asked of Spotify once when it isn't in the library.
async fn whose(shared: &Shared, id: &str) -> Result<Playlist, library::Fail> {
    if let Some(list) = owned(cache::playlists(), id).or_else(|| known_owner(shared, id)) {
        return Ok(list);
    }
    let session = shared.session_soon().await.ok_or("no connection to Spotify")?;
    let list = library::about(&session, id).await?;
    if list.owner.is_empty() {
        return Err("no owner".into());
    }
    let mut makers = lock(&shared.makers);
    makers.insert(owner_key(id), Maker { by: list.owner.clone(), ..Default::default() });
    cache::save_makers(&makers);
    Ok(list)
}

/// What the account that made a playlist outside the library is kept under. An own one that left the library isn't: whether it is
/// public is only known there.
fn owner_key(id: &str) -> String {
    format!("owner {id}")
}

fn known_owner(shared: &Shared, id: &str) -> Option<Playlist> {
    let owner = lock(&shared.makers).get(&owner_key(id))?.by.clone();
    let mine = shared.session().is_some_and(|s| s.username() == owner);
    (!mine).then(|| Playlist { id: id.into(), owner, ..Default::default() })
}

/// Playlist `id` as it is in the saved library, if that says who made it. One saved by an older Sanguine doesn't.
fn owned(saved: Option<Vec<Playlist>>, id: &str) -> Option<Playlist> {
    saved?.into_iter().find(|p| p.id == id && !p.owner.is_empty())
}

/// How many songs of a search are sent at first: more than show beside the best match, and a screen of the list of all.
const FIRST_FOUND: usize = 20;

/// Answers search number `mine` for songs with the first of them, unless there is another before it is done.
pub async fn search(shared: Arc<Shared>, q: String, mine: u64) {
    let found = shared.searches.songs.unless_newer(mine, async {
        let session = shared.session_soon().await.ok_or("no connection to Spotify")?;
        let uris = searched(&session, &q).await?;
        let first = uris.len().min(FIRST_FOUND);
        let songs = written_songs(&shared, &session, &uris[..first]).await?.0;
        let done = first == uris.len();
        shared.searches.keep(&q, uris);
        Ok::<_, library::Fail>((songs, done))
    });
    let Some(found) = found.await else { return };
    match found {
        // `name` repeats the words, so the window can tell which search this answers.
        Ok((songs, done)) => crate::tell_songs("search", &q, true, done, &songs),
        Err(e) => {
            log::error!("search: {e}");
            tell(Tell::SearchFailed { q, part: Part::Songs, why: "Couldn’t search Spotify. Check your internet and try again." });
        }
    }
}

async fn searched(session: &Session, q: &str) -> Result<Vec<String>, library::Fail> {
    let asked = library::search_uri(q);
    let mut uris = library::read(session, || library::context(session, &asked)).await?;
    uris.truncate(library::BATCH);
    Ok(uris)
}

/// Sends the songs of a search after the first ones. When they can't be had, the window is told that there are more.
pub async fn search_more(shared: Arc<Shared>, q: String) {
    let found = async {
        let session = shared.session_soon().await.ok_or("no connection to Spotify")?;
        let uris = match shared.searches.kept(&q) {
            Some(uris) => uris,
            None => searched(&session, &q).await?,
        };
        Ok::<_, library::Fail>(written_songs(&shared, &session, &uris[uris.len().min(FIRST_FOUND)..]).await?.0)
    };
    match found.await {
        Ok(songs) => crate::tell_songs("search", &q, false, true, &songs),
        Err(e) => {
            log::warn!("more songs of a search: {e}");
            crate::tell_songs("search", &q, false, false, &[]);
        }
    }
}

/// Has the saved copy of the liked songs follow hearts pressed here, the first of them the newest, for the next start and for telling a change made
/// elsewhere from it.
pub async fn save_likes(shared: &Shared, changed: &[String], on: bool) {
    lock(&shared.known.hearts).extend(changed.iter().map(|uri| (uri.clone(), on)));
    let _turn = shared.turn("liked").await;
    let Ok(Some(saved)) = tokio::task::spawn_blocking(|| cache::addresses("liked")).await else { return };
    let hearts: std::collections::HashSet<&String> = changed.iter().collect();
    let mut uris: Vec<String> = if on { changed.to_vec() } else { Vec::new() };
    uris.extend(saved.songs().filter(|u| !hearts.contains(u)));
    // Saved without a song's details, the list would lack it from then on.
    if !unknown(shared, &uris).is_empty() {
        return shared.known.unsaved.store(true, SeqCst);
    }
    let songs = lock(&shared.songs).written(&uris);
    let _ = tokio::task::spawn_blocking(move || cache::save_list("liked", "Liked Songs", &uris, &songs)).await;
}

pub async fn like(shared: &Shared, session: &Session, uri: String, on: bool) {
    use librespot_protocol::collection2v2::CollectionItem;
    let item = CollectionItem { uri: uri.clone(), added_at: if on { (now_ms() / 1000) as i64 } else { 0 }, is_removed: !on, ..Default::default() };
    match library::asked(session.spclient().write_collection("collection", vec![item])).await {
        Ok(_) => {
            tell(Tell::Liked { uri: uri.clone(), on });
            save_likes(shared, &[uri], on).await;
        }
        Err(e) => {
            log::error!("like: {e}");
            // Says the opposite, which puts the heart back.
            tell(Tell::Liked { uri: uri.clone(), on: !on });
            tell(Tell::Notice {
                why: if on { "Couldn’t add to Liked Songs" } else { "Couldn’t remove from Liked Songs" },
                fix: "Try again",
                of: Some(Ask::Like { uri, on }),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_artists_photo_is_kept_until_there_is_none() {
        let mut photos = HashMap::new();
        assert!(!set_photo(&mut photos, "a", ""));
        assert!(set_photo(&mut photos, "a", "p") && !set_photo(&mut photos, "a", "p"));
        assert_eq!(photos["a"], "p");
        assert!(set_photo(&mut photos, "a", "") && photos.is_empty());
    }

    /// A long saved list is told in parts, with room for other requests between them, and only once.
    #[tokio::test]
    async fn a_long_saved_list_leaves_room_for_other_requests() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let id = format!("spotify:playlist:long-{}", std::process::id());
        let uris: Vec<String> = (0..5 * library::BATCH + 1).map(|i| format!("spotify:track:{i:022}")).collect();
        for uri in &uris {
            lock(&shared.songs).learn(Song { uri: uri.clone(), title: "T".into(), explicit: Some(false), ..Default::default() });
        }
        let songs = lock(&shared.songs).written(&uris);
        cache::save_list(&id, "Long", &uris, &songs);
        lock(&shared.songs).clear();
        // How often something else gets its turn before the list is out. It makes room among the known songs each time.
        let turns = std::cell::Cell::new(0);
        let others = async {
            loop {
                turns.set(turns.get() + 1);
                lock(&shared.songs).clear();
                tokio::task::yield_now().await;
            }
        };
        let (mut parts, mut ends) = (Vec::new(), Vec::new());
        let mut turns_at = Vec::new();
        let told = |_: &str, first, last, songs: &[u8]| {
            turns_at.push(turns.get());
            // The window may take longer to read a part than the file does to give the next one, which then waits here.
            std::thread::sleep(std::time::Duration::from_millis(20));
            parts.push(String::from_utf8(songs.to_vec()).unwrap());
            ends.push((first, last));
        };
        let saved = tokio::select! { biased; saved = show_saved_to(&shared, &id, told) => saved.unwrap(), () = others => unreachable!() };
        assert_eq!(parts.join(",").as_bytes(), songs);
        assert_eq!(ends, [(true, false), (false, false), (false, false), (false, false), (false, false), (false, true)]);
        assert!(saved.is_still(&uris) && saved.name == "Long");
        assert!(turns_at.is_sorted_by(|a, b| a < b), "a part followed another at once: {turns_at:?}");
        assert!(lock(&shared.shown).contains(&id));
        // Asked for again, it is only read.
        assert!(show_saved(&shared, &id).await.unwrap().is_still(&uris));
        let never = "spotify:playlist:never-saved";
        assert!(show_saved(&shared, never).await.is_none() && !lock(&shared.shown).contains(never));
    }

    #[tokio::test]
    async fn an_album_known_already_is_not_asked_about_again() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let known = Maker { by: "Ann".into(), by_uri: "spotify:artist:ann".into(), year: 1999, kind: "album".into(), public: None };
        lock(&shared.makers).insert("spotify:album:x".into(), known.clone());
        // There is no connection to ask over.
        assert_eq!(maker(&shared, "spotify:album:x").await.unwrap(), known);
    }

    #[tokio::test]
    async fn a_page_is_peeked_at_without_a_connection_and_an_artists_releases_are_saved() {
        let shared = Arc::new(Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50));
        let id = format!("spotify:artist:peek{}", std::process::id());
        assert!(cache::albums(&id).is_none() && known_maker(&shared, &id).is_none());
        let album = Album { id: "spotify:album:x".into(), name: "One".into(), cover: "c".into(), year: 1999, kind: "ep".into(), songs: 4 };
        keep_albums(&shared, &id, "photo".into(), vec![album.clone()]);
        assert_eq!(cache::albums(&id), Some(("photo".into(), vec![album])));
        // Returns at once, where asking Spotify would wait for a connection.
        tokio::time::timeout(std::time::Duration::from_secs(5), ahead::guess(shared.clone(), id.clone())).await.unwrap();
        let known = Maker { by: "Ann".into(), year: 1999, ..Default::default() };
        lock(&shared.makers).insert("spotify:album:y".into(), known.clone());
        assert_eq!(known_maker(&shared, "spotify:album:y"), Some(known));
        cache::save_tunes(&[crate::protocol::Tune::Gapless(false), crate::protocol::Tune::CrossfadeFor(7)]);
        assert_eq!(cache::tunes().unwrap(), [crate::protocol::Tune::Gapless(false), crate::protocol::Tune::CrossfadeFor(7)]);
    }

    /// Without a connection, so all of it is from what is kept.
    #[tokio::test(start_paused = true)]
    async fn whether_a_playlist_is_public_is_told_with_its_maker_and_asked_once() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let id = "spotify:playlist:37i9dQZF1E8NOzUOZDpgOW";
        let by = |owner: &str, mine, public| Playlist { id: id.into(), owner: owner.into(), mine, public, ..Default::default() };
        assert_eq!(public(&shared, id, &by("me", true, Some(false))).await, Some(false));
        assert_eq!(public(&shared, id, &by("spotify", false, None)).await, None);
        // It can't be asked now, so the name waits no longer than this, and it is asked the next time.
        let began = tokio::time::Instant::now();
        assert_eq!(public(&shared, id, &by("ann", false, None)).await, None);
        assert!(began.elapsed() <= PUBLIC_IN + std::time::Duration::from_millis(10) && known_public(&shared, id).is_none());
        for said in [Some(true), Some(false), None] {
            lock(&shared.makers).insert(id.into(), Maker { public: said, ..Default::default() });
            let began = tokio::time::Instant::now();
            assert_eq!(public(&shared, id, &by("ann", false, None)).await, said);
            assert!(began.elapsed().is_zero());
        }
        // A guess never asks, so it says nothing of a page that would still have to: opened, that is asked about whole.
        lock(&shared.makers).clear();
        lock(&shared.makers).insert("user ann".into(), Maker { by: "Ann".into(), ..Default::default() });
        cache::save_playlists(&[by("ann", false, None)]);
        assert_eq!(known_maker(&shared, id), None);
        lock(&shared.makers).insert(id.into(), Maker { public: Some(true), ..Default::default() });
        let told = Maker { by: "Ann".into(), by_uri: "spotify:user:ann".into(), public: Some(true), ..Default::default() };
        assert_eq!(known_maker(&shared, id), Some(told.clone()));
        assert_eq!(maker(&shared, id).await.unwrap(), told);
        // One nobody could say of is asked about again in the next run, and one that was told isn't.
        lock(&shared.makers).insert("spotify:playlist:odd".into(), Maker::default());
        cache::save_makers(&lock(&shared.makers));
        let kept = cache::makers();
        assert!(kept[id].public == Some(true) && kept.contains_key("user ann") && !kept.contains_key("spotify:playlist:odd"));
    }

    /// What was read before a change made here is older than that, whether the change is done by then or still under way.
    #[tokio::test]
    async fn what_was_read_before_a_change_made_here_is_neither_saved_nor_shown() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let session = Session::new(Default::default(), None);
        let uris: Vec<String> = ["a", "b"].map(|n| format!("spotify:track:{n:1>22}")).to_vec();
        let mut songs = crate::songs::Known::default();
        for uri in &uris {
            songs.learn(Song { uri: uri.clone(), title: "T".into(), explicit: Some(false), ..Default::default() });
            lock(&shared.songs).learn(Song { uri: uri.clone(), title: "T".into(), explicit: Some(false), ..Default::default() });
        }
        let listed = || library::Listed {
            name: "Old".into(),
            uris: uris.clone(),
            rows: Some(library::Rows { revision: vec![1], name: "Old".into(), uris: uris.iter().collect() }),
        };
        let count = |id: &str| cache::addresses(id).map(|a| a.len());
        let page = format!("spotify:playlist:guard{}", std::process::id());
        for id in [page.as_str(), "liked"] {
            // As it stands here: one song.
            cache::save_list(id, "New", &uris[..1], &songs.written(&uris[..1]));
            let then = ahead::now_is(&shared, id);
            ahead::change_begins(&shared, id);
            for done in [false, true] {
                if done {
                    ahead::change_ends(&shared, id);
                }
                assert!(!take_page(&shared, id, then, listed(), &songs, None, true));
                assert!(!take_shown(&shared, &session, id, then, listed(), "mark".into()).await);
                assert_eq!((count(id), cache::rows(id).is_some(), lock(&shared.rows).contains_key(id)), (Some(1), false, false));
            }
            // One that began while it was under way is as old, and one after it isn't.
            let then = ahead::now_is(&shared, id);
            ahead::change_begins(&shared, id);
            ahead::change_ends(&shared, id);
            assert!(!take_page(&shared, id, then, listed(), &songs, None, false));
            assert!(take_shown(&shared, &session, id, ahead::now_is(&shared, id), listed(), "mark".into()).await);
            assert_eq!(count(id), Some(2));
        }
        assert_eq!(*lock(&shared.known.likes), "mark");
        // Changed elsewhere while it was read, it shows and is read once more.
        let told = ahead::told(&shared, &page);
        ahead::list_changed(&shared, &page);
        assert!(take_page(&shared, &page, ahead::now_is(&shared, &page), listed(), &songs, None, false));
        assert!(!ahead::saved_since(&shared, &page, told) && cache::in_doubt(&page));
    }

    #[test]
    fn a_deleted_playlist_leaves_home_and_comes_back_where_it_was() {
        use crate::protocol::{Play, Shelf, Thing};
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let thing = |id: &str| Thing { id: id.into(), ..Default::default() };
        let play = |id: &str, at, started| Play { thing: thing(id), at, times: 1, started };
        let plays = [play("p", 9, true), play("q", 8, true), play("p", 7, false)];
        let shelves = [
            Shelf { key: "a".into(), title: String::new(), things: ["x", "p", "y"].map(thing).to_vec() },
            Shelf { key: "b".into(), title: String::new(), things: vec![thing("p")] },
        ];
        cache::save_plays(&plays);
        cache::save_home(&shelves);
        drop_thing(&shared, "p");
        assert_eq!(cache::plays(), plays[1..2]);
        assert_eq!(cache::home().unwrap().iter().map(|s| s.things.len()).collect::<Vec<_>>(), [2, 0]);
        // Taken off once more, there is nothing of it left to remember, and what was is kept.
        drop_thing(&shared, "p");
        bring_thing(&shared, "p");
        assert_eq!((cache::plays(), cache::home().unwrap()), (plays.to_vec(), shelves.to_vec()));
    }

    #[tokio::test]
    async fn the_saved_liked_songs_follow_a_heart_unless_a_song_is_unknown() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let uris: Vec<String> = ["a", "b", "c"].map(|n| format!("spotify:track:{n:0>22}")).to_vec();
        for uri in &uris {
            lock(&shared.songs).learn(Song { uri: uri.clone(), title: "T".into(), explicit: Some(false), ..Default::default() });
        }
        let songs = lock(&shared.songs).written(&uris[..2]);
        cache::save_list("liked", "Liked Songs", &uris[..2], &songs);
        let saved = || cache::addresses("liked").unwrap().songs().collect::<Vec<_>>();
        save_likes(&shared, &uris[2..3], true).await;
        assert_eq!(saved(), [&uris[2], &uris[0], &uris[1]].map(String::clone));
        save_likes(&shared, &uris[..1], false).await;
        assert_eq!(saved(), [&uris[2], &uris[1]].map(String::clone));
        assert!(!shared.known.unsaved.load(SeqCst));
        save_likes(&shared, &["spotify:track:0000000000000000000009".into()], true).await;
        assert!(shared.known.unsaved.load(SeqCst) && saved().len() == 2);
    }

    #[test]
    fn a_playlist_saved_without_its_owner_has_none() {
        let saved = |json: &str| Some(serde_json::from_str(json).unwrap());
        assert_eq!(owned(saved(r#"[{"id":"p","name":"","cover":"","owner":"ann"}]"#), "p").unwrap().owner, "ann");
        assert_eq!(owned(saved(r#"[{"id":"p","name":"","cover":"","mine":true}]"#), "p"), None);
        assert_eq!(owned(None, "p"), None);
    }

    #[test]
    fn songs_are_asked_for_once_and_dropped_ones_stay_out() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let uris: Vec<String> = ["a", "b", "a", "gone", "late"].map(String::from).into();
        let missing = unknown(&shared, &uris);
        assert_eq!(missing, ["a", "b", "gone", "late"]);
        let song = |uri: &str| Song { uri: uri.into(), title: uri.to_uppercase(), explicit: Some(false), ..Default::default() };
        remember(&shared, &uris, missing, vec![song("b"), song("a")], &["late".to_string()].into());
        assert_eq!(known(&shared, &uris).iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["A", "B", "A"]);
        // One Spotify had trouble with is asked for again; one it no longer has isn't.
        assert_eq!(unknown(&shared, &uris), ["late"]);
        // Nor is one from a library saved before songs said whether they are explicit.
        lock(&shared.songs).learn(Song { uri: "old".into(), title: "Old".into(), ..Default::default() });
        let uris = ["old".to_string()];
        remember(&shared, &uris, unknown(&shared, &uris), Vec::new(), &Default::default());
        assert!(unknown(&shared, &uris).is_empty() && known(&shared, &uris)[0].title == "Old");
    }
}
