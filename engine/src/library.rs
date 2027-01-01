//! Reads playlists, songs and search results over the signed-in session, the way Spotify's own
//! apps do. Song details are asked for in batches of up to 200.

use std::collections::{HashMap, HashSet};

use librespot_core::http_client::HttpClientError;
use librespot_core::{Session, SpotifyId, SpotifyUri};
use librespot_protocol::extended_metadata::{BatchedEntityRequest, EntityRequest, ExtensionQuery};
use librespot_protocol::extension_kind::ExtensionKind;
use librespot_protocol::metadata::{self, album::Type, image::Size};
use librespot_protocol::playlist_permission::{Permission, PermissionLevel};
use librespot_protocol::playlist4_external::{
    Add, ChangeInfo, CreateListReply, Delta, Item, ListAttributeKind, ListAttributes, ListAttributesPartialState, ListChanges, Mov, Op, OpList,
    RegisterPlaylistImageRequest, RegisterPlaylistImageResponse, Rem, SelectedListContent, UpdateListAttributes, op,
};
use protobuf::{Enum as _, EnumOrUnknown, Message as _};

use crate::protocol::{Album, Maker, Me, Playlist, Song, Thing};
use crate::{budget, net, now_ms};

pub type Fail = Box<dyn std::error::Error + Send + Sync>;

const IMAGES: &str = "https://i.scdn.co/image/";
const ROWS: usize = 500;
/// Songs whose details are asked for at once.
pub const BATCH: usize = 200;

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A picture as Spotify names it: a web address, an image URI or a bare id.
pub fn image_url(name: &str) -> String {
    if name.starts_with("https://") {
        return name.into();
    }
    let id = name.strip_prefix("spotify:image:").unwrap_or(name);
    if !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()) { format!("{IMAGES}{id}") } else { String::new() }
}

fn playlist_cover(a: &ListAttributes) -> String {
    let sized = |want: &str| a.picture_size.iter().find(|p| p.target_name() == want).map(|p| image_url(p.url()));
    if let Some(url) = sized("default").or_else(|| sized("large")).filter(|url| !url.is_empty()) {
        return url;
    }
    if a.picture().is_empty() { String::new() } else { format!("{IMAGES}{}", hex(a.picture())) }
}

/// Waits for one answer from Spotify, but not for ever: librespot sets no limit, and a connection
/// that died quietly never answers.
pub async fn in_time<T>(request: impl Future<Output = Result<T, librespot_core::Error>>) -> Result<T, librespot_core::Error> {
    let answer = tokio::time::timeout(std::time::Duration::from_secs(20), request).await;
    answer.unwrap_or_else(|_| Err(librespot_core::Error::deadline_exceeded("Spotify didn't answer in time")))
}

/// One request to Spotify, counted, and not made when it is a guess that has to stop. Hears when Spotify wants fewer.
pub async fn asked<T>(request: impl Future<Output = Result<T, librespot_core::Error>>) -> Result<T, librespot_core::Error> {
    let answer = budget::watch(false, in_time(request)).await.unwrap_or_else(|| Err(librespot_core::Error::cancelled("no time for guesses")));
    // librespot keeps for itself how long Spotify said to wait.
    if answer.as_ref().err().and_then(status) == Some(429) {
        budget::refused(None);
    }
    answer
}

/// Reads something, trying again after a hiccup. Only for reading: librespot's own retries are
/// off, because a change whose answer was lost would be made twice.
pub async fn read<T, F: Future<Output = Result<T, Fail>>>(session: &Session, what: impl Fn() -> F) -> Result<T, Fail> {
    if budget::guessing() {
        return what().await;
    }
    for wait in [1, 3] {
        match what().await {
            Ok(got) => return Ok(got),
            Err(e) => log::debug!("reading again in {wait} s: {e}"),
        }
        // Another of Spotify's servers may do better.
        session.spclient().flush_accesspoint().await;
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    }
    what().await
}

/// The name and picture the account shows on Spotify.
pub async fn me(session: &Session) -> Result<Me, Fail> {
    let me = profile(session, &session.username()).await?;
    Ok(Me { premium: session.get_user_attribute("type").is_some_and(|t| t == "premium"), ..me })
}

async fn profile(session: &Session, user: &str) -> Result<Me, Fail> {
    let bytes = asked(session.spclient().get_user_profile(&percent(user), Some(0), Some(0))).await?;
    Ok(read_profile(&serde_json::from_slice(&bytes)?, user))
}

/// Spotify gives the account's id as the name of someone who never chose one. That is left out.
fn read_profile(profile: &serde_json::Value, user: &str) -> Me {
    let text = |key: &str| profile[key].as_str().unwrap_or_default().trim().to_string();
    Me { name: Some(text("name")).filter(|n| n != user).unwrap_or_default(), cover: image_url(&text("image_url")), ..Default::default() }
}

/// What starts someone's address. The account's id follows.
pub const USER: &str = "spotify:user:";

/// The name and picture of the account at `address`, and its public playlists.
pub async fn person(session: &Session, address: &str) -> Result<(Me, Vec<Thing>, u64), Fail> {
    let user = match address.strip_prefix(USER).ok_or("no person's address")? {
        "me" => session.username(),
        user => user.into(),
    };
    let bytes = asked(session.spclient().get_user_profile(&percent(&user), Some(200), Some(0))).await?;
    let reply = serde_json::from_slice(&bytes)?;
    let lists = public_lists(&reply);
    let total = reply["total_public_playlists_count"].as_u64().unwrap_or(0).max(lists.len() as u64);
    Ok((read_profile(&reply, &user), lists, total))
}

fn public_lists(profile: &serde_json::Value) -> Vec<Thing> {
    let lists = profile["public_playlists"].as_array().map_or(&[][..], Vec::as_slice);
    let text = |list: &serde_json::Value, key: &str| list[key].as_str().unwrap_or_default().to_string();
    lists
        .iter()
        .filter(|l| playlist_id(&text(l, "uri")).is_ok())
        .map(|l| Thing { id: text(l, "uri"), name: text(l, "name"), by: "Playlist".into(), cover: image_url(&text(l, "image_url")), ..Default::default() })
        .collect()
}

/// The picture of the person or artist at `address`, if they have one.
pub async fn face(session: &Session, address: &str) -> Result<String, Fail> {
    if let Some(user) = address.strip_prefix(USER) {
        return Ok(profile(session, user).await?.cover);
    }
    let bytes = asked(session.spclient().get_artist_metadata(&SpotifyUri::from_uri(address)?)).await?;
    Ok(photo(&metadata::Artist::parse_from_bytes(&bytes)?))
}

/// The person called `user`, as the maker of a playlist.
pub async fn owner(session: &Session, user: &str) -> Result<Maker, Fail> {
    Ok(Maker { by: profile(session, user).await?.name, ..Default::default() })
}

/// The artists of an album, its year, and which kind it is.
pub async fn album_maker(session: &Session, uri: &str) -> Result<Maker, Fail> {
    let found = details(session, &[uri.to_string()], ExtensionKind::ALBUM_V4).await?.found;
    Ok(read_album_maker(&metadata::Album::parse_from_bytes(found.get(uri).ok_or("no such album")?)?))
}

fn read_album_maker(a: &metadata::Album) -> Maker {
    Maker { by: names(&a.artist), by_uri: first_artist(&a.artist), year: a.date.year(), kind: kind_of(a, "album").into(), public: None }
}

/// Which kind of album it is, or `other` when it doesn't say.
fn kind_of(a: &metadata::Album, other: &'static str) -> &'static str {
    match a.type_.map(|t| t.enum_value_or(Type::ALBUM)) {
        Some(Type::SINGLE) => "single",
        Some(Type::EP) => "ep",
        Some(Type::COMPILATION) => "compilation",
        Some(_) => "album",
        None => other,
    }
}

fn names(artists: &[metadata::Artist]) -> String {
    artists.iter().map(|a| a.name()).collect::<Vec<_>>().join(", ")
}

fn first_artist(artists: &[metadata::Artist]) -> String {
    artists.first().and_then(|a| named("artist", a.gid())).unwrap_or_default()
}

/// The account's list of playlists: what the window shows of it, and every row as Spotify keeps it,
/// with the marks where a folder starts and ends.
pub struct Root {
    pub revision: Vec<u8>,
    pub rows: Vec<String>,
    /// In Spotify's order. Folders are opened out.
    pub playlists: Vec<Playlist>,
    /// How each of the account's own playlists stands, by its address.
    pub own: HashMap<String, Standing>,
    /// Those that show on the person's profile.
    pub public: HashSet<String>,
}

/// What the account's list of playlists says of one of them, without that one being read.
#[derive(Clone, Debug, PartialEq)]
pub struct Standing {
    pub revision: Vec<u8>,
    /// How many rows it has, songs or not.
    pub length: usize,
}

pub async fn root(session: &Session) -> Result<Root, Fail> {
    let mut root = Root { revision: Vec::new(), rows: Vec::new(), playlists: Vec::new(), own: HashMap::new(), public: HashSet::new() };
    loop {
        let bytes = asked(session.spclient().get_rootlist(root.rows.len(), Some(ROWS))).await?;
        let list = SelectedListContent::parse_from_bytes(&bytes)?;
        if root.rows.is_empty() {
            root.revision = list.revision().to_vec();
        } else if list.revision() != root.revision {
            return Err("the playlists changed while they were read".into());
        }
        let got = list.contents.items.len();
        root.rows.extend(list.contents.items.iter().map(|i| i.uri().to_string()));
        root.public.extend(list.contents.items.iter().filter(|i| i.attributes.public()).map(|i| i.uri().to_string()));
        root.playlists.extend(playlist_rows(&list, &session.username()));
        root.own.extend(standings(&list, &session.username()));
        if got == 0 || !list.contents.truncated() {
            return Ok(root);
        }
    }
}

/// The account that Spotify's own playlists belong to.
pub const SPOTIFY: &str = "spotify";

/// What Spotify calls the playlists it makes for one person.
const FOR_ONE: [&str; 6] = ["daily-mix", "discover-weekly", "release-radar", "topic-mix", "artist-mix-reader", "inspiredby-mix"];

fn playlist_rows(list: &SelectedListContent, user: &str) -> Vec<Playlist> {
    list.contents
        .items
        .iter()
        .zip(&list.contents.meta_items)
        .filter(|(item, meta)| item.uri().starts_with("spotify:playlist:") && matches!(meta.status_code(), 0 | 200))
        .map(|(item, meta)| Playlist {
            id: item.uri().into(),
            name: if meta.attributes.name().is_empty() { "Untitled playlist".into() } else { meta.attributes.name().into() },
            cover: playlist_cover(&meta.attributes),
            mine: meta.owner_username() == user,
            owner: meta.owner_username().into(),
            for_you: meta.owner_username() == SPOTIFY && FOR_ONE.contains(&meta.attributes.format()),
            // Said of its place in this library: for someone else's playlist that is the reader's profile, not the playlist.
            public: (meta.owner_username() == user).then(|| item.attributes.public()),
            shown: meta.owner_username() != user && item.attributes.public(),
            pictured: !meta.attributes.picture().is_empty(),
        })
        .collect()
}

fn standings(list: &SelectedListContent, user: &str) -> Vec<(String, Standing)> {
    let own = list.contents.items.iter().zip(&list.contents.meta_items).filter(|(_, meta)| meta.owner_username() == user && meta.has_length());
    own.map(|(item, meta)| (item.uri().into(), Standing { revision: meta.revision().to_vec(), length: meta.length().max(0) as usize })).collect()
}

/// The address of the playlist Spotify makes to go with `of`, or nothing when it has none.
pub async fn radio(session: &Session, of: &str) -> Result<Option<String>, Fail> {
    let of = SpotifyUri::from_uri(of)?;
    match asked(session.spclient().get_radio_for_track(&of)).await {
        Ok(bytes) => Ok(read_radio(&serde_json::from_slice(&bytes)?)),
        Err(e) if status(&e) == Some(404) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn read_radio(reply: &serde_json::Value) -> Option<String> {
    let uri = reply["mediaItems"][0]["uri"].as_str()?;
    playlist_id(uri).ok().map(|_| uri.into())
}

/// What Spotify says of a playlist itself, without its songs.
async fn head(session: &Session, id: &SpotifyId) -> Result<SelectedListContent, Fail> {
    let bytes = asked(session.spclient().get_playlist_range(id, 0, 0)).await?;
    Ok(SelectedListContent::parse_from_bytes(&bytes)?)
}

/// What a playlist is called, its picture and whose it is, whether or not it is in the library.
pub async fn about(session: &Session, id: &str) -> Result<Playlist, Fail> {
    Ok(read_about(&head(session, &playlist_id(id)?).await?, id, &session.username()))
}

/// What kind of playlist Spotify says it is, or nothing for an ordinary one.
pub async fn format(session: &Session, id: &str) -> Result<String, Fail> {
    Ok(head(session, &playlist_id(id)?).await?.attributes.format().into())
}

fn read_about(list: &SelectedListContent, id: &str, user: &str) -> Playlist {
    let owner = list.owner_username();
    Playlist {
        id: id.into(),
        name: list.attributes.name().into(),
        cover: playlist_cover(&list.attributes),
        mine: owner == user,
        owner: owner.into(),
        pictured: !list.attributes.picture().is_empty(),
        ..Default::default()
    }
}

/// Why it isn't known whether a playlist is public. Says nothing about which.
#[derive(Debug, PartialEq)]
pub enum Unsaid {
    Unreached,
    Refused(u16),
    Unread,
}

impl Unsaid {
    /// Whether asking again soon would bring the same.
    pub fn lasts(&self) -> bool {
        match self {
            Unsaid::Unreached => false,
            Unsaid::Refused(status) => is_no(*status),
            Unsaid::Unread => true,
        }
    }
}

impl std::fmt::Display for Unsaid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unsaid::Unreached => f.write_str("no answer"),
            Unsaid::Refused(status) => write!(f, "status {status}"),
            Unsaid::Unread => f.write_str("an answer that says neither"),
        }
    }
}

