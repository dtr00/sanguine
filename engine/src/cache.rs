//! The library as it was last seen, kept on disk so the window has something to show at once.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::marker::PhantomData;
use std::path::PathBuf;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};

use crate::blocked::Ban;
use crate::data_dir;
use crate::library::{RowList, Rows};
use crate::protocol::{Album, Maker, Me, Play, Playlist, Shelf, Song, Thing, Tune};

/// A saved list without its songs, which are handed over one by one as the file is read.
pub struct List {
    pub name: String,
    /// Stands for every song the list held, including any Spotify had no details for.
    mark: Mark,
    /// Whether every song in it says if it is explicit. One saved by an older Sanguine doesn't.
    complete: bool,
}

/// Tells two lists of songs apart without keeping either.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Mark([u8; 32]);

#[derive(Default)]
struct Marking(sha2::Sha256);

impl Marking {
    fn add(&mut self, uri: &str) {
        use sha2::Digest;
        // With its length, so that no two lists run together into the same bytes.
        self.0.update((uri.len() as u64).to_le_bytes());
        self.0.update(uri);
    }

    fn mark(self) -> Mark {
        use sha2::Digest;
        Mark(self.0.finalize().into())
    }
}

impl Mark {
    fn of(uris: &[String]) -> Mark {
        let mut marking = Marking::default();
        uris.iter().for_each(|u| marking.add(u));
        marking.mark()
    }
}

impl List {
    /// Whether it says all there is to know about its songs.
    pub fn is_whole(&self) -> bool {
        self.complete
    }

    /// Whether it is as Spotify has it now, and says all there is to know about its songs.
    pub fn is_still(&self, uris: &[String]) -> bool {
        self.complete && self.mark == Mark::of(uris)
    }
}

fn dir() -> PathBuf {
    data_dir().join("library")
}

/// One file per list, named after its address with anything unusual swapped out.
fn file(id: &str) -> PathBuf {
    let safe: String = id.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    dir().join(format!("{safe}.json"))
}

/// Writes beside the file and moves it over, so a crash never leaves half a file.
fn replace(path: PathBuf, write: impl FnOnce(&mut BufWriter<File>) -> std::io::Result<()>) {
    let replace = || -> std::io::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap_or(&path))?;
        let new = path.with_extension("new");
        let mut file = BufWriter::new(File::create(&new)?);
        write(&mut file)?;
        file.flush()?;
        std::fs::rename(new, &path)
    };
    if let Err(e) = replace() {
        log::warn!("could not save {}: {e}", path.display());
    }
}

pub fn save<T: Serialize>(path: PathBuf, what: &T) {
    replace(path, |file| Ok(serde_json::to_writer(file, what)?));
}

fn load<T: for<'a> Deserialize<'a>>(path: PathBuf) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub fn save_playlists(list: &[Playlist]) {
    save(dir().join("playlists.json"), &list);
}

pub fn playlists() -> Option<Vec<Playlist>> {
    load(dir().join("playlists.json"))
}

pub fn save_me(me: &Me) {
    save(dir().join("me.json"), me);
}

pub fn me() -> Option<Me> {
    load(dir().join("me.json"))
}

pub fn save_blocked(list: &[Ban]) {
    save(dir().join("blocked.json"), &list);
}

pub fn blocked() -> Option<Vec<Ban>> {
    load(dir().join("blocked.json"))
}

pub fn save_plays(plays: &[Play]) {
    save(dir().join("plays.json"), &plays);
}

pub fn plays() -> Vec<Play> {
    load(dir().join("plays.json")).unwrap_or_default()
}

pub fn save_home(shelves: &[Shelf]) {
    save(dir().join("home.json"), &shelves);
}

pub fn home() -> Option<Vec<Shelf>> {
    load(dir().join("home.json"))
}

/// The address of the playlist that Liked Songs are to Spotify's player.
pub fn save_liked(address: &str) {
    save(dir().join("liked-address.json"), &address);
}

pub fn liked() -> String {
    load(dir().join("liked-address.json")).unwrap_or_default()
}

