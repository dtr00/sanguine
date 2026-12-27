//! Spotify's own search, asked for the way its desktop app does: the best match, and what there is of each kind.
//! Its answer is large, 170 kB for 10 of each, so only what the window shows is taken from it as it is read.

use std::sync::{Arc, Mutex};

use librespot_core::http_client::HttpClient;
use serde::{Deserialize, Deserializer};
use serde_json::json;

use crate::library::Fail;
use crate::protocol::{Part, Song, Tell, Thing, Top};
use crate::{Shared, budget, desktop, lock, net, tell};

const QUESTION: (&str, &str) = ("searchDesktop", "eef7cc54888d91bdd6802623477873caa3948ae173a0c34fd86827b267e94c03");

/// How many of each kind are asked for at first: a row of the widest page has 7. The more are asked for, the longer
/// Spotify takes.
const FIRST: u32 = 10;

/// How many come after those, once all of a kind are looked at.
const MORE: u32 = 30;

/// How long each of two tries may take. An answer takes 0.5 to 1.2 seconds, and the window gives up after 8.
const TRIES: [std::time::Duration; 2] = [std::time::Duration::from_secs(3), std::time::Duration::from_secs(4)];

/// The searches under way, of which only the newest of each part counts.
#[derive(Default)]
pub struct Searches {
    pub songs: Turn,
    pub rest: Turn,
    /// The words last searched for, with all the songs that were found, of which only the first were sent.
    kept: Mutex<(String, Vec<String>)>,
}

impl Searches {
    pub fn keep(&self, q: &str, uris: Vec<String>) {
        *lock(&self.kept) = (q.into(), uris);
    }

    pub fn kept(&self, q: &str) -> Option<Vec<String>> {
        let kept = lock(&self.kept);
        (kept.0 == q).then(|| kept.1.clone())
    }

    /// `uris` and after them what else the search for `q` found, so that the music goes on through all of it.
    pub fn with_the_rest(&self, q: &str, mut uris: Vec<String>) -> Vec<String> {
        for uri in self.kept(q).unwrap_or_default() {
            if !uris.contains(&uri) {
                uris.push(uri);
            }
        }
        uris
    }
}

/// Counts the requests of one part, so that a newer one ends the one under way.
pub struct Turn(tokio::sync::watch::Sender<u64>);

impl Default for Turn {
    fn default() -> Self {
        Turn(tokio::sync::watch::channel(0).0)
    }
}

impl Turn {
    /// The number of a new request. Any before it is over.
    pub fn take(&self) -> u64 {
        self.0.send_modify(|n| *n += 1);
        *self.0.borrow()
    }

    /// What `work` comes to, or nothing as soon as there is a newer request than `mine`. The work is dropped then, which
    /// calls off what it is asking Spotify.
    pub async fn unless_newer<T>(&self, mine: u64, work: impl Future<Output = T>) -> Option<T> {
        let mut turn = self.0.subscribe();
        tokio::select! {
            biased;
            _ = turn.wait_for(|n| *n != mine) => None,
            done = work => Some(done),
        }
    }
}

/// Signs in to the servers a search goes to and connects to them, which the first search would otherwise wait for.
pub async fn warm(shared: Arc<Shared>) {
    let Some(session) = shared.session().filter(|s| !s.is_invalid()) else { return };
    let songs = async {
        let base = session.spclient().base_url().await.map_err(Fail::from)?;
        net::send(&session, "HEAD", &format!("{base}/"), &[], Vec::new()).await
    };
    let tokens = async {
        let _ = session.login5().auth_token().await;
        let _ = session.spclient().client_token().await;
    };
    // Nothing is lost when any of it fails: the search does it again.
    budget::as_guess(async {
        if budget::may(budget::For::Pointed) == Ok(()) {
            let _ = tokio::join!(tokens, songs, net::send(&session, "HEAD", desktop::HOST, &[], Vec::new()));
        }
    })
    .await;
}

async fn ask(shared: &Shared, q: &str, from: u32, most: u32) -> Result<Found, Fail> {
    let session = shared.session_soon().await.ok_or("no connection to Spotify")?;
    let about = json!({
        "searchTerm": q, "offset": from, "limit": most, "numberOfTopResults": 5, "includeAudiobooks": false, "includeArtistHasConcertsField": false,
        "includeLocalConcertsField": false, "includePreReleases": false, "includeAlbumPreReleases": false, "includeAuthors": false, "includeEpisodeContentRatingsV2": false,
    });
    let (session, about) = (&session, &about);
    twice(TRIES, |again| async move {
        // A connection kept open can have died without a word, after sleep or on another network, and every request over
        // it only waits. The second try makes its own.
        let own = again.then(|| HttpClient::new(session.config().proxy.as_ref()));
        let reply = desktop::ask_by(session, own.as_ref().unwrap_or(session.http_client()), QUESTION, about.clone()).await?;
        sorted(reply).ok_or_else(|| Fail::from("nothing in the answer"))
    })
    .await
}