/// Whether anyone may see someone's playlist. One small request: neither the playlist nor the library says it.
pub async fn visibility(session: &Session, id: &str) -> Result<bool, Unsaid> {
    let id = playlist_id(id).map_err(|_| Unsaid::Unread)?.to_base62();
    let endpoint = format!("/playlist-permission/v1/playlist/{id}/permission/base");
    match asked(session.spclient().request(&http::Method::GET, &endpoint, None, None)).await {
        Ok(bytes) => read_visibility(&bytes).ok_or(Unsaid::Unread),
        Err(e) => Err(status(&e).map_or(Unsaid::Unreached, Unsaid::Refused)),
    }
}

/// What everyone is allowed, as protobuf or JSON.
fn read_visibility(answer: &[u8]) -> Option<bool> {
    let level = if answer.starts_with(b"{") {
        let answer: serde_json::Value = serde_json::from_slice(answer).ok()?;
        let level = answer.get("permission_level").or_else(|| answer.get("permissionLevel"))?;
        match level.as_str() {
            Some(name) => PermissionLevel::from_str(name)?,
            None => PermissionLevel::from_i32(level.as_i64()?.try_into().ok()?)?,
        }
    } else {
        Permission::parse_from_bytes(answer).ok()?.permission_level?.enum_value().ok()?
    };
    match level {
        PermissionLevel::BLOCKED => Some(false),
        PermissionLevel::VIEWER | PermissionLevel::CONTRIBUTOR => Some(true),
        PermissionLevel::UNKNOWN | PermissionLevel::MADE_FOR => None,
    }
}

/// The songs of a list, by address, and the list's name when it has one.
pub async fn list(session: &Session, id: &str) -> Result<Listed, Fail> {
    if id == "liked" {
        return Ok(Listed { name: "Liked Songs".into(), uris: liked(session).await?.0, rows: None });
    }
    if let Ok(playlist) = playlist_id(id) {
        return Ok(rows(session, &playlist).await?.listed());
    }
    Ok(Listed { name: String::new(), uris: context(session, id).await?, rows: None })
}

/// Songs a page may hold and still be loaded on a guess: what one request lists.
const SHORT: usize = ROWS;

/// The same as `list` for a page that isn't long, and nothing for one that is. One request.
pub async fn short_list(session: &Session, id: &str) -> Result<Option<Listed>, Fail> {
    if let Ok(playlist) = playlist_id(id) {
        return Ok(rows_within(session, &playlist, SHORT).await?.map(Rows::listed));
    }
    let uris = context(session, id).await?;
    Ok((uris.len() <= SHORT).then_some(Listed { name: String::new(), uris, rows: None }))
}

/// What a list holds, and for a playlist what is needed to change it.
pub struct Listed {
    pub name: String,
    pub uris: Vec<String>,
    pub rows: Option<Rows>,
}

/// A playlist as it stands: its revision, its name, and every row, songs or not.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rows {
    pub revision: Vec<u8>,
    pub name: String,
    pub uris: RowList,
}

impl Rows {
    fn listed(self) -> Listed {
        Listed { name: self.name.clone(), uris: self.uris.songs().collect(), rows: Some(self) }
    }
}

/// One row of a playlist. A song is kept as its 16 bytes rather than its whole address: every playlist opened
/// stays in memory for the run, and nearly every row is a song. Anything else, a local file or an episode,
/// keeps its address.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Row {
    Song([u8; 16]),
    Other(Box<str>),
}

const SONG: &str = "spotify:track:";

impl Row {
    pub fn new(uri: &str) -> Row {
        match uri.strip_prefix(SONG).and_then(crate::ids::id) {
            Some(id) => Row::Song(id),
            None => Row::Other(uri.into()),
        }
    }

    pub fn is_song(&self) -> bool {
        match self {
            Row::Song(_) => true,
            Row::Other(uri) => uri.starts_with(SONG),
        }
    }
}

impl std::fmt::Display for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Row::Song(id) => {
                f.write_str(SONG)?;
                f.write_str(std::str::from_utf8(&crate::ids::id_text(id)).unwrap_or_default())
            }
            Row::Other(uri) => f.write_str(uri),
        }
    }
}

impl std::fmt::Debug for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self}")
    }
}

impl serde::Serialize for Row {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Row {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Row, D::Error> {
        Ok(Row::new(&String::deserialize(from)?))
    }
}

/// Every row of a playlist, in order.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RowList(Vec<Row>);

impl RowList {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Where the `copy`-th row holding `uri` is.
    pub fn row_of(&self, uri: &str, copy: u32) -> Option<usize> {
        let row = Row::new(uri);
        self.0.iter().enumerate().filter(|(_, r)| **r == row).nth(copy as usize).map(|(i, _)| i)
    }

    /// How many rows are songs, and how many hold `uri`.
    pub fn count(&self, uri: &str) -> (usize, usize) {
        let row = Row::new(uri);
        (self.0.iter().filter(|r| r.is_song()).count(), self.0.iter().filter(|r| **r == row).count())
    }

    /// How many rows are songs, and how many of `wanted` are among them, each counted once.
    pub fn count_of(&self, wanted: &HashSet<Row>) -> (usize, usize) {
        let there: HashSet<&Row> = self.0.iter().filter(|r| wanted.contains(*r)).collect();
        (self.0.iter().filter(|r| r.is_song()).count(), there.len())
    }

    /// Those of `uris` that no row holds, each once.
    pub fn lacks(&self, uris: &[String]) -> Vec<String> {
        let mut there: HashSet<Row> = self.0.iter().cloned().collect();
        uris.iter().filter(|u| there.insert(Row::new(u))).cloned().collect()
    }

    /// The rows that hold any of `uris`.
    pub fn holding(&self, uris: &[String]) -> Vec<usize> {
        let wanted: HashSet<Row> = uris.iter().map(|u| Row::new(u)).collect();
        (0..self.len()).filter(|i| wanted.contains(&self.0[*i])).collect()
    }

    /// The places of `rows`, each named by its song and which copy of that it is.
    pub fn places(&self, rows: &[(String, u32)]) -> Option<Vec<usize>> {
        let mut at: HashMap<&Row, Vec<usize>> = HashMap::new();
        self.0.iter().enumerate().for_each(|(i, r)| at.entry(r).or_default().push(i));
        rows.iter().map(|(uri, copy)| at.get(&Row::new(uri))?.get(*copy as usize).copied()).collect()
    }

    /// The same the other way round.
    pub fn names(&self, places: &[usize]) -> Vec<(String, u32)> {
        let (mut seen, mut copies): (HashMap<&Row, u32>, Vec<u32>) = (HashMap::new(), Vec::with_capacity(self.len()));
        for row in &self.0 {
            let n = seen.entry(row).or_default();
            copies.push(*n);
            *n += 1;
        }
        places.iter().map(|i| (self.0[*i].to_string(), copies[*i])).collect()
    }

    /// What is taken out with the rows at `places`, which go up, for `put_back`.
    pub fn runs(&self, places: &[usize]) -> Vec<Run> {
        let gone: HashSet<usize> = places.iter().copied().collect();
        let stays: Vec<usize> = (0..self.len()).filter(|i| !gone.contains(i)).collect();
        let names = RowList(stays.iter().map(|i| self.0[*i].clone()).collect()).names(&(0..stays.len()).collect::<Vec<_>>());
        let mut runs: Vec<Run> = Vec::new();
        for (n, at) in places.iter().enumerate() {
            let uri = self.0[*at].to_string();
            if n > 0
                && places[n - 1] + 1 == *at
                && let Some(run) = runs.last_mut()
            {
                run.uris.push(uri);
                continue;
            }
            // All that stay before it are over by then.
            let next = stays.partition_point(|i| i < at);
            runs.push(Run { uris: vec![uri], before: names.get(next).cloned(), at: next });
        }
        runs
    }