/// Who made what: albums by their address, and people by `user` and their id. A person's playlist is there under its own
/// address with whether it is public.
pub fn save_makers(makers: &HashMap<String, Maker>) {
    save(dir().join("makers.json"), makers);
}

pub fn makers() -> HashMap<String, Maker> {
    let mut makers: HashMap<String, Maker> = load(dir().join("makers.json")).unwrap_or_default();
    // Where Spotify's answer said nothing, this run may do better.
    makers.retain(|key, m| !key.starts_with("spotify:playlist:") || m.public.is_some());
    makers
}

/// The photos of artists that were opened, by their address.
pub fn save_photos(photos: &HashMap<String, String>) {
    save(dir().join("photos.json"), photos);
}

pub fn photos() -> HashMap<String, String> {
    load(dir().join("photos.json")).unwrap_or_default()
}

/// An artist's photo and releases, as the window is told them.
pub fn save_albums(id: &str, photo: &str, albums: &[Album]) {
    save(albums_file(id), &(photo, albums));
}

pub fn albums(id: &str) -> Option<(String, Vec<Album>)> {
    load(albums_file(id))
}

fn albums_file(id: &str) -> PathBuf {
    file(&format!("albums {id}"))
}

/// The streaming quality and the rest of what Spotify keeps about the sound, as it last said.
pub fn save_quality(value: u32) {
    save(dir().join("quality.json"), &value);
}

pub fn quality() -> Option<u32> {
    load(dir().join("quality.json"))
}

pub fn save_tunes(tunes: &[Tune]) {
    save(dir().join("tunes.json"), &tunes);
}

pub fn tunes() -> Option<Vec<Tune>> {
    load(dir().join("tunes.json"))
}

/// Someone's name, picture and public playlists, and how many of those there are.
pub type Person = (Me, Vec<Thing>, u64);

pub fn save_person(id: &str, them: &Person) {
    save(person_file(id), them);
}

pub fn person(id: &str) -> Option<Person> {
    load(person_file(id))
}

fn person_file(id: &str) -> PathBuf {
    file(&format!("person {id}"))
}

/// The radios that were found, by what they go with, and when.
pub fn save_radios(radios: &HashMap<String, (Playlist, u64)>) {
    save(dir().join("radios.json"), radios);
}

pub fn radios() -> HashMap<String, (Playlist, u64)> {
    load(dir().join("radios.json")).unwrap_or_default()
}

/// Kept of each kind of small thing about pages. They are written whole each time, and only ever added to.
const MOST_NOTES: usize = 3000;

/// Makes room in `notes` once it is full, by leaving out every other one of those that `may` go.
pub fn thin<T>(notes: &mut HashMap<String, T>, may: impl Fn(&str) -> bool) {
    if notes.len() >= MOST_NOTES {
        let mut n = 0;
        notes.retain(|key, _| {
            n += 1;
            n % 2 == 0 || !may(key)
        });
    }
}

/// When a file was last written, or found to be as Spotify has it, in Unix ms.
fn written_at(path: PathBuf) -> Option<u64> {
    Some(std::fs::metadata(path).ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64)
}

pub fn list_read(id: &str) -> Option<u64> {
    written_at(file(id))
}

pub fn albums_read(id: &str) -> Option<u64> {
    written_at(albums_file(id))
}

pub fn person_read(id: &str) -> Option<u64> {
    written_at(person_file(id))
}

/// Notes that the saved list `id` is as Spotify has it now.
pub fn still(id: &str) {
    let touched = File::options().append(true).open(file(id)).and_then(|f| f.set_modified(std::time::SystemTime::now()));
    if let Err(e) = touched {
        log::warn!("could not note when a list was read: {e}");
    }
}

/// Notes that page `id` changed since it was saved. It still shows at once, and is read again before it counts as it is.
pub fn doubt(id: &str) {
    if let Ok(file) = File::options().append(true).open(file(id)) {
        let _ = file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(DOUBTED));
    }
}

/// When a page in doubt says that it was read, in Unix ms.
const DOUBTED: u64 = 1000;