/// What `what` comes to, tried again when it fails or takes too long. It is told whether it is the second try.
async fn twice<T, F: Future<Output = Result<T, Fail>>>([first, second]: [std::time::Duration; 2], what: impl Fn(bool) -> F) -> Result<T, Fail> {
    match tokio::time::timeout(first, what(false)).await {
        Ok(Ok(got)) => return Ok(got),
        Ok(Err(e)) => log::debug!("asking again: {e}"),
        Err(_) => log::debug!("asking again: no answer in time"),
    }
    tokio::time::timeout(second, what(true)).await?
}

/// Shows more of each kind than `find` did.
pub async fn more(shared: Arc<Shared>, q: String) {
    let (found, done) = match ask(&shared, &q, FIRST, MORE).await {
        Ok(found) => (found, true),
        Err(e) => {
            log::warn!("find more: {e}");
            (Found::default(), false)
        }
    };
    tell(Tell::FoundMore { q, artists: found.artists, albums: found.albums, playlists: found.playlists, done });
}

/// Shows what search number `mine` found, unless there is another before it is done.
pub async fn find(shared: Arc<Shared>, q: String, mine: u64) {
    let Some(found) = shared.searches.rest.unless_newer(mine, ask(&shared, &q, 0, FIRST)).await else { return };
    tell(match found {
        Ok(Found { top, songs, artists, albums, playlists }) => Tell::Found { q, top, songs, artists, albums, playlists },
        Err(e) => {
            log::warn!("find: {e}");
            Tell::SearchFailed { q, part: Part::Rest, why: "" }
        }
    });
}

#[derive(Debug, Default, PartialEq)]
struct Found {
    top: Top,
    songs: Vec<Song>,
    artists: Vec<Thing>,
    albums: Vec<Thing>,
    playlists: Vec<Thing>,
}

/// What the window shows of the answer, or nothing when it has no results in it at all, not even an empty list.
/// A song that is the best match is among the songs too.
fn sorted(reply: Reply) -> Option<Found> {
    let all = reply.data.search?;
    let things = |hits: List<Hit>| hits.items.into_iter().filter_map(|h| h.data.top()).map(|t| t.thing).collect();
    let mut songs: Vec<Song> = all.songs.items.into_iter().filter_map(|h| h.item.data.song()).collect();
    let mut top = Top::default();
    for item in all.top.items {
        let data = item.item.data;
        if let Some(song) = data.song() {
            top.thing = Thing { id: song.uri.clone(), name: song.title.clone(), by: song.artist.clone(), cover: song.cover.clone(), ..Default::default() };
            if !songs.iter().any(|s| s.uri == song.uri) {
                songs.insert(0, song);
            }
            break;
        }
        if let Some(found) = data.top() {
            top = found;
            break;
        }
    }
    Some(Found { top, songs, artists: things(all.artists), albums: things(all.albums), playlists: things(all.playlists) })
}

/// Spotify writes `null` for some of what it leaves out.
pub fn or_none<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(from: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(from)?.unwrap_or_default())
}