    /// Where `runs` go in the list as it is now, each at the place it then has: before the row it was before, or if that is
    /// gone too, as far down as it was.
    pub fn put_back(&self, runs: &[Run]) -> Vec<(usize, String)> {
        let mut spots: Vec<(usize, &Run)> = runs
            .iter()
            .map(|run| {
                let next = run.before.as_ref().map(|name| self.places(std::slice::from_ref(name)).map(|p| p[0]));
                (next.map_or(self.len(), |p| p.unwrap_or(run.at.min(self.len()))), run)
            })
            .collect();
        spots.sort_by_key(|s| s.0);
        let mut out = Vec::new();
        for (spot, run) in spots {
            for uri in &run.uris {
                out.push((spot + out.len(), uri.clone()));
            }
        }
        out
    }

    /// The addresses of the rows that are songs.
    pub fn songs(&self) -> impl Iterator<Item = String> + '_ {
        self.0.iter().filter(|r| r.is_song()).map(Row::to_string)
    }
}

/// Rows that were beside each other and were taken out: the row that stays after them, if any, and how many stay before.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub uris: Vec<String>,
    before: Option<(String, u32)>,
    at: usize,
}

impl<S: AsRef<str>> FromIterator<S> for RowList {
    fn from_iter<T: IntoIterator<Item = S>>(uris: T) -> Self {
        RowList(uris.into_iter().map(|u| Row::new(u.as_ref())).collect())
    }
}

pub async fn rows(session: &Session, id: &SpotifyId) -> Result<Rows, Fail> {
    rows_within(session, id, usize::MAX).await?.ok_or_else(|| "the playlist is too long".into())
}

/// The rows of a playlist, or nothing when there are more than `most`, which takes one request to find out.
async fn rows_within(session: &Session, id: &SpotifyId, most: usize) -> Result<Option<Rows>, Fail> {
    let (mut revision, mut name, mut uris, mut from) = (Vec::new(), String::new(), RowList::default(), 0);
    loop {
        let bytes = asked(session.spclient().get_playlist_range(id, from, ROWS)).await?;
        let list = SelectedListContent::parse_from_bytes(&bytes)?;
        if from == 0 {
            (revision, name) = (list.revision().to_vec(), list.attributes.name().into());
        } else if list.revision() != revision {
            // Rows have moved between the pages, so some would be missing or there twice.
            return Err("the playlist changed while it was read".into());
        }
        let (got, length) = (list.contents.items.len(), list.length().max(0) as usize);
        if length > most {
            return Ok(None);
        }
        uris.0.extend(list.contents.items.iter().map(|i| Row::new(i.uri())));
        from += got;
        if got == 0 || from >= length {
            return Ok(Some(Rows { revision, name, uris }));
        }
    }
}

/// The revision a playlist is at.
pub async fn revision(session: &Session, id: &SpotifyId) -> Result<Vec<u8>, Fail> {
    Ok(head(session, id).await?.revision().to_vec())
}

/// One change to a playlist.
pub enum Edit {
    /// Songs added at the end.
    Add(Vec<String>),
    /// A song added just before a row, or at the end when `before` is empty or no longer there.
    Insert {
        uri: String,
        before: String,
        before_copy: u32,
    },
    /// The `copy`-th row holding `uri` taken out.
    Remove {
        uri: String,
        copy: u32,
    },
    /// A song in the playlist or not: added at the end unless it is there, or every row holding it taken out.
    Put {
        uri: String,
        on: bool,
    },
    /// Rows taken out, each named as in `Remove`.
    RemoveAll(Vec<(String, u32)>),
    /// Songs added, each at the place it is to have in the end. The places go up.
    InsertAll(Vec<(usize, String)>),
    /// A row moved to just before another, or to the end when `before` is empty.
    Move {
        uri: String,
        copy: u32,
        before: String,
        before_copy: u32,
    },
    Rename(String),
    /// The picture Spotify has under this name as the cover, or none of its own.
    Cover(Option<Vec<u8>>),
}

/// What to send Spotify for `edit`, and how the rows stand once it is done. Nothing when the edit
/// would change nothing.
pub fn plan(rows: &RowList, edit: &Edit) -> Result<Option<(Vec<Op>, RowList)>, Fail> {
    let mut after = rows.clone();
    Ok(Some(match edit {
        Edit::Add(uris) if uris.is_empty() => return Ok(None),
        Edit::Add(uris) => {
            after.0.extend(uris.iter().map(|u| Row::new(u)));
            (vec![add_op(uris, false)], after)
        }
        Edit::Insert { uri, before, before_copy } => {
            let end = rows.len();
            let at = if before.is_empty() { None } else { rows.row_of(before, *before_copy) }.unwrap_or(end);
            after.0.insert(at, Row::new(uri));
            // Added at the end and moved from there, in one change.
            let mut ops = vec![add_op(std::slice::from_ref(uri), false)];
            if at < end {
                ops.push(move_op(end, 1, at));
            }
            (ops, after)
        }
        Edit::Remove { uri, copy } => {
            let index = rows.row_of(uri, *copy).ok_or("that song is no longer in the playlist")?;
            after.0.remove(index);
            (vec![remove_op(index, uri)], after)
        }
        Edit::Put { uri, on } => {
            let row = Row::new(uri);
            // The last one first, so that none of them moves before its turn.
            let held: Vec<usize> = (0..rows.len()).rev().filter(|i| rows.0[*i] == row).collect();
            if held.is_empty() != *on {
                return Ok(None);
            }
            if *on {
                after.0.push(row);
                (vec![add_op(std::slice::from_ref(uri), false)], after)
            } else {
                after.0.retain(|r| *r != row);
                (held.into_iter().map(|i| remove_op(i, uri)).collect(), after)
            }
        }
        Edit::RemoveAll(named) => {
            let mut places = rows.places(named).ok_or("some of the songs are no longer in the playlist")?;
            places.sort_unstable();
            places.dedup();
            // The last ones first, so that none of them moves before its turn.
            let mut ops = Vec::new();
            let mut end = places.len();
            while end > 0 {
                let mut start = end - 1;
                while start > 0 && places[start - 1] + 1 == places[start] {
                    start -= 1;
                }
                let gone: Vec<String> = after.0.drain(places[start]..places[end - 1] + 1).map(|r| r.to_string()).collect();
                ops.push(remove_ops(places[start], &gone));
                end = start;
            }
            if ops.is_empty() {
                return Ok(None);
            }
            (ops, after)
        }
        Edit::InsertAll(songs) if songs.is_empty() => return Ok(None),
        Edit::InsertAll(songs) => {
            // Added at the end and moved from there, in one change.
            let mut ops = vec![add_op(&songs.iter().map(|s| s.1.clone()).collect::<Vec<_>>(), false)];
            let (mut from, mut i) = (rows.len(), 0);
            while i < songs.len() {
                let mut n = 1;
                while i + n < songs.len() && songs[i + n].0 == songs[i].0 + n {
                    n += 1;
                }
                let to = songs[i].0.min(from);
                if to < from {
                    ops.push(move_op(from, n, to));
                }
                after.0.splice(to..to, songs[i..i + n].iter().map(|s| Row::new(&s.1)));
                (from, i) = (from + n, i + n);
            }
            (ops, after)
        }
        Edit::Move { uri, copy, before, before_copy } => {
            let Some((from, to)) = journey(rows, uri, *copy, before, *before_copy)? else { return Ok(None) };
            let row = after.0.remove(from);
            after.0.insert(if to > from { to - 1 } else { to }, row);
            (vec![move_op(from, 1, to)], after)
        }
        Edit::Rename(name) => (vec![name_op(name)], after),
        Edit::Cover(picture) => (vec![cover_op(picture.as_deref())], after),
    }))
}

/// Sends one change, all of its `ops` or none, made against `revision`. Answers the playlist's new revision, or nothing when
/// Spotify doesn't say. Sent once: sent again after an answer was lost, it could be done twice.
pub async fn change(session: &Session, id: &SpotifyId, revision: &[u8], ops: Vec<Op>) -> Result<Vec<u8>, librespot_core::Error> {
    let bytes = asked(session.spclient().post_playlist_changes(id, &changes(&session.username(), revision, ops))).await?;
    Ok(SelectedListContent::parse_from_bytes(&bytes).map(|l| l.revision().to_vec()).unwrap_or_default())
}

/// Where Spotify takes the pictures of playlists.
const PICTURES_GO: &str = "https://image-upload.spotify.com/v4/playlist";

/// Spotify looked at a picture and doesn't want it.
#[derive(Debug)]
pub struct Unwanted(u16);

impl std::fmt::Display for Unwanted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the picture was turned down with {}", self.0)
    }
}

impl std::error::Error for Unwanted {}

/// Hands Spotify a JPEG for playlist `id`, and answers its name for it. The playlist stays as it is until it is changed.
pub async fn hand_over(session: &Session, id: &SpotifyId, jpeg: Vec<u8>) -> Result<Vec<u8>, Fail> {
    let headers = [("content-type", "image/jpeg"), ("accept", "application/json")];
    let (status, reply) = net::signed(session, "POST", PICTURES_GO, &headers, jpeg).await?;
    if matches!(status, 400 | 413 | 415 | 422) {
        return Err(Box::new(Unwanted(status)));
    }
    let token = upload_token(&reply).filter(|_| status == 200).ok_or_else(|| format!("handing the picture over: {status}"))?;
    let mut request = RegisterPlaylistImageRequest::new();
    request.set_upload_token(token);
    let endpoint = format!("/playlist/v2/playlist/{}/register-image", id.to_base62());
    let bytes = asked(session.spclient().request_with_protobuf(&http::Method::POST, &endpoint, None, &request)).await?;
    let picture = RegisterPlaylistImageResponse::parse_from_bytes(&bytes)?.picture().to_vec();
    if picture.is_empty() { Err("Spotify has no name for the picture".into()) } else { Ok(picture) }
}

fn upload_token(reply: &[u8]) -> Option<String> {
    let reply: serde_json::Value = serde_json::from_slice(reply).ok()?;
    reply["uploadToken"].as_str().filter(|t| !t.is_empty()).map(String::from)
}

/// Whether Spotify said that this account may not do that.
pub fn forbidden(e: &Fail) -> bool {
    e.downcast_ref::<librespot_core::Error>().and_then(status) == Some(403)
}

/// Whether Spotify turned a change down because the playlist is no longer as it was thought to be.
pub fn out_of_date(e: &librespot_core::Error) -> bool {
    // The error's kind won't do: a dropped connection is "aborted" too, and by then the change may
    // have been made.
    matches!(status(e), Some(409 | 412))
}

/// The number Spotify answered with instead of what was asked for, if it answered.
fn status(e: &librespot_core::Error) -> Option<u16> {
    let HttpClientError::StatusCode(status) = e.error.downcast_ref::<HttpClientError>()?;
    Some(status.as_u16())
}

/// Whether `status` says no, and not that it may be yes in a moment.
fn is_no(status: u16) -> bool {
    matches!(status, 400..500) && !matches!(status, 401 | 408 | 429)
}

