//! The messages between Sanguine's window and this engine: one JSON object per line.

use serde::{Deserialize, Serialize};

use crate::blocked::Ban;
use crate::settings::Settings;

/// The two requests a search is made of: its songs, and the best match with some of every kind.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Songs,
    Rest,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum Ask {
    Connect,
    SignOut,
    /// The window is open and drew its first picture. An update waits for that.
    Ready,
    /// Fetch the newer version that was found and put it in this one's place.
    Update,
    /// Look for a newer version now, and say what came of it.
    CheckUpdates,
    /// Open the page with every version in the browser.
    OpenReleases,
    /// Have the person pick a theme's file and add it, put the one that waits in the place of one they have, remove one, or
    /// save one as a file: with `own` the person's own changes over it, for "" those alone.
    AddTheme,
    ReplaceTheme,
    RemoveTheme {
        id: String,
    },
    ExportTheme {
        id: String,
        own: bool,
        /// Who made it, for others to see, or nothing.
        #[serde(default)]
        maker: String,
    },
    /// Show the files of a theme, or for "" open the person's own changes in a text editor.
    ShowTheme {
        id: String,
    },
    /// Open the page with themes to add.
    MoreThemes,
    /// Have the person pick a picture for their own changes.
    ThemePicture,
    /// The theme that shows, or "", and whether the person's own changes do. The window hears when their files change.
    WearTheme {
        id: String,
        own: bool,
    },
    /// Send the songs of a playlist, album or artist, or of `liked`.
    Load {
        id: String,
    },
    /// The same for the page behind the link the pointer is on. What is saved of it is sent at once. Tried once, and left alone
    /// when it is long. Ends with `guessed`, also when another one is asked for first.
    Guess {
        id: String,
    },
    /// What is on screen that may be opened next, the likeliest first, to be saved as far as Spotify may be asked. It takes the
    /// place of the last such list. Pages are named by their address, `lyrics ` and `radio ` go before the address of a song, and `own` is
    /// the account's own playlists. `seen` is whether anyone sees the window, and `front` whether it is in use. `open` is the page on
    /// screen and `held` those the window has ready: one of these that changes elsewhere is read again at once. No answer.
    Warm {
        ids: Vec<String>,
        seen: bool,
        front: bool,
        #[serde(default)]
        open: String,
        #[serde(default)]
        held: Vec<String>,
    },
    /// Who made a playlist or an album that was opened. Answered as `maker`.
    Maker {
        id: String,
    },
    /// Ask for the picture of a person or an artist, by their address. Answered as `face`.
    Face {
        id: String,
    },
    /// How many people listen to an artist. Answered as `listeners`, or not at all.
    Listeners {
        id: String,
    },
    /// The lyrics of a song. Answered as `lyrics` or `lyrics_failed`.
    Lyrics {
        uri: String,
    },
    /// Someone's profile. `spotify:user:me` is the account's own. Answered as `person`.
    Person {
        id: String,
    },
    /// Find the playlist Spotify makes to go with `of`: a song, an artist or an album. It has none for a playlist.
    /// Answered as `radio` or `no_radio`. Its songs are asked for with `load`.
    Radio {
        of: String,
    },
    /// Search all of Spotify. `songs` is answered as the first songs under the id `search`, `rest` as `found`. A search for
    /// other words gives up the last one of its `part`, which then has no answer.
    Search {
        q: String,
        part: Part,
    },
    /// The rest of what a search found. `songs` is answered as more songs under the id `search`, `rest` as `found_more`.
    SearchMore {
        q: String,
        part: Part,
    },
    /// Have what a search needs beside its words ready. No answer.
    WarmSearch,
    /// Play `context` from `uri` on, or the plain list `uris` from `at` on.
    Play {
        #[serde(default)]
        context: String,
        #[serde(default)]
        uri: String,
        #[serde(default)]
        uris: Vec<String>,
        #[serde(default)]
        at: u32,
        /// Which of the rows holding `uri` in `context`, counted from 0.
        #[serde(default)]
        copy: u32,
        /// The words of the search `uris` were found by, when it found more songs than those.
        #[serde(default)]
        found_by: String,
    },
    Resume,
    Pause,
    Next,
    Previous,
    Seek {
        ms: u32,
    },
    /// 0 to 100.
    Volume {
        percent: u32,
    },
    Shuffle {
        on: bool,
    },
    /// `off`, `context` or `track`.
    Repeat {
        mode: String,
    },
    Queue {
        uri: String,
    },
    Like {
        uri: String,
        on: bool,
    },
    /// Block an artist, since `at` in Unix seconds, or unblock them. Answered as `block_over`.
    Block {
        id: String,
        on: bool,
        at: i64,
    },
    /// Look up who the blocked artists are. Answered as `blocked`.
    NameBlocked,
    /// Ask for the songs coming up. Answered, and kept up to date, as `queue`.
    ShowQueue,
    /// Take the song at `n`, counted from 0, out of what is coming up. It is named too, as the queue may have moved on.
    /// `asked` numbers these, and comes back in the next `queue`.
    RemoveFromQueue {
        n: u32,
        uri: String,
        #[serde(default)]
        uid: String,
        asked: u64,
    },
    /// Puts a song coming up at place `to`, counted without it. The rest is as for `remove_from_queue`.
    MoveInQueue {
        n: u32,
        uri: String,
        #[serde(default)]
        uid: String,
        to: u32,
        asked: u64,
    },
    /// Has the song that the removal numbered `removed` took out come up again, where it was. The rest is as for that.
    PutBack {
        removed: u64,
        asked: u64,
    },
    /// Takes several songs out in one change. Each is named as in `remove_from_queue`, as it is once those before it in `songs` are
    /// out, and they are numbered from `asked` on.
    RemoveAllFromQueue {
        songs: Vec<(u32, String, String)>,
        asked: u64,
    },
    /// The same as `put_back` for the removals numbered `removed`, one after another, in one change and numbered from `asked` on.
    PutAllBack {
        removed: Vec<u64>,
        asked: u64,
    },
    /// Plays a song coming up now, and leaves all others coming up.
    PlayFromQueue {
        n: u32,
        uri: String,
        #[serde(default)]
        uid: String,
        asked: u64,
    },
    /// Jump `n` songs ahead.
    SkipTo {
        n: u32,
    },
    NewPlaylist {
        name: String,
    },
    /// Puts someone else's playlist first in the library, or takes it out again.
    Keep {
        id: String,
        on: bool,
    },
    /// Takes a playlist out of the library.
    DeletePlaylist {
        id: String,
    },
    /// Puts a playlist that was just taken out, or deleted, back in the library: before another, or last when `before` is
    /// empty. Answered as `moved`.
    BringBack {
        id: String,
        before: String,
    },
    AddTo {
        id: String,
        uris: Vec<String>,
    },
    /// Removes one row: the `copy`-th row holding `uri`, counted from 0. `asked` is the window's number for this.
    RemoveFrom {
        id: String,
        uri: String,
        #[serde(default)]
        copy: u32,
        #[serde(default)]
        asked: u64,
    },
    /// Which of the account's own playlists the song `uri` is in, and how many songs each has, from what is known without
    /// asking. Answered as `holders`, and again for a playlist when more is known of it.
    Holders {
        uri: String,
    },
    /// Has the song `uri` in a playlist or not: added at the end unless it is there, or every copy of it taken out.
    /// Answered as `put` once it is done or couldn't be, after what `holders` then says of the playlist.
    Put {
        id: String,
        uri: String,
        on: bool,
    },
    /// Which of the account's own playlists hold the songs `uris`, as `holders` for one. Answered as `among`, with the same `asked`.
    HoldersOf {
        uris: Vec<String>,
        asked: u64,
    },
    /// Has all of `uris` in a playlist, those that aren't in it added at its end in their order, or takes every copy of them out.
    /// This and the next four are answered as `many`. `asked` is the window's number for each, for `restore`.
    PutAll {
        id: String,
        uris: Vec<String>,
        on: bool,
        asked: u64,
    },
    /// Removes several rows, named as in `RemoveFrom`.
    RemoveRows {
        id: String,
        rows: Vec<(String, u32)>,
        asked: u64,
    },
    /// Likes all of `uris`, the first of them the newest, or none.
    LikeAll {
        uris: Vec<String>,
        on: bool,
        asked: u64,
    },
    /// Queues songs in their order.
    QueueAll {
        uris: Vec<String>,
        asked: u64,
    },
    /// Takes back what the one of the first three numbered `asked` did to page `id`, and no more than it did. Answered only when
    /// that fails.
    Restore {
        id: String,
        asked: u64,
    },
    /// Moves one row to just before another, or to the end when `before` is empty. Rows are named
    /// as in `RemoveFrom`.
    MoveIn {
        id: String,
        uri: String,
        #[serde(default)]
        copy: u32,
        #[serde(default)]
        before: String,
        #[serde(default)]
        before_copy: u32,
    },
    /// Adds the song that removal `removed` took out just before the row that `before` and `before_copy` name, or at the
    /// end when `before` is empty or gone. Nothing is added when that removal came to nothing.
    InsertIn {
        id: String,
        uri: String,
        #[serde(default)]
        before: String,
        #[serde(default)]
        before_copy: u32,
        #[serde(default)]
        removed: u64,
    },
    Rename {
        id: String,
        name: String,
    },
    /// Have the person pick a picture for playlist `id`. Answered as `cover_picked`, unless they think better of it.
    PickCover {
        id: String,
    },
    /// Gives a playlist the cover the window made, at the address it was told for that. Answered as `settled`.
    SetCover {
        id: String,
        made: String,
    },
    /// Takes that away, so that Spotify's own is back. Answered as `settled`.
    RemoveCover {
        id: String,
    },
    /// Moves a playlist to just before another in the library, or to the end when `before` is empty.
    /// Answered as `moved`.
    MovePlaylist {
        id: String,
        before: String,
    },
    /// Find the picture at `url`. Answered with the same `key` as `cover`, or as `cover_away` when it isn't on disk and
    /// `download` doesn't say to get it.
    Cover {
        key: String,
        url: String,
        download: bool,
    },
    /// Saves the person's Soloist key and starts the sound.
    SoloistKey {
        key: String,
    },
    /// Opens the page where a Soloist key is made.
    OpenKeyPage,
    /// Opens the page of Spotify's website where something about the account is set.
    OpenAccountPage {
        page: AccountPage,
    },
    /// Everything set that the engine keeps, at once.
    Set {
        settings: Settings,
    },
    /// How well songs are streamed, from 0, which leaves it to Spotify, to 5, lossless. Answered as `quality`.
    Quality {
        value: u32,
    },
    /// Something about the sound that Spotify keeps. Answered as `tuned`.
    Tune {
        #[serde(flatten)]
        tune: Tune,
    },
    /// Start the player again at once for what is waiting, and bring the music back.
    ApplyNow,
    /// Keep the list of the account's other devices up to date, for as long as someone looks at it. Answered as `others`.
    WatchOthers {
        on: bool,
    },
    /// Search the home network once for speakers and TVs. Answered as `others`.
    FindNearby,
    /// Move the music, as it is, to the device `id`, or to this computer when that is empty. Answered as `others`.
    MoveTo {
        id: String,
    },
    /// Look up what the settings show: where the sound can go, and how much room everything takes.
    LookAround,
    /// Throw away the saved songs and pictures, and what was played.
    ClearCache,
    /// Note on this computer that something was played. `started` when it was itself, and not a song of it in
    /// another list. Answered as `plays`.
    Played {
        #[serde(flatten)]
        thing: Thing,
        started: bool,
    },
    /// Home was opened.
    Home,
    /// The person came back to the window. Looks whether anything changed elsewhere, on page `open` too, and
    /// for a newer version if it is time.
    CatchUp {
        open: String,
    },
    /// A playlist that was loaded before is open again. Looks whether it changed.
    LookAt {
        id: String,
    },
    /// Something changed elsewhere. Never sent by the window.
    #[serde(skip)]
    Changed(crate::news::Change),
    /// Open Sanguine when the person logs in: `no`, `yes` or `minimized`.
    AtLogin {
        how: String,
    },
    /// Show a text file that came with Sanguine.
    OpenText {
        path: String,
    },
}