pub fn in_doubt(id: &str) -> bool {
    list_read(id).is_some_and(|at| at <= DOUBTED)
}

/// The room for saved pages that nobody opened, in bytes. Past it the ones read longest ago are deleted.
const AHEAD_ROOM: u64 = 20_000_000;

/// The pages that were read ahead and not opened, the one read longest ago first, and how many bytes each takes.
fn ahead_file() -> PathBuf {
    dir().join("ahead.json")
}

/// Notes that page `id` was read ahead of time, and makes room for it. One that was saved `before` and not by this was opened.
pub fn note_ahead(id: &str, saved_before: bool) {
    let mut all: Vec<(String, u64)> = load(ahead_file()).unwrap_or_default();
    let before = all.len();
    all.retain(|(i, _)| i != id);
    if all.len() == before && saved_before {
        return;
    }
    let size = page_files(id).iter().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum();
    all.push((id.into(), size));
    for gone in too_many(&mut all, AHEAD_ROOM) {
        page_files(&gone).into_iter().for_each(|f| drop(std::fs::remove_file(f)));
    }
    save(ahead_file(), &all);
}

/// Takes the first out of `all` until the rest fits in `room`.
fn too_many(all: &mut Vec<(String, u64)>, room: u64) -> Vec<String> {
    let mut whole: u64 = all.iter().map(|(_, size)| size).sum();
    let mut gone = 0;
    while whole > room && gone + 1 < all.len() {
        whole -= all[gone].1;
        gone += 1;
    }
    all.drain(..gone).map(|(id, _)| id).collect()
}

fn page_files(id: &str) -> [PathBuf; 3] {
    [file(id), albums_file(id), rows_file(id)]
}

/// Page `id` was opened, so it is kept like any other that was.
pub fn keep_opened(id: &str) {
    let Some(mut all) = load::<Vec<(String, u64)>>(ahead_file()) else { return };
    let before = all.len();
    all.retain(|(i, _)| i != id);
    if all.len() != before {
        save(ahead_file(), &all);
    }
}

/// How many listen to the artists that were looked at, by their address, and when each was asked, in Unix ms.
pub fn save_listeners(listeners: &HashMap<String, (u64, u64)>) {
    save(dir().join("listeners.json"), listeners);
}

pub fn listeners() -> HashMap<String, (u64, u64)> {
    load(dir().join("listeners.json")).unwrap_or_default()
}

/// Orders of the account's playlists that are remembered.
const ORDERS: usize = 50;

/// Notes every row of the account's list of playlists before it is changed, newest last, so that an
/// order can be put back by hand.
pub fn keep_order(rows: &[String]) {
    let path = dir().join("playlist-orders.json");
    let mut kept: Vec<(u64, Vec<String>)> = load(path.clone()).unwrap_or_default();
    kept.push((crate::now_ms(), rows.to_vec()));
    let extra = kept.len().saturating_sub(ORDERS);
    kept.drain(..extra);
    save(path, &kept);
}

/// Saves a list. `songs` are those there are details for, written as `songs::Known::written` does.
pub fn save_list(id: &str, name: &str, uris: &[String], songs: &[u8]) {
    replace(file(id), |file| write_list(file, name, uris, songs));
}

fn write_list(to: &mut impl Write, name: &str, uris: &[String], songs: &[u8]) -> std::io::Result<()> {
    to.write_all(b"{\"name\":")?;
    serde_json::to_writer(&mut *to, name)?;
    to.write_all(b",\"uris\":")?;
    serde_json::to_writer(&mut *to, uris)?;
    to.write_all(b",\"songs\":[")?;
    to.write_all(songs)?;
    to.write_all(b"]}")
}

/// Reads a saved list, handing its name, which comes first in the file, and each of its songs to `each` on the way.
/// A file that turns out to be broken has handed over the songs before the break, and answers nothing.
pub fn list(id: &str, each: impl FnMut(&str, Song)) -> Option<List> {
    read_list(BufReader::new(File::open(file(id)).ok()?), each)
}