/// The parts of the answer that are read, each of which can be missing. Everything else is passed over unread.
macro_rules! parts {
    ($($name:ident { $($(#[$key:meta])? $field:ident: $kind:ty,)* })*) => { $(
        #[derive(Default, Deserialize)]
        #[serde(default, rename_all = "camelCase")]
        struct $name { $($(#[$key])? #[serde(deserialize_with = "or_none")] $field: $kind,)* }
    )* };
}

parts! {
    Reply { data: Data, }
    Hit { data: Item, }
    SongHit { item: Hit, }
    Item {
        #[serde(rename = "__typename")] kind: String,
        uri: String,
        name: String,
        profile: Profile,
        visuals: Visuals,
        artists: List<Artist>,
        cover_art: Picture,
        date: Date,
        #[serde(rename = "type")] release: String,
        images: List<Picture>,
        #[serde(rename = "ownerV2")] owner: Owner,
        album_of_track: Album,
        duration: Duration,
        content_rating: Rating,
    }
    Profile { name: String, }
    Visuals { avatar_image: Picture, }
    Artist { uri: String, profile: Profile, }
    Date { year: i32, }
    Owner { data: Profile, }
    Album { uri: String, name: String, cover_art: Picture, }
    Duration { total_milliseconds: u32, }
    Rating { label: String, }
    Picture { sources: Vec<Source>, }
    Source { url: String, height: u64, }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Data {
    #[serde(rename = "searchV2")]
    search: Option<Results>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Results {
    #[serde(rename = "topResultsV2", deserialize_with = "or_none")]
    top: Best,
    #[serde(rename = "tracksV2", deserialize_with = "or_none")]
    songs: List<SongHit>,
    #[serde(deserialize_with = "or_none")]
    artists: List<Hit>,
    #[serde(rename = "albumsV2", deserialize_with = "or_none")]
    albums: List<Hit>,
    #[serde(deserialize_with = "or_none")]
    playlists: List<Hit>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Best {
    #[serde(rename = "itemsV2", deserialize_with = "or_none")]
    items: Vec<SongHit>,
}

#[derive(Deserialize)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
struct List<T> {
    #[serde(default = "Vec::new", deserialize_with = "or_none")]
    items: Vec<T>,
}

impl<T> Default for List<T> {
    fn default() -> Self {
        List { items: Vec::new() }
    }
}

impl Item {
    /// The song it is, if it is one that can be shown.
    fn song(&self) -> Option<Song> {
        (self.kind == "Track" && !self.uri.is_empty() && !self.name.is_empty()).then(|| Song {
            uri: self.uri.clone(),
            title: self.name.clone(),
            artist: self.artists.names(),
            artist_uri: self.artists.items.first().map(|a| a.uri.clone()).unwrap_or_default(),
            album: self.album_of_track.name.clone(),
            album_uri: self.album_of_track.uri.clone(),
            cover: self.album_of_track.cover_art.url(),
            ms: self.duration.total_milliseconds,
            explicit: Some(self.content_rating.label == "EXPLICIT"),
        })
    }

    /// The artist, album or playlist it is. Podcasts, people, genres and what is gone are none.
    fn top(&self) -> Option<Top> {
        let (name, by, cover) = match self.kind.as_str() {
            "Artist" => (&self.profile.name, "Artist".into(), self.visuals.avatar_image.url()),
            "Album" => (&self.name, self.artists.names(), self.cover_art.url()),
            "Playlist" => (&self.name, self.owner.data.name.clone(), self.images.items.first().map(Picture::url).unwrap_or_default()),
            _ => return None,
        };
        let by_uri = if self.kind == "Album" { self.artists.items.first().map(|a| a.uri.clone()).unwrap_or_default() } else { String::new() };
        let thing = Thing { id: self.uri.clone(), name: name.clone(), by, by_uri, cover };
        (!thing.id.is_empty() && !thing.name.is_empty()).then(|| Top { thing, year: self.date.year, kind: self.release.to_ascii_lowercase() })
    }
}

impl List<Artist> {
    fn names(&self) -> String {
        self.items.iter().map(|a| a.profile.name.as_str()).filter(|n| !n.is_empty()).collect::<Vec<_>>().join(", ")
    }
}

impl Picture {
    /// The one nearest the size covers are shown at. Playlists have only one, and no size with it.
    fn url(&self) -> String {
        self.sources.iter().min_by_key(|s| if s.height == 0 { 0 } else { s.height.abs_diff(300) }).map(|s| s.url.clone()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn read(reply: &Value) -> Option<Found> {
        sorted(serde_json::from_str(&reply.to_string()).ok()?)
    }

    fn results(of: Value) -> Value {
        json!({ "data": { "searchV2": of }, "extensions": {} })
    }

    fn pictures() -> Value {
        json!({ "sources": [{ "height": 640, "url": "big" }, { "height": 300, "url": "right" }, { "height": 64, "url": "small" }] })
    }

    fn song(id: &str) -> Value {
        json!({ "__typename": "Track", "uri": format!("spotify:track:{id}"), "name": format!("Song {id}"), "duration": { "totalMilliseconds": 61_000 }, "contentRating": { "label": "EXPLICIT" },
            "artists": { "items": [{ "uri": "spotify:artist:a", "profile": { "name": "Ann" } }, { "uri": "spotify:artist:b", "profile": { "name": "Bob" } }] },
            "albumOfTrack": { "uri": "spotify:album:x", "name": "One", "coverArt": pictures() } })
    }

    fn artist() -> Value {
        json!({ "__typename": "Artist", "uri": "spotify:artist:a", "profile": { "name": "Ann" }, "visuals": { "avatarImage": pictures() } })
    }

    fn album() -> Value {
        json!({ "__typename": "Album", "uri": "spotify:album:x", "name": "One", "type": "EP", "date": { "year": 1999 }, "artists": { "items": [{ "profile": { "name": "Ann" } }] }, "coverArt": pictures() })
    }

    fn playlist() -> Value {
        json!({ "__typename": "Playlist", "uri": "spotify:playlist:p", "name": "Mix", "images": { "items": [{ "sources": [{ "height": null, "url": "only" }] }] }, "ownerV2": { "data": { "name": "Bob", "uri": "spotify:user:bob" } } })
    }

    fn on_top(items: &[Value]) -> Found {
        let items: Vec<Value> = items.iter().map(|data| json!({ "item": { "data": data } })).collect();
        read(&results(json!({ "topResultsV2": { "itemsV2": items } }))).unwrap()
    }

    /// What is asked of Spotify for words that were overtaken is called off at once, and never answered.
    #[tokio::test]
    async fn only_the_newest_search_is_carried_on_with() {
        struct Asked(Arc<Mutex<u32>>);
        impl Drop for Asked {
            fn drop(&mut self) {
                *lock(&self.0) -= 1;
            }
        }
        let (turn, open) = (Arc::new(Turn::default()), Arc::new(Mutex::new(0)));
        let start = |mine: u64| {
            let (turn, open) = (turn.clone(), open.clone());
            tokio::spawn(async move {
                turn.unless_newer(mine, async {
                    *lock(&open) += 1;
                    let _asked = Asked(open.clone());
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    mine
                })
                .await
            })
        };
        let first = start(turn.take());
        tokio::task::yield_now().await;
        assert_eq!(*lock(&open), 1);
        let second = start(turn.take());
        assert_eq!(first.await.unwrap(), None);
        assert_eq!(*lock(&open), 1);
        assert_eq!(second.await.unwrap(), Some(2));
        // One that was overtaken before it began asks nothing.
        let (old, new) = (turn.take(), turn.take());
        assert_eq!((start(old).await.unwrap(), start(new).await.unwrap()), (None, Some(4)));
    }

    /// The songs beside it are tried again too, so without this they would come and the best match never.
    #[tokio::test]
    async fn a_search_that_fails_or_hangs_is_tried_once_more() {
        let short = [std::time::Duration::from_millis(20); 2];
        let tries = Mutex::new(Vec::new());
        let on = |again: bool, first: Result<u32, Fail>, hangs: bool| {
            lock(&tries).push(again);
            async move {
                if again {
                    return Ok(2);
                }
                if hangs {
                    std::future::pending::<()>().await;
                }
                first
            }
        };
        assert_eq!(twice(short, |again| on(again, Ok(1), false)).await.unwrap(), 1);
        assert_eq!(twice(short, |again| on(again, Err("no".into()), false)).await.unwrap(), 2);
        assert_eq!(twice(short, |again| on(again, Ok(1), true)).await.unwrap(), 2);
        assert_eq!(*lock(&tries), [false, false, true, false, true]);
        // One that never answers comes to an end.
        assert!(twice(short, |_| std::future::pending::<Result<u32, Fail>>()).await.is_err());
    }

    #[test]
    fn music_from_a_search_goes_on_through_all_that_was_found() {
        let searches = Searches::default();
        let list = |of: &str| of.chars().map(String::from).collect::<Vec<_>>();
        searches.keep("w", list("abcd"));
        assert_eq!(searches.with_the_rest("w", list("xba")), list("xbacd"));
        assert_eq!(searches.with_the_rest("other", list("xba")), list("xba"));
        assert_eq!((searches.kept("w"), searches.kept("other")), (Some(list("abcd")), None));
    }

    #[test]
    fn each_kind_can_be_the_best_match() {
        let thing =
            |id: &str, name: &str, by: &str, cover: &str| Thing { id: id.into(), name: name.into(), by: by.into(), cover: cover.into(), ..Default::default() };
        assert_eq!(on_top(&[artist()]).top, Top { thing: thing("spotify:artist:a", "Ann", "Artist", "right"), ..Default::default() });
        assert_eq!(on_top(&[album()]).top, Top { thing: thing("spotify:album:x", "One", "Ann", "right"), year: 1999, kind: "ep".into() });
        assert_eq!(on_top(&[playlist()]).top, Top { thing: thing("spotify:playlist:p", "Mix", "Bob", "only"), ..Default::default() });
        // A song's details come with the songs, whether or not it is among them already.
        let found = on_top(&[song("1")]);
        assert_eq!((found.top.thing, found.songs.len()), (thing("spotify:track:1", "Song 1", "Ann, Bob", "right"), 1));
        assert_eq!(
            found.songs[0],
            Song {
                uri: "spotify:track:1".into(),
                title: "Song 1".into(),
                artist: "Ann, Bob".into(),
                artist_uri: "spotify:artist:a".into(),
                album: "One".into(),
                album_uri: "spotify:album:x".into(),
                cover: "right".into(),
                ms: 61_000,
                explicit: Some(true),
            }
        );
    }

    #[test]
    fn what_is_no_music_gives_its_place_to_the_next() {
        let podcast = json!({ "__typename": "Podcast", "uri": "spotify:show:s", "name": "Talk" });
        let person = json!({ "__typename": "User", "uri": "spotify:user:u", "name": "Ann" });
        // Between them Spotify puts a group of others, which has no `data`.
        let items = json!([{ "item": { "data": podcast } }, { "item": { "__typename": "SearchSectionEntity" } }, {}, { "item": { "data": person } }, { "item": { "data": album() } }]);
        assert_eq!(read(&results(json!({ "topResultsV2": { "itemsV2": items } }))).unwrap().top.thing.name, "One");
        assert_eq!(on_top(&[podcast, person]).top, Top::default());
    }

    #[test]
    fn every_kind_is_read_in_spotifys_order() {
        let gone = json!({ "__typename": "NotFound" });
        let hits = |items: &[Value]| json!({ "totalCount": 9, "items": items.iter().map(|d| json!({ "data": d })).collect::<Vec<_>>() });
        let songs = json!({ "items": [{ "item": { "data": song("2") } }, { "item": { "data": gone } }, { "item": { "data": song("1") } }] });
        let top = json!({ "itemsV2": [{ "item": { "data": song("1") } }] });
        let found = read(&results(json!({ "topResultsV2": top, "tracksV2": songs, "artists": hits(&[artist()]), "albumsV2": hits(&[album(), gone.clone()]), "playlists": hits(&[gone, playlist()]) }))).unwrap();
        assert_eq!(found.songs.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["Song 2", "Song 1"]);
        assert_eq!(
            [&found.artists, &found.albums, &found.playlists].map(|l| l.iter().map(|t| t.name.as_str()).collect::<Vec<_>>()),
            [["Ann"], ["One"], ["Mix"]]
        );
    }

    #[test]
    fn whatever_is_missing_is_left_out() {
        // Every field gone, or `null`, one after another and all together.
        for whole in [song("1"), artist(), album(), playlist()] {
            for key in whole.as_object().unwrap().keys() {
                let (mut less, mut null) = (whole.clone(), whole.clone());
                less.as_object_mut().unwrap().remove(key);
                null[key] = Value::Null;
                assert_eq!(on_top(&[less]), on_top(&[null]), "{key}");
            }
            // One without a name or an address can't be shown.
            for key in ["uri", "name", "profile"] {
                if whole.get(key).is_some() {
                    let mut less = whole.clone();
                    less.as_object_mut().unwrap().remove(key);
                    assert_eq!(on_top(&[less]).top, Top::default(), "{key}");
                }
            }
            on_top(&[json!({ "__typename": whole["__typename"] })]);
        }
        assert_eq!(
            read(&results(json!({ "topResultsV2": null, "tracksV2": { "items": null }, "artists": {}, "albumsV2": { "items": [{ "data": null }, {}] } }))),
            Some(Found::default())
        );
    }

    #[test]
    fn an_answer_of_another_shape_is_none() {
        for other in [
            json!({ "errors": [{ "message": "PersistedQueryNotFound" }] }),
            json!({ "data": null }),
            json!({ "data": { "searchV2": null } }),
            json!([1]),
            results(json!("words")),
            results(json!({ "artists": [1, 2] })),
        ] {
            assert_eq!(read(&other), None, "{other}");
        }
    }

    /// Most of the answer is colours and sizes nobody looks at, which take no memory.
    #[test]
    fn only_what_is_shown_is_kept_while_reading() {
        let colours = json!(vec![json!({ "red": 1, "green": 2, "blue": 3, "alpha": 255 }); 60]);
        let album = |i: usize| json!({ "data": { "__typename": "Album", "uri": format!("spotify:album:{i}"), "name": "One", "visualIdentity": colours, "coverArt": pictures() } });
        let text = results(json!({ "albumsV2": { "items": (0..100).map(album).collect::<Vec<_>>() } })).to_string();
        let (found, kept, most) = crate::counted::cost(|| sorted(serde_json::from_str(&text).unwrap()).unwrap());
        assert_eq!(found.albums.len(), 100);
        assert!(most < text.len() as isize / 3 && kept < 60_000, "{} read, {kept} kept, {most} at once", text.len());
    }
}