/// Something about the sound that Spotify keeps, and what it is set to. See `tuning`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(tag = "what", content = "to", rename_all = "snake_case")]
pub enum Tune {
    Gapless(bool),
    Crossfade(bool),
    /// In seconds.
    CrossfadeFor(u32),
}

/// What only Spotify's website can change about the account.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum AccountPage {
    Overview,
    LoginMethods,
    Apps,
    Privacy,
}

impl AccountPage {
    /// Where Spotify's own app sends people for it.
    pub fn address(self) -> &'static str {
        match self {
            AccountPage::Overview => "https://spotify.com/account/overview/",
            AccountPage::LoginMethods => "https://www.spotify.com/account/login-methods/",
            AccountPage::Apps => "https://www.spotify.com/account/apps/",
            AccountPage::Privacy => "https://www.spotify.com/account/privacy/",
        }
    }
}

/// A playlist, album or artist with its cover, and the quiet line under its name.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Thing {
    pub id: String,
    pub name: String,
    pub by: String,
    /// The first artist of an album, where that is known.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by_uri: String,
    pub cover: String,
}

/// The best match of a search. Without one its `id` is empty, and a song's is that of one of the songs beside it.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Top {
    #[serde(flatten)]
    pub thing: Thing,
    /// An album's, as in `Maker`.
    pub year: i32,
    pub kind: String,
}