/// Whether Spotify's answer was a plain no, as for a page that is gone. Asking for others is as good as before then.
pub fn said_no(e: &Fail) -> bool {
    e.downcast_ref::<librespot_core::Error>().and_then(status).is_some_and(is_no)
}

pub fn playlist_id(id: &str) -> Result<SpotifyId, Fail> {
    match SpotifyUri::from_uri(id) {
        Ok(SpotifyUri::Playlist { id, .. }) => Ok(id),
        _ => Err("not a playlist".into()),
    }
}

fn item(uri: &str, stamped: bool) -> Item {
    let mut item = Item::new();
    item.set_uri(uri.into());
    if stamped {
        item.attributes.mut_or_insert_default().set_timestamp(now_ms() as i64);
    }
    item
}

/// One change to a list, of `ops` one after another, signed with who and when, against `revision` when there is one.
fn changes(user: &str, revision: &[u8], ops: Vec<Op>) -> ListChanges {
    let mut info = ChangeInfo::new();
    info.set_user(user.into());
    info.set_timestamp(now_ms() as i64);
    let mut delta = Delta::new();
    delta.ops = ops;
    delta.info = protobuf::MessageField::some(info);
    let mut changes = ListChanges::new();
    if !revision.is_empty() {
        changes.set_base_revision(revision.to_vec());
    }
    changes.deltas.push(delta);
    changes
}

fn add_op(uris: &[String], first: bool) -> Op {
    let mut add = Add::new();
    add.items = uris.iter().map(|u| item(u, true)).collect();
    if first {
        add.set_add_first(true)
    } else {
        add.set_add_last(true)
    }
    let mut op = Op::new();
    op.set_kind(op::Kind::ADD);
    op.add = protobuf::MessageField::some(add);
    op
}

/// Removes the row at `index`, naming its song so a list that changed meanwhile refuses.
fn remove_op(index: usize, uri: &str) -> Op {
    remove_ops(index, &[uri.into()])
}

/// The same for as many rows as there are `uris`, from `index` on.
fn remove_ops(index: usize, uris: &[String]) -> Op {
    let mut rem = Rem::new();
    rem.set_from_index(index as i32);
    rem.set_length(uris.len() as i32);
    rem.items = uris.iter().map(|u| item(u, false)).collect();
    let mut op = Op::new();
    op.set_kind(op::Kind::REM);
    op.rem = protobuf::MessageField::some(rem);
    op
}

/// Moves `length` rows from `from` to in front of row `to`, counted before the move.
fn move_op(from: usize, length: usize, to: usize) -> Op {
    let mut mov = Mov::new();
    mov.set_from_index(from as i32);
    mov.set_length(length as i32);
    mov.set_to_index(to as i32);
    let mut op = Op::new();
    op.set_kind(op::Kind::MOV);
    op.mov = protobuf::MessageField::some(mov);
    op
}

fn name_op(name: &str) -> Op {
    let mut state = ListAttributesPartialState::new();
    state.values.mut_or_insert_default().set_name(name.into());
    attributes_op(state)
}

fn cover_op(picture: Option<&[u8]>) -> Op {
    let mut state = ListAttributesPartialState::new();
    // There even when nothing is in it, as Spotify asks.
    let values = state.values.mut_or_insert_default();
    match picture {
        Some(picture) => values.set_picture(picture.into()),
        None => state.no_value.push(ListAttributeKind::LIST_PICTURE.into()),
    }
    attributes_op(state)
}

fn attributes_op(state: ListAttributesPartialState) -> Op {
    let mut update = UpdateListAttributes::new();
    update.new_attributes = protobuf::MessageField::some(state);
    let mut op = Op::new();
    op.set_kind(op::Kind::UPDATE_LIST_ATTRIBUTES);
    op.update_list_attributes = protobuf::MessageField::some(update);
    op
}

/// The row to move and the row it goes in front of, both counted before the move. Nothing when
/// the row would stay where it is.
fn journey(rows: &RowList, uri: &str, copy: u32, before: &str, before_copy: u32) -> Result<Option<(usize, usize)>, Fail> {
    const CHANGED: &str = "the playlist changed meanwhile";
    let from = rows.row_of(uri, copy).ok_or(CHANGED)?;
    let to = if before.is_empty() { rows.len() } else { rows.row_of(before, before_copy).ok_or(CHANGED)? };
    Ok((to != from && to != from + 1).then_some((from, to)))
}

/// Where the `copy`-th row holding `uri` is, in the account's list of playlists.
fn row_of(rows: &[String], uri: &str, copy: u32) -> Option<usize> {
    rows.iter().enumerate().filter(|(_, u)| *u == uri).nth(copy as usize).map(|(i, _)| i)
}

/// The folders open around the row at `at`, outermost first.
fn folders(rows: &[String], at: usize) -> Vec<&str> {
    let mut open = Vec::new();
    for row in &rows[..at] {
        if row.starts_with(FOLDER_START) {
            open.push(row.as_str());
        } else if row.starts_with(FOLDER_END) {
            open.pop();
        }
    }
    open
}

const FOLDER_START: &str = "spotify:start-group:";
const FOLDER_END: &str = "spotify:end-group:";

/// Rows to take out together, from `from` on, and the row to put them in front of, counted before the move.
#[derive(Debug, PartialEq)]
struct Shift {
    from: usize,
    length: usize,
    to: usize,
}

/// How to put playlist `uri` just before playlist `before`, or last when that is empty. Nothing when
/// it is there already.
///
/// The window doesn't show folders, and the marks between two playlists make several places look the
/// same. The playlist stays in its own folder where one of those is in it. Otherwise it goes outside
/// as many folders as it can, so it enters one only when dropped between two of its playlists. The
/// only playlist of a folder takes the folder along, so a folder is never left empty.
fn shift(rows: &[String], uri: &str, before: &str) -> Result<Option<Shift>, Fail> {
    const CHANGED: &str = "the playlists changed meanwhile";
    let (mut from, mut length) = (row_of(rows, uri, 0).ok_or(CHANGED)?, 1);
    while from > 0 && rows[from - 1].starts_with(FOLDER_START) && rows.get(from + length).is_some_and(|r| r.starts_with(FOLDER_END)) {
        (from, length) = (from - 1, length + 2);
    }
    let home = folders(rows, from);
    let rest = [&rows[..from], &rows[from + length..]].concat();
    let last = if before.is_empty() { rest.len() } else { row_of(&rest, before, 0).ok_or(CHANGED)? };
    let first = rest[..last].iter().rposition(|r| r.starts_with("spotify:playlist:")).map_or(0, |i| i + 1);
    let at = (first..=last).min_by_key(|at| {
        let around = folders(&rest, *at);
        (around != home, around.len())
    });
    let at = at.unwrap_or(last);
    Ok((at != from).then_some(Shift { from, length, to: if at > from { at + length } else { at } }))
}

/// Puts a playlist just before another in the account's list, or last when `before` is empty. Made
/// against the list as it is now, and once more when Spotify says it has just changed.
pub async fn move_playlist(session: &Session, uri: &str, before: &str) -> Result<(), Fail> {
    let mut tries = 0;
    loop {
        tries += 1;
        let root = read(session, || root(session)).await?;
        let Some(shift) = shift(&root.rows, uri, before)? else { return Ok(()) };
        crate::cache::keep_order(&root.rows);
        match change_library(session, &root.revision, move_op(shift.from, shift.length, shift.to)).await {
            Err(e) if tries == 1 && out_of_date(&e) => continue,
            done => return Ok(done?),
        }
    }
}

async fn change_library(session: &Session, revision: &[u8], op: Op) -> Result<(), librespot_core::Error> {
    let user = session.username();
    let endpoint = format!("/playlist/v2/user/{}/rootlist/changes", percent(&user));
    asked(session.spclient().request_with_protobuf(&http::Method::POST, &endpoint, None, &changes(&user, revision, vec![op]))).await?;
    Ok(())
}

/// Puts a playlist just made first in the library, and on the person's profile when it is to be `public`.
fn first_op(uri: &str, public: bool) -> Op {
    let mut op = add_op(&[uri.into()], true);
    if public {
        // Said of the playlist's place in the library, as nothing in the playlist itself has a word for it.
        op.add.mut_or_insert_default().items.iter_mut().for_each(|i| i.attributes.mut_or_insert_default().set_public(true));
    }
    op
}

/// Makes an empty playlist, puts it first in the library, and answers its address.
pub async fn create(session: &Session, name: &str, public: bool) -> Result<String, Fail> {
    let mut ops = OpList::new();
    ops.ops.push(name_op(name));
    let bytes = asked(session.spclient().request_with_protobuf(&"POST".parse()?, "/playlist/v2/playlist", None, &ops)).await?;
    let uri = CreateListReply::parse_from_bytes(&bytes)?.uri().to_string();
    playlist_id(&uri)?;
    change_library(session, &[], first_op(&uri, public)).await?;
    Ok(uri)
}

/// Puts a playlist that is already there first in the library, and on the person's profile when it is to be `public`.
pub async fn keep(session: &Session, id: &str, public: bool) -> Result<(), Fail> {
    playlist_id(id)?;
    Ok(change_library(session, &[], first_op(id, public)).await?)
}

/// Whether the playlist `id` shows on the person's profile, or nothing when Spotify doesn't say.
pub async fn is_public(session: &Session, id: &str) -> Option<bool> {
    read(session, || root(session)).await.ok().map(|root| root.public.contains(id))
}

/// Takes a playlist out of the library. Spotify keeps it, so one the account made can be put back with `keep`.
pub async fn delete(session: &Session, id: &str) -> Result<(), Fail> {
    playlist_id(id)?;
    let mut rem = Rem::new();
    rem.items.push(item(id, false));
    rem.set_items_as_key(true);
    let mut op = Op::new();
    op.set_kind(op::Kind::REM);
    op.rem = protobuf::MessageField::some(rem);
    Ok(change_library(session, &[], op).await?)
}

/// Where Spotify's record of the liked songs is, which moves with every change. One small request.
pub async fn likes_mark(session: &Session) -> Result<String, Fail> {
    Ok(asked(session.spclient().get_collection_page("collection", "", 1)).await?.sync_token)
}

/// Newest first, as Spotify shows them, with the mark they were read at.
pub async fn liked(session: &Session) -> Result<(Vec<String>, String), Fail> {
    let (songs, mark) = liked_when(session).await?;
    Ok((songs.into_iter().map(|s| s.0).collect(), mark))
}

/// The same with when each was liked, in Unix seconds.
pub async fn liked_when(session: &Session) -> Result<(Vec<(String, i64)>, String), Fail> {
    let (mut items, mark) = collection(session, "collection").await?;
    items.retain(|(uri, _)| uri.starts_with(SONG));
    Ok((items, mark))
}