fn read_list(from: impl Read, each: impl FnMut(&str, Song)) -> Option<List> {
    let mut json = serde_json::Deserializer::from_reader(from);
    let saved = Reading(each).deserialize(&mut json).ok()?;
    json.end().ok()?;
    Some(saved)
}

/// Reads a list a piece at a time, so a long one is never in memory whole.
struct Reading<F>(F);

impl<'de, F: FnMut(&str, Song)> DeserializeSeed<'de> for Reading<F> {
    type Value = List;

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<List, D::Error> {
        from.deserialize_map(self)
    }
}

impl<'de, F: FnMut(&str, Song)> Visitor<'de> for Reading<F> {
    type Value = List;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a saved list")
    }

    fn visit_map<A: MapAccess<'de>>(mut self, mut list: A) -> Result<List, A::Error> {
        let (mut name, mut marking, mut parts, mut complete) = (String::new(), Marking::default(), 0, true);
        while let Some(part) = list.next_key::<String>()? {
            match part.as_str() {
                "name" => name = list.next_value()?,
                "uris" => list.next_value_seed(Each(|uri: String| marking.add(&uri), PhantomData))?,
                "songs" => {
                    let each = |song: Song| {
                        complete &= song.explicit.is_some();
                        (self.0)(&name, song)
                    };
                    list.next_value_seed(Each(each, PhantomData))?
                }
                _ => {
                    list.next_value::<IgnoredAny>()?;
                    continue;
                }
            }
            parts += 1;
        }
        if parts != 3 {
            return Err(serde::de::Error::custom("a saved list has a name, addresses and songs"));
        }
        Ok(List { name, mark: marking.mark(), complete })
    }
}

/// What each row of a playlist holds, as it was last read or left. It is beside the saved list, which needs the details of
/// every song and is only there for one that was opened.
pub fn save_rows(id: &str, rows: &Rows) {
    save(rows_file(id), rows);
}

pub fn rows(id: &str) -> Option<Rows> {
    load(rows_file(id))
}

fn rows_file(id: &str) -> PathBuf {
    file(&format!("rows {id}"))
}

/// The addresses of a saved list. They come before its songs, which are most of the file and aren't read.
pub fn addresses(id: &str) -> Option<RowList> {
    read_addresses(BufReader::new(File::open(file(id)).ok()?))
}

fn read_addresses(from: impl Read) -> Option<RowList> {
    let mut found = None;
    let _ = serde_json::Deserializer::from_reader(from).deserialize_map(Addresses(&mut found));
    found
}

struct Addresses<'a>(&'a mut Option<RowList>);

impl<'de> Visitor<'de> for Addresses<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a saved list")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut list: A) -> Result<(), A::Error> {
        while let Some(part) = list.next_key::<String>()? {
            if part == "uris" {
                *self.0 = Some(list.next_value()?);
                // The only way to leave the rest unread.
                return Err(serde::de::Error::custom("that is enough"));
            }
            list.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
}

/// Hands each thing of a list to a function instead of gathering them.
struct Each<T, F>(F, PhantomData<T>);

impl<'de, T: Deserialize<'de>, F: FnMut(T)> DeserializeSeed<'de> for Each<T, F> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<(), D::Error> {
        from.deserialize_seq(self)
    }
}

impl<'de, T: Deserialize<'de>, F: FnMut(T)> Visitor<'de> for Each<T, F> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a list")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut things: A) -> Result<(), A::Error> {
        while let Some(thing) = things.next_element::<T>()? {
            (self.0)(thing);
        }
        Ok(())
    }
}