/// A row of covers under a heading. `key` tells the window which of its own it stands in for.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Shelf {
    pub key: String,
    pub title: String,
    pub things: Vec<Thing>,
}

/// Something that was played on this computer: when last, in Unix ms, and how often.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Play {
    #[serde(flatten)]
    pub thing: Thing,
    pub at: u64,
    pub times: u64,
    pub started: bool,
}

/// Somewhere the sound can go: the system's name for it, and the one people know.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

/// Another device of the account that can play. `kind` is `computer`, `phone`, `tablet`, `speaker`, `tv`, `console`, `car` or
/// `watch`, and `why` is why the music can't go there: `offline`, `closed` when it takes no orders, or nothing.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Other {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub why: &'static str,
    /// Whether it is a Google Cast device.
    #[serde(skip)]
    pub cast: bool,
}

/// A device of the home network that isn't in the account. `via` is `cast` or `connect`, and `why` is `closed` when it takes no
/// login this app knows.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NearOne {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub via: &'static str,
    pub why: &'static str,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Near {
    /// How the last search went, or nothing before the first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub looking: Option<Looking>,
    pub list: Vec<NearOne>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Looking {
    #[default]
    Now,
    Done,
    Failed,
}

/// The other devices. `on` is the one that has the music, or empty when none of them has, and `moving` where it is on its
/// way to, empty for this computer. `cannot` is what the one at `on` doesn't let anyone do: `play`, `seek`, `next`,
/// `previous`, `shuffle`, `repeat`, `queue`, `unqueue`, `reorder` or `volume`.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Others {
    pub looking: Looking,
    pub list: Vec<Other>,
    pub on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moving: Option<String>,
    pub cannot: Vec<&'static str>,
    /// Those of the home network, which are looked for only when `find_nearby` asks for it.
    pub near: Near,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Song {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub artist_uri: String,
    pub album: String,
    pub album_uri: String,
    pub cover: String,
    pub ms: u32,
    /// Whether it is marked explicit; nothing when that isn't known, as in a library saved by an older Sanguine.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explicit: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub cover: String,
    /// Whether this account made it, and so may change it.
    #[serde(default)]
    pub mine: bool,
    /// The account that made it, for looking its name up. Never shown.
    #[serde(default)]
    pub owner: String,
    /// Whether Spotify makes it for this person, such as a Daily Mix.
    #[serde(default)]
    pub for_you: bool,
    /// Whether one of the account's own shows on its profile. Nothing for others, and in a library saved by an older Sanguine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
    /// Whether one of someone else's shows on the account's profile too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shown: bool,
    /// Whether its cover is a picture someone gave it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pictured: bool,
}