/// What is in one of the sets Spotify keeps for the account, the newest first, with the mark it was read at.
pub async fn collection(session: &Session, set: &str) -> Result<(Vec<(String, i64)>, String), Fail> {
    let (mut items, mut token, mut mark) = (Vec::new(), String::new(), String::new());
    loop {
        let page = asked(session.spclient().get_collection_page(set, &token, 1000)).await?;
        if items.is_empty() {
            mark = page.sync_token;
        }
        items.extend(page.items);
        // A page that repeats its token would loop for ever.
        if page.next_page_token.is_empty() || page.next_page_token == token {
            break;
        }
        token = page.next_page_token;
    }
    items.retain(|i| !i.is_removed);
    items.sort_by_key(|i| std::cmp::Reverse(i.added_at));
    Ok((items.into_iter().map(|i| (i.uri, i.added_at)).collect(), mark))
}

/// An album, artist or search, resolved to its songs by Spotify.
pub async fn context(session: &Session, uri: &str) -> Result<Vec<String>, Fail> {
    Ok(only_songs(context_songs(&serde_json::from_slice(&asked(resolve(session, uri)).await?)?)))
}

/// Asks for a context exactly as librespot's `get_context` does: a GET without the metrics and salt that other
/// requests carry, signed the same way. Its answer is read as plain JSON here rather than through protobuf's
/// JSON mapping, which brought every message's description into the program and into memory.
async fn resolve(session: &Session, uri: &str) -> Result<bytes::Bytes, librespot_core::Error> {
    use http::header::{AUTHORIZATION, CONTENT_LENGTH};
    let spclient = session.spclient();
    let url = format!("{}/context-resolve/v1/{uri}", spclient.base_url().await?);
    let token = session.login5().auth_token().await?;
    let mut request = http::Request::builder().method(http::Method::GET).uri(url).header(CONTENT_LENGTH, 0).body(bytes::Bytes::new())?;
    let headers = request.headers_mut();
    headers.insert(AUTHORIZATION, http::HeaderValue::from_str(&format!("{} {}", token.token_type, token.access_token))?);
    match spclient.client_token().await {
        Ok(client) => {
            headers.insert("client-token", http::HeaderValue::from_str(&client)?);
        }
        Err(e) => log::warn!("no client token: {e}"),
    }
    session.http_client().request_body(request).await
}

pub fn search_uri(q: &str) -> String {
    let words: Vec<String> = q.split_whitespace().map(percent).collect();
    format!("spotify:search:{}", words.join("+"))
}

pub fn percent(word: &str) -> String {
    word.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// What is read of a context: the songs of the pages it came with. Anything else Spotify says is passed over.
#[derive(serde::Deserialize)]
struct Context {
    pages: Option<Vec<Page>>,
}

#[derive(serde::Deserialize)]
struct Page {
    tracks: Option<Vec<Track>>,
}

#[derive(serde::Deserialize)]
struct Track {
    uri: Option<String>,
    /// The song's id as bytes, in base64 as protobuf writes bytes in JSON, for a track without a `uri`.
    gid: Option<String>,
}

fn context_songs(c: &Context) -> Vec<String> {
    use base64::Engine as _;
    let raw = |gid: &str| {
        let engines = [base64::engine::general_purpose::STANDARD, base64::engine::general_purpose::URL_SAFE];
        engines.iter().find_map(|e| e.decode(gid).ok())
    };
    c.pages
        .iter()
        .flatten()
        .flat_map(|p| p.tracks.iter().flatten())
        .filter_map(|t| match t.uri.as_deref().unwrap_or_default() {
            "" => SpotifyId::from_raw(&raw(t.gid.as_deref()?)?).ok().map(|id| SpotifyUri::Track { id }.to_uri()),
            uri => Some(uri.split('?').next().unwrap_or(uri).to_string()),
        })
        .collect()
}

fn only_songs(uris: Vec<String>) -> Vec<String> {
    uris.into_iter().filter(|u| u.starts_with(SONG)).collect()
}

/// What Spotify answered about some songs or albums.
struct Details {
    found: HashMap<String, Vec<u8>>,
    /// Those it had trouble with just now, as opposed to those it doesn't have.
    failed: HashSet<String>,
}

/// What Spotify knows about each of `uris`, as raw messages of one `kind`.
async fn details(session: &Session, uris: &[String], kind: ExtensionKind) -> Result<Details, Fail> {
    let mut request = BatchedEntityRequest::new();
    let mut asked = HashSet::new();
    for uri in uris.iter().filter(|u| asked.insert(u.as_str())) {
        request.entity_request.push(EntityRequest {
            entity_uri: uri.clone(),
            query: vec![ExtensionQuery { extension_kind: EnumOrUnknown::new(kind), ..Default::default() }],
            ..Default::default()
        });
    }
    let reply = self::asked(session.spclient().get_extended_metadata(request)).await?;
    let trouble = |status: i32| {
        if status == 429 {
            budget::refused(None);
        }
        status == 429 || status >= 500
    };
    let (mut found, mut failed) = (HashMap::new(), HashSet::new());
    for array in reply.extended_metadata {
        if trouble(array.header.provider_error_status) {
            return Err(format!("details: status {}", array.header.provider_error_status).into());
        }
        for data in array.extension_data {
            if trouble(data.header.status_code) {
                failed.insert(data.entity_uri);
            } else if let Some(any) = data.extension_data.into_option() {
                found.insert(data.entity_uri, any.value);
            }
        }
    }
    Ok(Details { found, failed })
}

/// Details for `uris`, in their order, and those Spotify had trouble with. Songs it no longer has are
/// in neither.
pub async fn songs(session: &Session, uris: &[String]) -> Result<(Vec<Song>, HashSet<String>), Fail> {
    let Details { found, failed } = details(session, uris, ExtensionKind::TRACK_V4).await?;
    let read = |u: &String| metadata::Track::parse_from_bytes(found.get(u)?).ok().map(|t| song(u, &t));
    Ok((uris.iter().filter_map(read).filter(|s| !s.title.is_empty()).collect(), failed))
}

/// Who some artists are.
#[derive(Default)]
pub struct Artists {
    /// The name and photo of each, by address.
    pub found: HashMap<String, (String, String)>,
    /// Those Spotify doesn't have. One it had trouble with is in neither.
    pub gone: HashSet<String>,
}

/// Who the artists `uris` are, in one request.
pub async fn artists(session: &Session, uris: &[String]) -> Result<Artists, Fail> {
    Ok(read_artists(uris, details(session, uris, ExtensionKind::ARTIST_V4).await?))
}

fn read_artists(uris: &[String], answer: Details) -> Artists {
    let mut out = Artists::default();
    for uri in uris.iter().filter(|u| !answer.failed.contains(*u)) {
        let artist = answer.found.get(uri).and_then(|bytes| metadata::Artist::parse_from_bytes(bytes).ok()).filter(|a| !a.name().is_empty());
        match artist {
            Some(a) => drop(out.found.insert(uri.clone(), (a.name().into(), photo(&a)))),
            None => drop(out.gone.insert(uri.clone())),
        }
    }
    out
}

/// Most albums shown for one artist, and most singles.
const MOST_ALBUMS: usize = 60;

/// An artist's photo, if there is one, and what they released, the newest first.
pub async fn albums(session: &Session, artist: &str) -> Result<(String, Vec<Album>), Fail> {
    let bytes = asked(session.spclient().get_artist_metadata(&SpotifyUri::from_uri(artist)?)).await?;
    let artist = metadata::Artist::parse_from_bytes(&bytes)?;
    let released = releases(&artist);
    if released.is_empty() {
        return Ok((photo(&artist), Vec::new()));
    }
    let uris: Vec<String> = released.iter().map(|(uri, _)| uri.clone()).collect();
    let found = details(session, &uris, ExtensionKind::ALBUM_V4).await?.found;
    let known = released.iter().filter_map(|(uri, group)| Some((uri, *group, metadata::Album::parse_from_bytes(found.get(uri)?).ok()?))).collect();
    Ok((photo(&artist), newest_first(known)))
}

/// The address of each release, and the group Spotify has it in.
fn releases(artist: &metadata::Artist) -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = Vec::new();
    for (groups, kind) in [(&artist.album_group, "album"), (&artist.single_group, "single")] {
        // Each group is one release in its editions; the first is the one to show.
        out.extend(groups.iter().filter_map(|g| g.album.first()).filter_map(|a| Some((named("album", a.gid())?, kind))).take(MOST_ALBUMS));
    }
    out
}