pub fn clear() {
    let _ = std::fs::remove_dir_all(dir());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_get_safe_file_names() {
        assert!(file("spotify:playlist:a/../b").ends_with("spotify_playlist_a____b.json"));
        assert!(file("liked").ends_with("liked.json"));
    }

    fn song(uri: &str) -> Song {
        Song { uri: uri.into(), title: format!("Title of {uri}"), ms: 5, ..Default::default() }
    }

    fn read(file: &[u8]) -> Option<(List, Vec<Song>)> {
        let mut songs = Vec::new();
        read_list(file, |_, s| songs.push(s)).map(|saved| (saved, songs))
    }

    #[test]
    fn a_list_is_read_back_as_it_was_saved() {
        let uris: Vec<String> = ["a", "gone", "b"].map(String::from).into();
        let songs = [song("a"), song("b")];
        let written = serde_json::to_vec(&songs).unwrap();
        let mut file = Vec::new();
        write_list(&mut file, "Mix \"1\"", &uris, &written[1..written.len() - 1]).unwrap();
        // The file is what an older Sanguine wrote from one value, and reads the same.
        #[derive(Serialize)]
        struct Whole<'a> {
            name: &'a str,
            uris: &'a [String],
            songs: &'a [Song],
        }
        assert_eq!(file, serde_json::to_vec(&Whole { name: "Mix \"1\"", uris: &uris, songs: &songs }).unwrap());
        let (saved, read_songs) = read(&file).unwrap();
        assert_eq!((saved.name.as_str(), saved.mark, read_songs.as_slice()), ("Mix \"1\"", Mark::of(&uris), &songs[..]));
        let mut empty = Vec::new();
        write_list(&mut empty, "", &[], &[]).unwrap();
        assert_eq!(read(&empty).map(|(saved, songs)| (saved.mark, songs.len())), Some((Mark::of(&[]), 0)));
    }

    #[test]
    fn the_addresses_of_a_saved_list_are_read_without_its_songs() {
        // Cut off in the middle of its songs, which nothing gets to.
        let found = read_addresses(&br#"{"name":"n","uris":["spotify:track:a","spotify:track:b","spotify:track:a"],"songs":[{"uri"#[..]).unwrap();
        assert_eq!(found.count("spotify:track:a"), (3, 2));
        assert!(read_addresses(&br#"{"name":"n","uris":["a""#[..]).is_none() && read_addresses(&b"{}"[..]).is_none());
        let rows = Rows { revision: vec![0, 255], name: "N".into(), uris: ["spotify:track:0DiWol3AO6WpXZgp0goxAV", "spotify:episode:e"].into_iter().collect() };
        assert_eq!(serde_json::from_slice::<Rows>(&serde_json::to_vec(&rows).unwrap()).unwrap(), rows);
    }

    #[test]
    fn pages_nobody_opened_make_room_for_newer_ones() {
        let mut all: Vec<(String, u64)> = (0..5).map(|i| (i.to_string(), 10)).collect();
        assert_eq!(too_many(&mut all, 50), Vec::<String>::new());
        assert_eq!(too_many(&mut all, 25), ["0", "1", "2"]);
        assert_eq!(all.len(), 2);
        // The newest stays, however large.
        assert_eq!((too_many(&mut all, 1), all.len()), (vec!["3".to_string()], 1));
        let mut notes: HashMap<String, u8> = (0..MOST_NOTES).map(|i| (format!("{} {i}", if i < 10 { "user" } else { "page" }), 0)).collect();
        thin(&mut notes, |key| !key.starts_with("user"));
        assert!(notes.len() < MOST_NOTES / 2 + 10 && notes.keys().filter(|k| k.starts_with("user")).count() == 10);
    }

    #[test]
    fn a_page_read_ahead_is_noted_until_it_is_opened() {
        let id = |n: &str| format!("spotify:album:ahead{n}{}", std::process::id());
        let noted = |id: &str| load::<Vec<(String, u64)>>(ahead_file()).unwrap_or_default().iter().any(|(i, _)| i == id);
        save_list(&id("a"), "", &[], &[]);
        note_ahead(&id("a"), false);
        note_ahead(&id("b"), true);
        assert!(noted(&id("a")) && !noted(&id("b")));
        keep_opened(&id("a"));
        assert!(!noted(&id("a")) && list_read(&id("a")).unwrap() + 60_000 > crate::now_ms());
    }

    #[test]
    fn a_mark_tells_lists_apart() {
        let list = |uris: &[&str]| Mark::of(&uris.iter().map(|u| u.to_string()).collect::<Vec<_>>());
        assert_eq!(list(&["a", "b"]), list(&["a", "b"]));
        for other in [&["b", "a"][..], &["a"], &["a", "b", "b"], &["ab"], &["a", "b", ""], &[]] {
            assert_ne!(list(&["a", "b"]), list(other), "{other:?}");
        }
    }

    #[test]
    fn a_broken_or_unfinished_file_is_no_list() {
        let whole = br#"{"name":"n","uris":["a"],"songs":[{"uri":"a","title":"A"}]}"#;
        assert!(read(whole).is_some());
        // Fields may come in any order, and ones a newer Sanguine added are passed over.
        assert!(read(br#"{"songs":[],"later":{"x":[1]},"uris":[],"name":"n"}"#).is_some());
        for cut in [1, 20, whole.len() - 1] {
            assert!(read(&whole[..cut]).is_none(), "{cut}");
        }
        assert!(read(br#"{"name":"n","uris":["a"]}"#).is_none());
        assert!(read(br#"{"name":"n","uris":["a"],"songs":[]} x"#).is_none());
        assert!(read(br#"[]"#).is_none() && read(b"").is_none());
        // One saved by an older Sanguine doesn't say which songs are explicit, so it is asked for again.
        let (older, _) = read(whole).unwrap();
        let (newer, _) = read(br#"{"name":"n","uris":["a"],"songs":[{"uri":"a","title":"A","explicit":false}]}"#).unwrap();
        assert!(!older.is_still(&["a".to_string()]) && newer.is_still(&["a".to_string()]) && !newer.is_still(&[]));
    }

    /// What showing a saved library at the start costs: the file goes through a small window into what is
    /// known, and from there to the window in parts.
    #[test]
    fn a_long_saved_list_is_never_in_memory_whole() {
        let mut library = crate::songs::Known::default();
        let uris: Vec<String> = (0..5000).map(|i| format!("spotify:track:{i:022}")).collect();
        for (i, uri) in uris.iter().enumerate() {
            let (album, artist) = (i / 5, i / 8);
            library.learn(Song {
                uri: uri.clone(),
                title: format!("A Title Of A Song {i}"),
                artist: format!("Some Artist {artist}"),
                artist_uri: format!("spotify:artist:{artist:022}"),
                album: format!("An Album Name {album}"),
                album_uri: format!("spotify:album:{album:022}"),
                cover: format!("https://i.scdn.co/image/ab67616d00001e02{album:024x}"),
                ms: 200_000,
                explicit: Some(i % 2 == 0),
            });
        }
        let path = std::env::temp_dir().join(format!("sanguine-long-list-{}.json", std::process::id()));
        let (_, _, most_saving) = crate::counted::cost(|| replace(path.clone(), |file| write_list(file, "Liked Songs", &uris, &library.written(&uris))));
        let size = std::fs::metadata(&path).unwrap().len() as isize;
        let ((known, sent), kept, most) = crate::counted::cost(|| {
            let (mut known, mut part, mut sent) = (crate::songs::Known::default(), Vec::new(), 0);
            let saved = read_list(BufReader::new(File::open(&path).unwrap()), |_, song| {
                part.push(song.uri.clone());
                known.learn(song);
                if part.len() == crate::library::BATCH {
                    // With the comma that would join it to the next.
                    sent += known.written(&part).len() + 1;
                    part.clear();
                }
            });
            assert!(saved.unwrap().is_still(&uris) && part.is_empty());
            (known, sent - 1)
        });
        let _ = std::fs::remove_file(path);
        eprintln!(
            "a saved list of 5000 songs, {size} bytes: {} bytes a song kept, {most} at the most while it is read and sent, {most_saving} while it is saved",
            kept / 5000
        );
        assert_eq!((known.len(), sent), (5000, library.written(&uris).len()));
        assert!(kept < 5000 * 260 && most < size && most_saving < 2 * size, "{kept} {most} {most_saving}");
    }
}