/// What of a playlist was changed.
#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Settled {
    Name,
    Cover,
    /// It was taken out of the library.
    Gone,
}

/// A playlist, how many songs it has, and how many times one song is among them, when that is known.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Holder {
    pub id: String,
    pub songs: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has: Option<usize>,
}

/// Who made a playlist or an album. All of it is empty when that can't be had.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Maker {
    pub by: String,
    /// The artist's address, for an album.
    pub by_uri: String,
    /// When an album came out; 0 when Spotify doesn't say.
    pub year: i32,
    /// `album`, `single`, `ep` or `compilation`, for an album.
    pub kind: String,
    /// Whether anyone may see it, for a person's playlist. Nothing when that isn't known, and for one by Spotify.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
}

/// The lyrics of a song: each line with when it starts, in ms, in their order. `by` is who has them, and `rtl` whether
/// they are read from the right. Without `timed` the times mean nothing.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Lyrics {
    pub timed: bool,
    pub rtl: bool,
    pub by: String,
    pub lines: Vec<(u32, String)>,
}

/// Whose account it is, as they show themselves on Spotify, and whether Spotify said it has Premium. The first two
/// may be empty.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Me {
    pub name: String,
    pub cover: String,
    #[serde(default)]
    pub premium: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub cover: String,
    pub year: i32,
    /// `album`, `single`, `ep` or `compilation`.
    pub kind: String,
    /// How many songs are on it; 0 when Spotify doesn't say.
    pub songs: usize,
}

/// A song that is coming up, and why: `queue`, `context` or `autoplay`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Queued {
    #[serde(flatten)]
    pub song: Song,
    pub from: String,
    /// The player's name for this place in its queue. The same song twice has two.
    pub uid: String,
}

/// Everything the player bar shows. `position_ms` was true at `at_ms`, in Unix time.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Player {
    pub status: Status,
    pub track: Song,
    pub position_ms: u32,
    pub at_ms: u64,
    pub volume: u32,
    pub shuffle: bool,
    pub repeat: String,
    pub error: String,
    /// The page it plays from, as the window knows it. Empty for songs that were handed over as they are.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub context: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Idle,
    Loading,
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeNews {
    Added,
    /// There is one of that name already.
    There,
    Refused,
    Removed,
    Saved,
    Unsaved,
    /// A file of what shows was saved in another program.
    Changed,
    /// The picture that was picked can't be used.
    Unused,
}