fn newest_first(mut albums: Vec<(&String, &'static str, metadata::Album)>) -> Vec<Album> {
    albums.sort_by_key(|(_, _, a)| std::cmp::Reverse((a.date.year(), a.date.month(), a.date.day())));
    albums.iter().map(|(uri, group, a)| album(uri, a, group)).collect()
}

fn photo(artist: &metadata::Artist) -> String {
    let grouped = cover_of(&artist.portrait_group.image);
    if grouped.is_empty() { cover_of(&artist.portrait) } else { grouped }
}

fn named(kind: &str, gid: &[u8]) -> Option<String> {
    SpotifyId::from_raw(gid).ok().map(|id| format!("spotify:{kind}:{}", id.to_base62()))
}

fn cover_of(images: &[metadata::Image]) -> String {
    let cover = images.iter().find(|i| i.size() == Size::DEFAULT).or_else(|| images.first());
    cover.map(|i| format!("{IMAGES}{}", hex(i.file_id()))).unwrap_or_default()
}

fn album(uri: &str, a: &metadata::Album, group: &'static str) -> Album {
    let songs = a.disc.iter().map(|d| d.track.len()).sum();
    Album { id: uri.into(), name: a.name().into(), cover: cover_of(&a.cover_group.image), year: a.date.year(), kind: kind_of(a, group).into(), songs }
}

fn song(uri: &str, t: &metadata::Track) -> Song {
    Song {
        uri: uri.into(),
        title: t.name().into(),
        artist: names(&t.artist),
        artist_uri: first_artist(&t.artist),
        album: t.album.name().into(),
        album_uri: named("album", t.album.gid()).unwrap_or_default(),
        cover: cover_of(&t.album.cover_group.image),
        ms: t.duration().max(0) as u32,
        explicit: Some(t.explicit()),
    }
}

/// The rows of a playlist once Spotify has done `ops`, as its apps count them.
#[cfg(test)]
pub fn done(rows: &RowList, ops: &[Op]) -> RowList {
    let mut rows = rows.clone();
    for op in ops {
        if let Some(add) = op.add.as_ref() {
            rows.0.extend(add.items.iter().map(|i| Row::new(i.uri())));
        } else if let Some(rem) = op.rem.as_ref() {
            let from = rem.from_index() as usize;
            let gone: Vec<Row> = rows.0.drain(from..from + rem.length() as usize).collect();
            assert_eq!(gone, rem.items.iter().map(|i| Row::new(i.uri())).collect::<Vec<_>>());
        } else if let Some(mov) = op.mov.as_ref() {
            let (from, length, to) = (mov.from_index() as usize, mov.length() as usize, mov.to_index() as usize);
            let moved: Vec<Row> = rows.0.drain(from..from + length).collect();
            let to = if to > from { to - length } else { to };
            rows.0.splice(to..to, moved);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_no_is_no_trouble() {
        let fail = |code: u16| Fail::from(librespot_core::Error::from(HttpClientError::StatusCode(http::StatusCode::from_u16(code).unwrap())));
        assert_eq!([404, 403, 429, 401, 500, 503].map(|c| said_no(&fail(c))), [true, true, false, false, false, false]);
        assert!(!said_no(&"no connection".into()));
    }

    #[test]
    fn an_artist_spotify_has_trouble_with_isnt_taken_for_gone() {
        use protobuf::Message as _;
        let mut ann = metadata::Artist::new();
        ann.set_name("Ann".into());
        let uris = ["a", "b", "c"].map(String::from);
        let known = read_artists(&uris, Details { found: [("a".into(), ann.write_to_bytes().unwrap())].into(), failed: ["b".into()].into() });
        assert_eq!((known.found["a"].0.as_str(), known.found.len()), ("Ann", 1));
        assert_eq!(known.gone, ["c".to_string()].into());
    }

    fn resolved(json: &str) -> Vec<String> {
        only_songs(context_songs(&serde_json::from_str(json).unwrap()))
    }

    #[test]
    fn an_albums_songs_are_read_from_its_context() {
        // As context-resolve answers for an album: the songs on one page, each with its metadata.
        let album = r#"{"metadata":{"context_description":"Discovery","context_owner":"Daft Punk"},"pages":[{"tracks":[
            {"uri":"spotify:track:0DiWol3AO6WpXZgp0goxAV","uid":"a1","metadata":{"album_title":"Discovery","artist_uri":"spotify:artist:4tZwfgrHOc3mvqYlEYSvVi"}},
            {"uri":"spotify:track:1A3j57z1ZbeRiUOfkEkObo?si=x","uid":"a2"},
            {"uri":"spotify:episode:512ojhOuo1ktJprKbVcKyQ","uid":"a3"}]}],
            "restrictions":{},"uri":"spotify:album:2noRn2Aes5aoNVsU6iWThc","url":"context://spotify:album:2noRn2Aes5aoNVsU6iWThc","loading":false}"#;
        assert_eq!(resolved(album), ["spotify:track:0DiWol3AO6WpXZgp0goxAV", "spotify:track:1A3j57z1ZbeRiUOfkEkObo"]);
    }

    #[test]
    fn an_artists_and_a_searchs_songs_are_read_from_several_pages() {
        let artist = r#"{"uri":"spotify:artist:4tZwfgrHOc3mvqYlEYSvVi","pages":[
            {"page_url":"hm://artistplaycontext/v1/page/spotify/artist/4tZw/top","tracks":[{"uri":"spotify:track:0DiWol3AO6WpXZgp0goxAV","uid":"t1"}]},
            {"next_page_url":"hm://artistplaycontext/v1/page/spotify/album/2noR/km","tracks":[{"uri":"spotify:track:2VEZx7NWsZ1D0eJ4uv5Fym","uid":"t2"}]},
            {"page_url":"hm://later"}]}"#;
        assert_eq!(resolved(artist), ["spotify:track:0DiWol3AO6WpXZgp0goxAV", "spotify:track:2VEZx7NWsZ1D0eJ4uv5Fym"]);
        // A song known only by its id comes back with its address; null and missing parts are nothing.
        let gid = SpotifyId::from_base62("0DiWol3AO6WpXZgp0goxAV").unwrap().to_raw();
        use base64::Engine as _;
        let search = format!(
            r#"{{"uri":"spotify:search:daft+punk","metadata":{{}},"pages":[{{"tracks":[{{"gid":"{}"}},{{"uri":null,"gid":null}},{{"uri":"spotify:track:2VEZx7NWsZ1D0eJ4uv5Fym"}}]}},{{"tracks":null}}]}}"#,
            base64::engine::general_purpose::STANDARD.encode(gid)
        );
        assert_eq!(resolved(&search), ["spotify:track:0DiWol3AO6WpXZgp0goxAV", "spotify:track:2VEZx7NWsZ1D0eJ4uv5Fym"]);
        assert!(resolved(r#"{"uri":"spotify:search:nothing","pages":[]}"#).is_empty() && resolved("{}").is_empty());
        assert!(serde_json::from_str::<Context>("").is_err());
    }

    #[test]
    fn searches_are_addressed_safely() {
        assert_eq!(search_uri("never  gonna"), "spotify:search:never+gonna");
        assert_eq!(search_uri("a/b?c&é"), "spotify:search:a%2Fb%3Fc%26%C3%A9");
    }

    #[test]
    fn the_word_for_a_picture_handed_over_is_read() {
        assert_eq!(upload_token(br#"{"uploadToken":"ab.1.cd"}"#).as_deref(), Some("ab.1.cd"));
        for odd in ["", "{}", r#"{"uploadToken":""}"#, r#"{"uploadToken":7}"#, "<html>"] {
            assert_eq!(upload_token(odd.as_bytes()), None, "{odd}");
        }
    }

    #[test]
    fn pictures_come_from_any_spelling() {
        assert_eq!(image_url("https://x/y"), "https://x/y");
        assert_eq!(image_url("spotify:image:ab12"), "https://i.scdn.co/image/ab12");
        assert_eq!(image_url("ab12"), "https://i.scdn.co/image/ab12");
        assert_eq!(image_url("no!"), "");
    }

    #[test]
    fn a_radio_is_the_first_playlist_of_the_reply() {
        let read = |reply| read_radio(&reply);
        let uri = "spotify:playlist:37i9dQZF1E8NOzUOZDpgOW";
        assert_eq!(read(serde_json::json!({ "total": 1, "mediaItems": [{ "uri": uri }] })).as_deref(), Some(uri));
        assert_eq!(read(serde_json::json!({ "total": 0, "mediaItems": [] })), None);
        assert_eq!(read(serde_json::json!({ "mediaItems": [{ "uri": "spotify:station:track:x" }] })), None);
        assert_eq!(read(serde_json::json!({})), None);
    }

    #[test]
    fn a_playlist_outside_the_library_says_what_it_is_and_whose() {
        let mut list = SelectedListContent::new();
        list.set_owner_username("spotify".into());
        let about = list.attributes.mut_or_insert_default();
        about.set_name("One Radio".into());
        about.set_picture(vec![0xab, 0x12]);
        let found = read_about(&list, "p", "me");
        assert_eq!(
            found,
            Playlist {
                id: "p".into(),
                name: "One Radio".into(),
                cover: format!("{IMAGES}ab12"),
                mine: false,
                owner: "spotify".into(),
                pictured: true,
                ..Default::default()
            }
        );
        assert!(read_about(&list, "p", "spotify").mine);
    }

    #[test]
    fn whether_a_playlist_is_public_is_taken_from_the_library_only_for_the_accounts_own() {
        use librespot_protocol::playlist4_external::MetaItem;
        let mut list = SelectedListContent::new();
        let contents = list.contents.mut_or_insert_default();
        for (owner, public) in [("me", Some(true)), ("me", Some(false)), ("me", None), ("ann", Some(true)), ("spotify", Some(true))] {
            let mut item = Item::new();
            item.set_uri("spotify:playlist:a".into());
            item.attributes.mut_or_insert_default().public = public;
            contents.items.push(item);
            let mut meta = MetaItem::new();
            meta.set_owner_username(owner.into());
            contents.meta_items.push(meta);
        }
        let said: Vec<_> = playlist_rows(&list, "me").iter().map(|p| p.public).collect();
        assert_eq!(said, [Some(true), Some(false), Some(false), None, None]);
    }

    #[test]
    fn whether_a_playlist_is_public_is_read_from_either_kind_of_answer() {
        let packed = |level: i32| {
            let mut p = Permission::new();
            p.set_revision(vec![1, 2]);
            p.permission_level = Some(EnumOrUnknown::from_i32(level));
            read_visibility(&p.write_to_bytes().unwrap())
        };
        assert_eq!([0, 1, 2, 3, 4, 99].map(packed), [None, Some(false), Some(true), Some(true), None, None]);
        let read = |json: &str| read_visibility(json.as_bytes());
        assert_eq!(read(r#"{"revision":"AQ==","permission_level":"BLOCKED"}"#), Some(false));
        assert_eq!(read(r#"{"permissionLevel":"VIEWER"}"#), Some(true));
        assert_eq!(read(r#"{"permission_level":1}"#), Some(false));
        for odd in ["", "{", "{}", "[]", "<html>", r#"{"permission_level":"SOMETHING"}"#, r#"{"permission_level":null}"#, r#"{"permission_level":99999999999}"#]
        {
            assert_eq!(read(odd), None, "{odd}");
        }
        assert!(Unsaid::Refused(403).lasts() && Unsaid::Refused(404).lasts() && Unsaid::Unread.lasts());
        assert!(![Unsaid::Unreached, Unsaid::Refused(429), Unsaid::Refused(401), Unsaid::Refused(503)].iter().any(Unsaid::lasts));
    }

    /// Asks the real account, and only by hand. `SANGUINE_LOGIN` is the engine's folder, which is read and never written.
    /// Prints counts and nothing about which playlists they are.
    #[tokio::test]
    #[ignore = "needs a real login"]
    async fn check_which_playlists_are_public() {
        use librespot_core::{SessionConfig, authentication::Credentials, spclient::RequestStrategy};
        const MOST: usize = 25;
        let Some(folder) = std::env::var_os("SANGUINE_LOGIN") else { return println!("SANGUINE_LOGIN must name the engine's folder") };
        let login = std::fs::read(std::path::Path::new(&folder).join("credentials.json"));
        let Some(login) = login.ok().and_then(|l| serde_json::from_slice::<Credentials>(&l).ok()) else { return println!("no login there") };
        // Without a cache there is nowhere for it to save anything.
        let session = Session::new(SessionConfig::default(), None);
        session.spclient().set_strategy(RequestStrategy::TryTimes(1));
        if in_time(session.connect(login, false)).await.is_err() {
            return println!("couldn't connect");
        }
        let Ok(root) = root(&session).await else { return println!("the list of playlists didn't come") };
        let word = |public: Option<bool>| match public {
            Some(true) => "public",
            Some(false) => "private",
            None => "unknown",
        };
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        let mut count = |what: String| *counts.entry(what).or_default() += 1;
        for (whose, mine) in [("own", true), ("someone else's", false)] {
            let lists = root.playlists.iter().filter(|p| p.mine == mine && p.owner != SPOTIFY);
            for (i, list) in lists.enumerate() {
                if mine {
                    count(format!("own, by the library: {}", word(list.public)));
                }
                if i < MOST {
                    let said = visibility(&session, &list.id).await;
                    let why = said.as_ref().err().map(|why| format!(" ({why})")).unwrap_or_default();
                    let library = if mine { format!(" where the library says {}", word(list.public)) } else { String::new() };
                    count(format!("{whose}, by the permission service: {}{why}{library}", word(said.ok())));
                }
            }
        }
        for _ in root.playlists.iter().filter(|p| p.owner == SPOTIFY) {
            count("by Spotify, not asked about".into());
        }
        session.shutdown();
        for (what, n) in &counts {
            println!("{n:5}  {what}");
        }
    }

    #[test]
    fn folders_and_missing_playlists_are_skipped() {
        use librespot_protocol::playlist4_external::{Item, MetaItem};
        let mut list = SelectedListContent::new();
        let contents = list.contents.mut_or_insert_default();
        for (uri, name, status) in [("spotify:start-group:1:F", "", 200), ("spotify:playlist:a", "Mix", 200), ("spotify:playlist:b", "Gone", 404)] {
            let mut item = Item::new();
            item.set_uri(uri.into());
            contents.items.push(item);
            let mut meta = MetaItem::new();
            meta.set_status_code(status);
            meta.attributes.mut_or_insert_default().set_name(name.into());
            contents.meta_items.push(meta);
        }
        contents.meta_items[1].set_owner_username("me".into());
        let found = playlist_rows(&list, "me");
        assert_eq!(found.iter().map(|p| (p.name.as_str(), p.mine)).collect::<Vec<_>>(), [("Mix", true)]);
        assert!(!playlist_rows(&list, "someone else")[0].mine);
        // One on the profile is so for its own account by `public`, and for a follower by `shown`.
        list.contents.mut_or_insert_default().items[1].attributes.mut_or_insert_default().set_public(true);
        let [own, theirs] = ["me", "someone else"].map(|user| playlist_rows(&list, user).remove(0));
        assert_eq!((own.public, own.shown, theirs.public, theirs.shown), (Some(true), false, None, true));
        assert_eq!(found[0].owner, "me");
        assert!(standings(&list, "me").is_empty());
        list.contents.mut_or_insert_default().meta_items[1].set_length(7);
        list.contents.mut_or_insert_default().meta_items[1].set_revision(vec![1, 2]);
        assert_eq!(standings(&list, "me"), [("spotify:playlist:a".to_string(), Standing { revision: vec![1, 2], length: 7 })]);
        assert!(standings(&list, "someone else").is_empty());
    }

    #[test]
    fn a_song_carries_what_the_window_shows() {
        let mut t = metadata::Track::new();
        t.set_name("One".into());
        t.set_duration(1234);
        t.set_explicit(true);
        for name in ["A", "B"] {
            let mut a = metadata::Artist::new();
            a.set_name(name.into());
            a.set_gid(vec![1; 16]);
            t.artist.push(a);
        }
        t.album.mut_or_insert_default().set_name("Al".into());
        let s = song("spotify:track:x", &t);
        assert_eq!((s.title.as_str(), s.artist.as_str(), s.album.as_str(), s.ms), ("One", "A, B", "Al", 1234));
        assert_eq!((s.explicit, song("spotify:track:y", &metadata::Track::new()).explicit), (Some(true), Some(false)));
        assert!(s.artist_uri.starts_with("spotify:artist:"));
    }

    #[test]
    fn an_artists_photo_and_releases_come_from_one_answer() {
        let image = |id: u8, size: Size| {
            let mut i = metadata::Image::new();
            i.set_file_id(vec![id; 2]);
            i.set_size(size);
            i
        };
        let mut a = metadata::Artist::new();
        assert_eq!((photo(&a), releases(&a)), (String::new(), Vec::new()));
        a.portrait.push(image(9, Size::DEFAULT));
        assert_eq!(photo(&a), format!("{IMAGES}0909"));
        a.portrait_group.mut_or_insert_default().image = vec![image(1, Size::SMALL), image(2, Size::DEFAULT)];
        assert_eq!(photo(&a), format!("{IMAGES}0202"));
        let group = |ids: &[u8]| {
            let mut g = metadata::AlbumGroup::new();
            for id in ids {
                let mut album = metadata::Album::new();
                album.set_gid(vec![*id; 16]);
                g.album.push(album);
            }
            g
        };
        a.album_group = vec![group(&[1, 2])];
        a.single_group = vec![group(&[3])];
        let uri = |id: u8| named("album", &[id; 16]).unwrap();
        // One of each release's editions.
        assert_eq!(releases(&a), [(uri(1), "album"), (uri(3), "single")]);
    }

    #[test]
    fn releases_come_newest_first_with_their_kind_and_songs() {
        let released = |year, month, kind: Option<Type>, discs: &[usize]| {
            let mut a = metadata::Album::new();
            let date = a.date.mut_or_insert_default();
            date.set_year(year);
            date.set_month(month);
            if let Some(kind) = kind {
                a.set_type(kind);
            }
            for n in discs {
                let mut d = metadata::Disc::new();
                d.track = vec![metadata::Track::new(); *n];
                a.disc.push(d);
            }
            a
        };
        let ids: Vec<String> = ["old", "late", "early", "bare"].map(String::from).into();
        let got = newest_first(vec![
            (&ids[0], "album", released(2010, 5, Some(Type::ALBUM), &[10, 4])),
            (&ids[1], "single", released(2024, 11, Some(Type::EP), &[5])),
            (&ids[2], "single", released(2024, 2, None, &[1])),
            (&ids[3], "album", released(2001, 1, None, &[])),
        ]);
        let short: Vec<_> = got.iter().map(|a| (a.id.as_str(), a.kind.as_str(), a.songs)).collect();
        assert_eq!(short, [("late", "ep", 5), ("early", "single", 1), ("old", "album", 14), ("bare", "album", 0)]);
    }

    #[test]
    fn the_right_copy_of_a_repeated_song_is_found() {
        let rows: RowList = ["a", "ep", "b", "a", "a"].into_iter().collect();
        assert_eq!((rows.row_of("a", 0), rows.row_of("a", 2), rows.row_of("b", 0)), (Some(0), Some(4), Some(2)));
        assert_eq!((rows.row_of("a", 3), rows.row_of("z", 0)), (None, None));
        let rows: Vec<String> = ["a", "ep", "b", "a", "a"].iter().map(|s| s.to_string()).collect();
        assert_eq!((row_of(&rows, "a", 2), row_of(&rows, "z", 0)), (Some(4), None));
    }

    #[test]
    fn rows_are_kept_small_and_come_back_as_they_were() {
        let uris = [
            "spotify:track:0DiWol3AO6WpXZgp0goxAV",
            "spotify:local:Daft+Punk:Discovery:One+More+Time:320",
            "spotify:episode:512ojhOuo1ktJprKbVcKyQ",
            "spotify:track:0DiWol3AO6WpXZgp0goxAV",
            // Not an id that comes back the same: kept as it is.
            "spotify:track:zzzzzzzzzzzzzzzzzzzzzz",
            "spotify:track:short",
            "",
        ];
        let rows: RowList = uris.into_iter().collect();
        assert!(matches!(rows.0[0], Row::Song(_)) && matches!(rows.0[4], Row::Other(_)) && matches!(rows.0[1], Row::Other(_)));
        assert_eq!(rows.0.iter().map(Row::to_string).collect::<Vec<_>>(), uris);
        assert_eq!(format!("{:?}", rows.0[0]), uris[0]);
        assert_eq!(rows.songs().collect::<Vec<_>>(), [uris[0], uris[3], uris[4], uris[5]]);
        assert_eq!((rows.row_of(uris[0], 1), rows.row_of(uris[2], 0), rows.row_of("spotify:track:0DiWol3AO6WpXZgp0goxAv", 0)), (Some(3), Some(2), None));
        // A song row takes no memory beyond its place in the list.
        assert_eq!(size_of::<Row>(), 24);
        let (_, kept, _) = crate::counted::cost(|| std::iter::repeat_n(uris[0], 6000).collect::<RowList>());
        let (_, as_text, _) = crate::counted::cost(|| std::iter::repeat_n(uris[0], 6000).map(String::from).collect::<Vec<String>>());
        assert!(kept <= 6000 * 24 && kept * 2 < as_text, "{kept} against {as_text}");
    }

    #[test]
    fn a_move_names_rows_as_they_stand_before_it() {
        let rows: RowList = ["a", "b", "a", "c"].into_iter().collect();
        assert_eq!(journey(&rows, "c", 0, "a", 0).unwrap(), Some((3, 0)));
        assert_eq!(journey(&rows, "a", 0, "", 0).unwrap(), Some((0, 4)));
        assert_eq!(journey(&rows, "a", 1, "b", 0).unwrap(), Some((2, 1)));
        // Already there: in front of itself, or of the row after it.
        assert_eq!((journey(&rows, "b", 0, "a", 1).unwrap(), journey(&rows, "c", 0, "", 0).unwrap()), (None, None));
        assert!(journey(&rows, "z", 0, "", 0).is_err() && journey(&rows, "a", 0, "z", 0).is_err());
        let mov = move_op(3, 1, 0).mov.unwrap();
        assert_eq!((mov.from_index(), mov.length(), mov.to_index()), (3, 1, 0));
        assert_eq!(name_op("New").update_list_attributes.new_attributes.values.name(), "New");
        // As Spotify's own app sends them: the name of the picture, or values with nothing in them and the word that it has none.
        let bytes = |picture: Option<&[u8]>| cover_op(picture).update_list_attributes.new_attributes.write_to_bytes().unwrap();
        assert_eq!(bytes(Some(&[7, 8])), [0x0a, 4, 0x1a, 2, 7, 8]);
        assert_eq!(bytes(None), [0x0a, 0, 0x10, 3]);
    }

    /// `<x` and `>x` are where folder x starts and ends, and anything else is a playlist.
    fn account(rows: &str) -> Vec<String> {
        let row = |r: &str| match r.split_at(1) {
            ("<", id) => format!("{FOLDER_START}{id}:Name"),
            (">", id) => format!("{FOLDER_END}{id}"),
            _ => playlist(r),
        };
        rows.split(' ').map(row).collect()
    }

    fn playlist(name: &str) -> String {
        if name.is_empty() { String::new() } else { format!("spotify:playlist:{name}") }
    }

    /// The rows once Spotify has made the move.
    fn after(s: &Shift, rows: &[String]) -> Vec<String> {
        let mut after = rows.to_vec();
        let moved: Vec<String> = after.drain(s.from..s.from + s.length).collect();
        let at = if s.to > s.from { s.to - s.length } else { s.to };
        after.splice(at..at, moved);
        after
    }

    fn moved(rows: &str, name: &str, before: &str) -> Vec<String> {
        let rows = account(rows);
        shift(&rows, &playlist(name), &playlist(before)).unwrap().map_or(rows.clone(), |s| after(&s, &rows))
    }

    #[test]
    fn a_playlist_moves_past_folders_without_touching_them() {
        assert_eq!(moved("a b c", "c", "a"), account("c a b"));
        assert_eq!(moved("a b c", "a", ""), account("b c a"));
        // Past a whole folder, and to its edges: a loose playlist stays loose.
        assert_eq!(moved("a <f b c >f d", "a", "d"), account("<f b c >f a d"));
        assert_eq!(moved("a <f b c >f d", "d", "b"), account("a d <f b c >f"));
        assert_eq!(moved("a <f b c >f", "a", ""), account("<f b c >f a"));
        // Between two playlists of a folder there is only the folder to be in.
        assert_eq!(moved("a <f b c >f d", "d", "c"), account("a <f b d c >f"));
        // Between two folders.
        assert_eq!(moved("a <f b >f <g c >g", "a", "c"), account("<f b >f a <g c >g"));
    }

    #[test]
    fn a_playlist_stays_in_its_folder_where_it_can() {
        assert_eq!(moved("a <f b c >f d", "b", "d"), account("a <f c b >f d"));
        assert_eq!(moved("a <f b c >f d", "c", "b"), account("a <f c b >f d"));
        assert_eq!(moved("<f b c >f", "b", ""), account("<f c b >f"));
        assert_eq!(moved("a <f b c >f d", "b", "a"), account("b a <f c >f d"));
        assert_eq!(moved("a <f b <g c d >g >f e", "c", "e"), account("a <f b <g d c >g >f e"));
    }

    #[test]
    fn the_only_playlist_of_a_folder_takes_it_along() {
        assert_eq!(moved("a <f b >f c d", "b", "d"), account("a c <f b >f d"));
        assert_eq!(moved("a <f <g b >g >f c", "b", "a"), account("<f <g b >g >f a c"));
        assert_eq!(moved("a <f b >f <g c d >g", "b", "d"), account("a <g c <f b >f d >g"));
        // It is already there.
        assert_eq!(shift(&account("a <f b >f c"), &playlist("b"), &playlist("c")).unwrap(), None);
    }

    #[test]
    fn whatever_is_moved_every_row_stays_and_folders_stay_closed_and_filled() {
        let rows = account("a <f b <g c d >g >f <h e >h x <i <j y >j z >i");
        let names = ["a", "b", "c", "d", "e", "x", "y", "z"];
        for name in names {
            for before in names.into_iter().chain([""]).filter(|b| *b != name) {
                let Some(s) = shift(&rows, &playlist(name), &playlist(before)).unwrap() else { continue };
                let after = after(&s, &rows);
                let what = format!("{name} before {before}: {after:?}");
                let shown: Vec<&String> = after.iter().filter(|r| r.starts_with("spotify:playlist:")).collect();
                let mut expected: Vec<String> = names.iter().filter(|n| **n != name).map(|n| playlist(n)).collect();
                let at = expected.iter().position(|n| *n == playlist(before)).unwrap_or(expected.len());
                expected.insert(at, playlist(name));
                assert_eq!(shown, expected.iter().collect::<Vec<_>>(), "{what}");
                let mut open = Vec::new();
                for (i, row) in after.iter().enumerate() {
                    if let Some(id) = row.strip_prefix(FOLDER_START) {
                        open.push(id.trim_end_matches(":Name"));
                    } else if let Some(id) = row.strip_prefix(FOLDER_END) {
                        assert!(open.pop() == Some(id) && !after[i - 1].starts_with(FOLDER_START), "{what}");
                    }
                }
                assert!(open.is_empty() && after.len() == rows.len(), "{what}");
            }
        }
    }

    #[test]
    fn a_playlist_move_is_sent_as_rows_against_the_revision_they_were_counted_in() {
        let rows = account("a <f b >f c d");
        let s = shift(&rows, &playlist("b"), &playlist("d")).unwrap().unwrap();
        assert_eq!(s, Shift { from: 1, length: 3, to: 5 });
        let c = changes("me", &[7], vec![move_op(s.from, s.length, s.to)]);
        let op = &c.deltas[0].ops[0];
        assert_eq!((c.base_revision(), op.kind(), c.deltas.len(), c.deltas[0].ops.len()), (&[7u8][..], op::Kind::MOV, 1, 1));
        assert_eq!((op.mov.from_index(), op.mov.length(), op.mov.to_index()), (1, 3, 5));
        assert!(shift(&rows, &playlist("gone"), "").is_err() && shift(&rows, &playlist("a"), &playlist("gone")).is_err());
    }

    #[test]
    fn a_plan_says_how_the_rows_stand_afterwards() {
        let rows: RowList = ["a", "b", "a", "c"].into_iter().collect();
        let after = |edit: Edit| plan(&rows, &edit).unwrap().map(|(_, after)| after.0.iter().map(Row::to_string).collect::<String>());
        assert_eq!(after(Edit::Add(vec!["d".into(), "a".into()])).as_deref(), Some("abacda"));
        assert_eq!(after(Edit::Remove { uri: "a".into(), copy: 1 }).as_deref(), Some("abc"));
        let moved = |uri: &str, copy, before: &str, before_copy| after(Edit::Move { uri: uri.into(), copy, before: before.into(), before_copy });
        assert_eq!(moved("c", 0, "a", 0).as_deref(), Some("caba"));
        assert_eq!(moved("a", 0, "", 0).as_deref(), Some("baca"));
        assert_eq!(moved("a", 0, "c", 0).as_deref(), Some("baac"));
        let inserted = |uri: &str, before: &str, before_copy| after(Edit::Insert { uri: uri.into(), before: before.into(), before_copy });
        assert_eq!(
            (inserted("d", "a", 1).as_deref(), inserted("a", "", 0).as_deref(), inserted("d", "gone", 0).as_deref()),
            (Some("abdac"), Some("abaca"), Some("abacd"))
        );
        let (ops, _) = plan(&rows, &Edit::Insert { uri: "d".into(), before: "b".into(), before_copy: 0 }).unwrap().unwrap();
        assert_eq!((ops.len(), ops[0].add.add_last(), ops[1].mov.from_index(), ops[1].mov.to_index()), (2, true, 4, 1));
        assert_eq!(after(Edit::Rename("New".into())).as_deref(), Some("abac"));
        // Nothing to send when nothing would change.
        assert_eq!((moved("b", 0, "a", 1), after(Edit::Add(vec![]))), (None, None));
        assert!(plan(&rows, &Edit::Remove { uri: "z".into(), copy: 0 }).is_err());
        let (ops, _) = plan(&rows, &Edit::Remove { uri: "a".into(), copy: 1 }).unwrap().unwrap();
        assert_eq!((ops.len(), ops[0].rem.from_index(), ops[0].rem.items[0].uri()), (1, 2, "a"));
        // Put in once and taken out whole, however often it is there.
        let put = |uri: &str, on| after(Edit::Put { uri: uri.into(), on });
        assert_eq!((put("d", true).as_deref(), put("a", true), put("a", false).as_deref(), put("d", false)), (Some("abacd"), None, Some("bc"), None));
        let (ops, _) = plan(&rows, &Edit::Put { uri: "a".into(), on: false }).unwrap().unwrap();
        assert_eq!(ops.iter().map(|op| op.rem.from_index()).collect::<Vec<_>>(), [2, 0]);
    }

    #[test]
    fn only_spotifys_own_refusal_means_out_of_date() {
        let answered = |code| librespot_core::Error::from(HttpClientError::StatusCode(http::StatusCode::from_u16(code).unwrap()));
        assert!(out_of_date(&answered(409)) && out_of_date(&answered(412)));
        // With these the change may have been made, so making it again could make it twice.
        assert_eq!(status(&answered(404)), Some(404));
        assert!(!out_of_date(&answered(504)) && !out_of_date(&librespot_core::Error::aborted("connection closed")));
    }

    #[test]
    fn an_accounts_name_and_picture_are_read() {
        let me = read_profile(&serde_json::json!({ "name": " Ann ", "image_url": "spotify:image:ab12" }), "ann");
        assert_eq!((me.name.as_str(), me.cover), ("Ann", format!("{IMAGES}ab12")));
        assert_eq!(read_profile(&serde_json::json!({ "name": null }), "ann"), Me::default());
        // Someone without a name has their id there.
        assert_eq!(read_profile(&serde_json::json!({ "name": "x81k" }), "x81k"), Me::default());
        assert_eq!(read_profile(&serde_json::json!({ "name": "Spotify" }), "spotify").name, "Spotify");
    }

    #[test]
    fn an_album_says_whose_it_is_and_when_it_came_out() {
        let mut a = metadata::Album::new();
        for (name, id) in [("Ann", 1), ("Bob", 2)] {
            let mut artist = metadata::Artist::new();
            artist.set_name(name.into());
            artist.set_gid(vec![id; 16]);
            a.artist.push(artist);
        }
        a.date.mut_or_insert_default().set_year(1999);
        let maker = read_album_maker(&a);
        assert_eq!((maker.by.as_str(), maker.year), ("Ann, Bob", 1999));
        assert_eq!(Some(maker.by_uri), named("artist", &[1; 16]));
        assert_eq!(read_album_maker(&metadata::Album::new()), Maker { kind: "album".into(), ..Default::default() });
        for (kind, word) in [(Type::ALBUM, "album"), (Type::SINGLE, "single"), (Type::EP, "ep"), (Type::COMPILATION, "compilation"), (Type::AUDIOBOOK, "album")]
        {
            a.set_type(kind);
            assert_eq!(read_album_maker(&a).kind, word);
        }
    }

    #[test]
    fn changes_say_what_who_and_against_which_revision() {
        let c = changes("me", &[1, 2], vec![remove_op(4, "spotify:track:x")]);
        assert_eq!((c.base_revision(), c.deltas[0].info.user()), (&[1u8, 2][..], "me"));
        let rem = &c.deltas[0].ops[0].rem;
        assert_eq!((rem.from_index(), rem.length(), rem.items[0].uri()), (4, 1, "spotify:track:x"));
        let c = changes("me", &[], vec![add_op(&["u".into()], false)]);
        assert!(!c.has_base_revision() && c.deltas[0].ops[0].add.add_last() && c.deltas[0].ops[0].add.items[0].attributes.timestamp() > 0);
    }

    #[test]
    fn a_new_playlist_is_on_the_profile_only_when_that_was_asked_for() {
        for public in [false, true] {
            let op = first_op("u", public);
            let item = &op.add.items[0];
            assert!(op.add.add_first() && item.uri() == "u" && item.attributes.timestamp() > 0);
            // Left out altogether otherwise.
            assert_eq!((item.attributes.has_public(), item.attributes.public()), (public, public));
        }
    }

    #[test]
    fn a_profile_gives_its_public_playlists() {
        let reply = serde_json::json!({ "name": "Ann", "public_playlists": [
            { "uri": "spotify:playlist:37i9dQZF1DXcBWIGoYBM5M", "name": "Mix", "image_url": "https://p/m", "followers_count": 3 },
            { "uri": "spotify:user:ann:collection", "name": "Liked" },
        ] });
        assert_eq!(
            public_lists(&reply),
            [Thing {
                id: "spotify:playlist:37i9dQZF1DXcBWIGoYBM5M".into(),
                name: "Mix".into(),
                by: "Playlist".into(),
                cover: "https://p/m".into(),
                ..Default::default()
            }]
        );
        assert!(public_lists(&serde_json::json!({ "name": "Ann" })).is_empty());
    }
}