#[derive(Debug, Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Tell {
    /// `out`, `asking`, `connecting`, `in`, `failed`, or `ended` when the saved login is gone, with `why`
    /// empty when it only ran out. While `asking`, `link` is Spotify's page, and `why` says when no browser opened it.
    Account {
        state: &'static str,
        why: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        link: String,
    },
    Playlists {
        list: Vec<Playlist>,
    },
    Songs {
        id: String,
        name: String,
        songs: Vec<Song>,
        first: bool,
        done: bool,
    },
    SongsFailed {
        id: String,
        why: String,
    },
    /// What the search for `q` found: the best match, and some of each kind. `by` is who made it.
    Found {
        q: String,
        top: Top,
        songs: Vec<Song>,
        artists: Vec<Thing>,
        albums: Vec<Thing>,
        playlists: Vec<Thing>,
    },
    /// More of each kind, after those in `found`. All empty, and not `done`, when they couldn't be had.
    FoundMore {
        q: String,
        artists: Vec<Thing>,
        albums: Vec<Thing>,
        playlists: Vec<Thing>,
        done: bool,
    },
    /// One part of the search for `q` couldn't be had. `why` is for the person.
    SearchFailed {
        q: String,
        part: Part,
        why: &'static str,
    },
    /// The radio of `of`. When only its address could be had, the rest of it is empty.
    Radio {
        of: String,
        list: Playlist,
    },
    /// There is no radio of `of`, or it couldn't be had now. The two say so as in `notice`.
    NoRadio {
        of: String,
        why: &'static str,
        fix: &'static str,
    },
    /// A guess is over. `done` when what was sent is all of the page as Spotify has it.
    Guessed {
        id: String,
        done: bool,
    },
    Player {
        player: Player,
    },
    /// The song asked for with `play_from_queue` doesn't play. What does comes next.
    NotPlayed {},
    Liked {
        uri: String,
        on: bool,
    },
    /// Who is blocked, the last one first. `here` once Spotify's list is known, and `failed` when that or some names couldn't be had.
    Blocked {
        list: Vec<Ban>,
        here: bool,
        failed: bool,
    },
    /// A `block` is over, and whether it was done. `offline` when it wasn't for want of a connection.
    BlockOver {
        id: String,
        on: bool,
        done: bool,
        offline: bool,
    },
    /// A playlist was just made; the list of playlists that holds it came first.
    Created {
        id: String,
    },
    /// The playlist asked for as `name` wasn't made.
    NotCreated {
        name: String,
        why: String,
    },
    /// What is known of some of the account's own playlists and the song `uri`.
    Holders {
        uri: String,
        lists: Vec<Holder>,
    },
    /// The same for several songs: `has` is how many of them are in the playlist, each counted once.
    Among {
        asked: u64,
        lists: Vec<Holder>,
    },
    /// A change of many songs is over: `made` of them were changed and `left` couldn't be, which are the last ones. `offline`
    /// when that is for want of a connection.
    Many {
        asked: u64,
        made: usize,
        left: usize,
        offline: bool,
    },
    /// One `put` is over. There is one of these for each, in their order.
    Put {
        id: String,
        uri: String,
    },
    /// A playlist was moved, or couldn't be. The list of playlists as it now stands comes next.
    Moved {
        id: String,
    },
    /// A change of playlist `id` is over, made or not. The list that follows has it as it is.
    Settled {
        id: String,
        what: Settled,
    },
    /// Spotify has the cover `made` for playlist `id` now. The list that follows has its own address for it.
    CoverTaken {
        id: String,
        made: String,
    },
    /// The person picked the picture in the file `path` for playlist `id`. The window makes a cover of it in the file `to`, which
    /// goes by the address `made`.
    CoverPicked {
        id: String,
        path: String,
        to: String,
        made: String,
    },
    /// `removed` is the number of the last change to the queue that this knows of.
    Queue {
        songs: Vec<Queued>,
        removed: u64,
    },
    /// An artist's photo, if there is one, and what they released, the newest first.
    Albums {
        id: String,
        photo: String,
        albums: Vec<Album>,
    },
    /// They couldn't be had. The window keeps room for them until it hears.
    AlbumsFailed {
        id: String,
    },
    /// The picture of a person or an artist, or "" for one who has none.
    Face {
        id: String,
        photo: String,
    },
    /// How many people listened to an artist in the last month.
    Listeners {
        id: String,
        count: u64,
    },
    /// The lyrics of the song `uri`, without lines when it has none.
    Lyrics {
        uri: String,
        #[serde(flatten)]
        lyrics: Lyrics,
    },
    /// They couldn't be had.
    LyricsFailed {
        uri: String,
    },
    /// What someone shows on their profile: their name, their picture and their public playlists. Of very many only
    /// some come, and `total` is how many there are.
    Person {
        id: String,
        name: String,
        cover: String,
        lists: Vec<Thing>,
        total: u64,
    },
    /// A picture is in the file at `path`.
    Cover {
        key: String,
        path: String,
    },
    /// The picture asked for as `key` isn't on disk.
    CoverAway {
        key: String,
    },
    /// The picture asked for as `key` couldn't be had.
    CoverLost {
        key: String,
    },
    /// Whether the sound is waiting for the person's Soloist key, and what was wrong with the last one.
    Sound {
        needs_key: bool,
        why: &'static str,
    },
    /// Something went wrong, and `fix` says what to do about it. `of` is the request it went wrong with, when it was one that
    /// can be made again, or whose outcome the window already showed. The window says itself what went well.
    Notice {
        why: &'static str,
        fix: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        of: Option<Ask>,
    },
    /// A picture was picked and put beside the person's own changes. So many pixels large.
    Picked {
        name: String,
        wide: u32,
        high: u32,
    },
    /// What became of a theme. `why` is one of the words of `themes::pack::Fault`.
    Theme {
        news: ThemeNews,
        #[serde(skip_serializing_if = "String::is_empty")]
        id: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        name: String,
        #[serde(skip_serializing_if = "str::is_empty")]
        why: &'static str,
    },
    Me(Me),
    /// The photos known of artists: the address of each artist, and of their photo.
    Photos {
        list: Vec<(String, String)>,
    },
    Maker {
        id: String,
        #[serde(flatten)]
        maker: Maker,
    },
    /// What is set. `waiting` while the running player has yet to be started again for it, and `applying`
    /// from being told to do so at once until the music is back.
    /// `volume_fixed` while the player takes no volume from here.
    Settings {
        settings: Settings,
        waiting: bool,
        applying: bool,
        volume_fixed: bool,
    },
    /// The computer: whether its desktop is `dark` or `light`, how Sanguine opens at login, and whether it can
    /// say which song plays. Empty for what it doesn't say or can't do. `offset` is how many minutes its clock is
    /// ahead of UTC. `updates` is whether this copy can replace itself with a newer one, and `notes` what was new in it.
    Computer {
        version: String,
        offset: i32,
        look: &'static str,
        /// Whether the desktop asks for less motion, for the moving pictures of themes.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        calm: bool,
        at_login: &'static str,
        notifies: bool,
        updates: bool,
        notes: crate::update::notice::Notes,
    },
    /// What was played on this computer, as far back as `plays` remembers.
    Plays {
        list: Vec<Play>,
    },
    /// The shelves of Spotify's own home.
    Home {
        shelves: Vec<Shelf>,
    },
    /// Where the sound can go.
    Devices {
        list: Vec<Device>,
    },
    Others(Others),
    /// How well songs are streamed, as in the request. Not told when Spotify doesn't say.
    Quality {
        value: u32,
    },
    /// What one of these is now, and whether Spotify kept it so when something else was asked for.
    Tuned {
        #[serde(flatten)]
        tune: Tune,
        refused: bool,
    },
    /// How far a newer version is.
    Update(crate::update::State),
    /// What came of looking for a newer version when the person asked: nothing newer, or why it can't be said.
    UpdateChecked {
        fault: Option<crate::update::Fault>,
    },
    /// The window is to close: a newer version waits to take its place.
    Leave,
    /// How much room the saved songs and pictures take, in bytes.
    Storage {
        songs: u64,
        pictures: u64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_are_read_as_the_window_writes_them() {
        let ask = |s: &str| serde_json::from_str::<Ask>(s).unwrap();
        assert_eq!(ask(r#"{"do":"connect"}"#), Ask::Connect);
        assert_eq!(ask(r#"{"do":"seek","ms":5}"#), Ask::Seek { ms: 5 });
        assert_eq!(
            ask(r#"{"do":"play","uris":["a","b"],"at":1}"#),
            Ask::Play { context: String::new(), uri: String::new(), uris: vec!["a".into(), "b".into()], at: 1, copy: 0, found_by: String::new() }
        );
        assert_eq!(ask(r#"{"do":"remove_from","id":"p","uri":"u"}"#), Ask::RemoveFrom { id: "p".into(), uri: "u".into(), copy: 0, asked: 0 });
        assert_eq!(ask(r#"{"do":"move_playlist","id":"p","before":""}"#), Ask::MovePlaylist { id: "p".into(), before: String::new() });
        assert_eq!(ask(r#"{"do":"holders","uri":"u"}"#), Ask::Holders { uri: "u".into() });
        assert_eq!(ask(r#"{"do":"put","id":"p","uri":"u","on":true}"#), Ask::Put { id: "p".into(), uri: "u".into(), on: true });
        assert_eq!(ask(r#"{"do":"holders_of","uris":["u"],"asked":4}"#), Ask::HoldersOf { uris: vec!["u".into()], asked: 4 });
        assert_eq!(
            ask(r#"{"do":"put_all","id":"p","uris":["u","v"],"on":true,"asked":4}"#),
            Ask::PutAll { id: "p".into(), uris: vec!["u".into(), "v".into()], on: true, asked: 4 }
        );
        assert_eq!(
            ask(r#"{"do":"remove_rows","id":"p","rows":[["u",0],["u",1]],"asked":5}"#),
            Ask::RemoveRows { id: "p".into(), rows: vec![("u".into(), 0), ("u".into(), 1)], asked: 5 }
        );
        assert_eq!(ask(r#"{"do":"like_all","uris":["u"],"on":false,"asked":6}"#), Ask::LikeAll { uris: vec!["u".into()], on: false, asked: 6 });
        assert_eq!(ask(r#"{"do":"queue_all","uris":["u"],"asked":7}"#), Ask::QueueAll { uris: vec!["u".into()], asked: 7 });
        assert_eq!(ask(r#"{"do":"restore","id":"p","asked":5}"#), Ask::Restore { id: "p".into(), asked: 5 });
        assert_eq!(ask(r#"{"do":"show_queue"}"#), Ask::ShowQueue);
        assert_eq!(
            ask(r#"{"do":"remove_from_queue","n":2,"uri":"u","uid":"71","asked":3}"#),
            Ask::RemoveFromQueue { n: 2, uri: "u".into(), uid: "71".into(), asked: 3 }
        );
        assert_eq!(ask(r#"{"do":"put_back","removed":2,"asked":3}"#), Ask::PutBack { removed: 2, asked: 3 });
        let songs = vec![(4, "u".to_string(), "71".to_string()), (2, "v".into(), "72".into())];
        assert_eq!(ask(r#"{"do":"remove_all_from_queue","songs":[[4,"u","71"],[2,"v","72"]],"asked":3}"#), Ask::RemoveAllFromQueue { songs, asked: 3 });
        assert_eq!(ask(r#"{"do":"put_all_back","removed":[4,3],"asked":5}"#), Ask::PutAllBack { removed: vec![4, 3], asked: 5 });
        assert_eq!(ask(r#"{"do":"bring_back","id":"p","before":"q"}"#), Ask::BringBack { id: "p".into(), before: "q".into() });
        assert_eq!(
            ask(r#"{"do":"insert_in","id":"p","uri":"u","before":"b","before_copy":1,"removed":5}"#),
            Ask::InsertIn { id: "p".into(), uri: "u".into(), before: "b".into(), before_copy: 1, removed: 5 }
        );
        assert_eq!(ask(r#"{"do":"guess","id":"p"}"#), Ask::Guess { id: "p".into() });
        assert_eq!(ask(r#"{"do":"home"}"#), Ask::Home);
        assert_eq!(ask(r#"{"do":"search","q":"w","part":"songs"}"#), Ask::Search { q: "w".into(), part: Part::Songs });
        assert_eq!(ask(r#"{"do":"search_more","q":"w","part":"rest"}"#), Ask::SearchMore { q: "w".into(), part: Part::Rest });
        assert_eq!(ask(r#"{"do":"warm_search"}"#), Ask::WarmSearch);
        assert_eq!(
            ask(r#"{"do":"warm","ids":["own"],"seen":true,"front":false}"#),
            Ask::Warm { ids: vec!["own".into()], seen: true, front: false, open: String::new(), held: Vec::new() }
        );
        let thing = Thing { id: "p".into(), name: "P".into(), by: "b".into(), cover: "c".into(), ..Default::default() };
        assert_eq!(ask(r#"{"do":"played","id":"p","name":"P","by":"b","cover":"c","started":true}"#), Ask::Played { thing: thing.clone(), started: true });
        let line = serde_json::to_string(&Tell::Plays { list: vec![Play { thing, at: 5, times: 2, started: true }] }).unwrap();
        assert_eq!(line, r#"{"t":"plays","list":[{"id":"p","name":"P","by":"b","cover":"c","at":5,"times":2,"started":true}]}"#);
        assert_eq!(ask(r#"{"do":"maker","id":"p"}"#), Ask::Maker { id: "p".into() });
        assert_eq!(ask(r#"{"do":"face","id":"a"}"#), Ask::Face { id: "a".into() });
        assert_eq!(serde_json::to_string(&Tell::Face { id: "a".into(), photo: "p".into() }).unwrap(), r#"{"t":"face","id":"a","photo":"p"}"#);
        assert_eq!(ask(r#"{"do":"listeners","id":"a"}"#), Ask::Listeners { id: "a".into() });
        assert_eq!(ask(r#"{"do":"lyrics","uri":"u"}"#), Ask::Lyrics { uri: "u".into() });
        assert_eq!(ask(r#"{"do":"person","id":"u"}"#), Ask::Person { id: "u".into() });
        assert_eq!(serde_json::to_string(&Tell::Listeners { id: "a".into(), count: 7 }).unwrap(), r#"{"t":"listeners","id":"a","count":7}"#);
        assert_eq!(ask(r#"{"do":"radio","of":"u"}"#), Ask::Radio { of: "u".into() });
        assert_eq!(ask(r#"{"do":"keep","id":"p","on":true}"#), Ask::Keep { id: "p".into(), on: true });
        assert_eq!(ask(r#"{"do":"set","settings":{"level":"loud"}}"#), Ask::Set { settings: Settings { level: "loud".into(), ..Default::default() } });
        assert_eq!(ask(r#"{"do":"at_login","how":"yes"}"#), Ask::AtLogin { how: "yes".into() });
        assert_eq!(ask(r#"{"do":"quality","value":3}"#), Ask::Quality { value: 3 });
        assert_eq!(ask(r#"{"do":"tune","what":"crossfade_for","to":7}"#), Ask::Tune { tune: Tune::CrossfadeFor(7) });
        assert_eq!(
            serde_json::to_string(&Tell::Tuned { tune: Tune::Gapless(true), refused: false }).unwrap(),
            r#"{"t":"tuned","what":"gapless","to":true,"refused":false}"#
        );
        assert_eq!(ask(r#"{"do":"open_account_page","page":"login_methods"}"#), Ask::OpenAccountPage { page: AccountPage::LoginMethods });
        // The window can only name a page, never an address.
        assert!(serde_json::from_str::<Ask>(r#"{"do":"open_account_page","page":"https://example.com"}"#).is_err());
        assert!(serde_json::from_str::<Ask>("nonsense").is_err());
    }

    #[test]
    fn tells_keep_their_shape() {
        let line = serde_json::to_string(&Tell::Player { player: Player { status: Status::Playing, ..Default::default() } }).unwrap();
        assert!(line.starts_with(r#"{"t":"player","player":{"status":"playing","track":{"uri":"#), "{line}");
        let line = serde_json::to_string(&Tell::Account { state: "in", why: String::new(), link: String::new() }).unwrap();
        assert_eq!(line, r#"{"t":"account","state":"in","why":""}"#);
        let line = serde_json::to_string(&Tell::NotCreated { name: "n".into(), why: "w".into() }).unwrap();
        assert_eq!(line, r#"{"t":"not_created","name":"n","why":"w"}"#);
        let line = serde_json::to_string(&Tell::Notice { why: "w", fix: "", of: None }).unwrap();
        assert_eq!(line, r#"{"t":"notice","why":"w","fix":""}"#);
        let line = serde_json::to_string(&Tell::Notice { why: "w", fix: "f", of: Some(Ask::Put { id: "p".into(), uri: "u".into(), on: true }) }).unwrap();
        assert_eq!(line, r#"{"t":"notice","why":"w","fix":"f","of":{"do":"put","id":"p","uri":"u","on":true}}"#);
        let line = serde_json::to_string(&Tell::Me(Me { name: "A".into(), cover: "c".into(), premium: true })).unwrap();
        assert_eq!(line, r#"{"t":"me","name":"A","cover":"c","premium":true}"#);
        let line = serde_json::to_string(&Tell::Photos { list: vec![("a".into(), "p".into())] }).unwrap();
        assert_eq!(line, r#"{"t":"photos","list":[["a","p"]]}"#);
        let line = serde_json::to_string(&Tell::Maker {
            id: "p".into(),
            maker: Maker { by: "A".into(), by_uri: "u".into(), year: 1999, kind: "ep".into(), public: None },
        })
        .unwrap();
        assert_eq!(line, r#"{"t":"maker","id":"p","by":"A","by_uri":"u","year":1999,"kind":"ep"}"#);
        let line = serde_json::to_string(&Tell::Maker { id: "p".into(), maker: Maker { public: Some(false), ..Default::default() } }).unwrap();
        assert_eq!(line, r#"{"t":"maker","id":"p","by":"","by_uri":"","year":0,"kind":"","public":false}"#);
        let line = serde_json::to_string(&Tell::Settings { settings: Settings::default(), waiting: false, applying: false, volume_fixed: false }).unwrap();
        assert_eq!(
            line,
            r#"{"t":"settings","settings":{"normalize":true,"level":"normal","device":"","device_name":"","exclusive":false,"full_volume":false,"cache_mb":1024,"notify":false,"autoplay":true,"explicit":true,"publish":false,"updates":true},"waiting":false,"applying":false,"volume_fixed":false}"#
        );
        let lyrics = Lyrics { timed: true, rtl: false, by: "M".into(), lines: vec![(5, "w".into())] };
        assert_eq!(
            serde_json::to_string(&Tell::Lyrics { uri: "u".into(), lyrics }).unwrap(),
            r#"{"t":"lyrics","uri":"u","timed":true,"rtl":false,"by":"M","lines":[[5,"w"]]}"#
        );
        assert_eq!(serde_json::to_string(&Tell::LyricsFailed { uri: "u".into() }).unwrap(), r#"{"t":"lyrics_failed","uri":"u"}"#);
        let line = serde_json::to_string(&Tell::Radio { of: "u".into(), list: Playlist { id: "p".into(), name: "n".into(), ..Default::default() } }).unwrap();
        assert_eq!(line, r#"{"t":"radio","of":"u","list":{"id":"p","name":"n","cover":"","mine":false,"owner":"","for_you":false}}"#);
        let line = serde_json::to_string(&Tell::NoRadio { of: "u".into(), why: "w", fix: "f" }).unwrap();
        assert_eq!(line, r#"{"t":"no_radio","of":"u","why":"w","fix":"f"}"#);
        let top = Top { thing: Thing { id: "a".into(), ..Default::default() }, year: 1999, kind: "ep".into() };
        let line =
            serde_json::to_string(&Tell::Found { q: "w".into(), top, songs: Vec::new(), artists: Vec::new(), albums: Vec::new(), playlists: Vec::new() })
                .unwrap();
        assert_eq!(
            line,
            r#"{"t":"found","q":"w","top":{"id":"a","name":"","by":"","cover":"","year":1999,"kind":"ep"},"songs":[],"artists":[],"albums":[],"playlists":[]}"#
        );
        assert_eq!(
            serde_json::to_string(&Tell::SearchFailed { q: "w".into(), part: Part::Rest, why: "" }).unwrap(),
            r#"{"t":"search_failed","q":"w","part":"rest","why":""}"#
        );
        let lists = vec![Holder { id: "p".into(), songs: 3, has: Some(0) }, Holder { id: "q".into(), songs: 9, has: None }];
        assert_eq!(
            serde_json::to_string(&Tell::Holders { uri: "u".into(), lists }).unwrap(),
            r#"{"t":"holders","uri":"u","lists":[{"id":"p","songs":3,"has":0},{"id":"q","songs":9}]}"#
        );
        assert_eq!(
            serde_json::to_string(&Tell::Among { asked: 4, lists: vec![Holder { id: "p".into(), songs: 3, has: Some(2) }] }).unwrap(),
            r#"{"t":"among","asked":4,"lists":[{"id":"p","songs":3,"has":2}]}"#
        );
        assert_eq!(
            serde_json::to_string(&Tell::Many { asked: 4, made: 100, left: 20, offline: false }).unwrap(),
            r#"{"t":"many","asked":4,"made":100,"left":20,"offline":false}"#
        );
        assert_eq!(serde_json::to_string(&Tell::Put { id: "p".into(), uri: "u".into() }).unwrap(), r#"{"t":"put","id":"p","uri":"u"}"#);
        assert_eq!(serde_json::to_string(&Tell::Settled { id: "p".into(), what: Settled::Cover }).unwrap(), r#"{"t":"settled","id":"p","what":"cover"}"#);
        assert_eq!(
            [r#"{"do":"catch_up","open":"p"}"#, r#"{"do":"look_at","id":"p"}"#].map(|line| serde_json::from_str::<Ask>(line).unwrap()),
            [Ask::CatchUp { open: "p".into() }, Ask::LookAt { id: "p".into() }]
        );
        assert_eq!(serde_json::to_string(&Tell::Moved { id: "p".into() }).unwrap(), r#"{"t":"moved","id":"p"}"#);
        let line = serde_json::to_string(&Tell::Guessed { id: "p".into(), done: true }).unwrap();
        assert_eq!(line, r#"{"t":"guessed","id":"p","done":true}"#);
        assert_eq!(serde_json::to_string(&Tell::Quality { value: 3 }).unwrap(), r#"{"t":"quality","value":3}"#);
        let queued = Queued { song: Song { uri: "u".into(), ..Default::default() }, from: "queue".into(), uid: "71".into() };
        let line = serde_json::to_string(&Tell::Queue { songs: vec![queued], removed: 3 }).unwrap();
        assert!(line.starts_with(r#"{"t":"queue","songs":[{"uri":"u","#) && line.ends_with(r#""from":"queue","uid":"71"}],"removed":3}"#), "{line}");
    }
}
