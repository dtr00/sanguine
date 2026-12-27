//! What is known about each song, kept small. A library of thousands stays in memory for as long as
//! the engine runs, so each song is one piece of memory rather than eight, and the start every
//! address shares is left out.

use std::hash::{BuildHasher, RandomState};

use hashbrown::HashTable;
use serde::ser::{Serialize, SerializeStruct, Serializer};

use crate::protocol::Song;

/// The texts of a song, in the order they are kept and sent, and the start each is kept without when it has it.
const STARTS: [&str; 7] = ["spotify:track:", "", "", "spotify:artist:", "", "spotify:album:", "https://i.scdn.co/image/"];
const NAMES: [&str; 7] = ["uri", "title", "artist", "artist_uri", "album", "album_uri", "cover"];
const TITLE: usize = 1;
/// The texts that are an id after their start, and the one that is a picture's name.
const IDS: [usize; 3] = [0, 3, 5];
const COVER: usize = 6;

/// One song: a byte saying which texts had their usual start and whether it is explicit, a byte saying which of
/// those were kept as the bytes they stand for, its length in ms, then each text: 16 or 20 bytes when kept as bytes, or else with its
/// own length before it.
struct Packed(Box<[u8]>);

/// In the byte of marks: whether it is known if the song is explicit, and whether it is. No text has a start
/// that would use either.
const EXPLICIT_KNOWN: u8 = 1 << 7;
const EXPLICIT: u8 = 1 << 4;

/// The rest of a text after its start, as it is kept.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part<'a> {
    Text(&'a str),
    Id([u8; 16]),
    Picture([u8; 20]),
}

impl<'a> Part<'a> {
    /// The rest of the `i`-th text, as bytes when it can be.
    fn of(i: usize, rest: &'a str) -> Part<'a> {
        let bytes = match i {
            COVER => crate::ids::picture(rest).map(Part::Picture),
            i if IDS.contains(&i) => crate::ids::id(rest).map(Part::Id),
            _ => None,
        };
        bytes.unwrap_or(Part::Text(rest))
    }
}

impl Packed {
    fn new(texts: [&str; 7], ms: u32, explicit: Option<bool>) -> Packed {
        let mut marks = match explicit {
            None => 0,
            Some(false) => EXPLICIT_KNOWN,
            Some(true) => EXPLICIT_KNOWN | EXPLICIT,
        };
        let mut raw = 0u8;
        let mut parts = texts.map(Part::Text);
        for (i, start) in STARTS.iter().enumerate() {
            if let Some(rest) = texts[i].strip_prefix(start).filter(|_| !start.is_empty()) {
                marks |= 1 << i;
                parts[i] = Part::of(i, rest);
                if !matches!(parts[i], Part::Text(_)) {
                    raw |= 1 << i;
                }
            }
        }
        let size = |p: &Part| match p {
            Part::Text(t) => t.len() + 1 + t.len() / 128,
            Part::Id(_) => 16,
            Part::Picture(_) => 20,
        };
        let mut bytes = Vec::with_capacity(6 + parts.iter().map(size).sum::<usize>());
        bytes.extend_from_slice(&[marks, raw]);
        bytes.extend_from_slice(&ms.to_le_bytes());
        for part in parts {
            match part {
                Part::Text(rest) => {
                    let mut left = rest.len();
                    while left >= 128 {
                        bytes.push(left as u8 | 128);
                        left >>= 7;
                    }
                    bytes.push(left as u8);
                    bytes.extend_from_slice(rest.as_bytes());
                }
                Part::Id(id) => bytes.extend_from_slice(&id),
                Part::Picture(name) => bytes.extend_from_slice(&name),
            }
        }
        Packed(bytes.into_boxed_slice())
    }

    fn of(song: &Song) -> Packed {
        Packed::new([&song.uri, &song.title, &song.artist, &song.artist_uri, &song.album, &song.album_uri, &song.cover], song.ms, song.explicit)
    }

    fn open(&self) -> Kept<'_> {
        let b = &self.0;
        let (marks, raw, ms) = (b[0], b[1], u32::from_le_bytes([b[2], b[3], b[4], b[5]]));
        let mut at = 6;
        let mut i = 0;
        let rests = [(); 7].map(|()| {
            let part = if raw & 1 << i != 0 {
                let fixed = |n: usize| &b[at..at + n];
                let part =
                    if i == COVER { Part::Picture(fixed(20).try_into().unwrap_or_default()) } else { Part::Id(fixed(16).try_into().unwrap_or_default()) };
                at += if i == COVER { 20 } else { 16 };
                part
            } else {
                let (mut length, mut shift) = (0usize, 0);
                loop {
                    let byte = b[at];
                    at += 1;
                    length |= usize::from(byte & 127) << shift;
                    shift += 7;
                    if byte < 128 {
                        break;
                    }
                }
                let text = std::str::from_utf8(&b[at..at + length]).unwrap_or_default();
                at += length;
                Part::Text(text)
            };
            i += 1;
            part
        });
        Kept { marks, ms, rests, explicit: (marks & EXPLICIT_KNOWN != 0).then_some(marks & EXPLICIT != 0) }
    }
}

/// A song as it is kept, read without copying its texts.
pub struct Kept<'a> {
    marks: u8,
    ms: u32,
    rests: [Part<'a>; 7],
    /// Whether it is marked explicit; nothing when that isn't known.
    pub explicit: Option<bool>,
}

/// A text in two parts: its usual start, or nothing, and the rest.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Whole<'a>(&'static str, Part<'a>);

impl<'a> Whole<'a> {
    /// `text` as it would be kept as the `i`-th text of a song.
    fn split(i: usize, text: &'a str) -> Whole<'a> {
        match text.strip_prefix(STARTS[i]) {
            Some(rest) if !STARTS[i].is_empty() => Whole(STARTS[i], Part::of(i, rest)),
            _ => Whole("", Part::Text(text)),
        }
    }
}

impl std::fmt::Display for Whole<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)?;
        // The letters and digits are plain ASCII.
        match &self.1 {
            Part::Text(t) => f.write_str(t),
            Part::Id(id) => f.write_str(std::str::from_utf8(&crate::ids::id_text(id)).unwrap_or_default()),
            Part::Picture(name) => f.write_str(std::str::from_utf8(&crate::ids::picture_text(name)).unwrap_or_default()),
        }
    }
}

impl Serialize for Whole<'_> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        match self {
            Whole("", Part::Text(t)) => to.serialize_str(t),
            _ => to.collect_str(self),
        }
    }
}

impl<'a> Kept<'a> {
    fn text(&self, i: usize) -> Whole<'a> {
        Whole(if self.marks & 1 << i == 0 { "" } else { STARTS[i] }, self.rests[i])
    }

    /// Whether Spotify had anything to say about it. One it no longer has is kept without.
    pub fn has_details(&self) -> bool {
        !matches!(self.rests[TITLE], Part::Text(""))
    }

    pub fn song(&self) -> Song {
        let text = |i| self.text(i).to_string();
        Song {
            uri: text(0),
            title: text(1),
            artist: text(2),
            artist_uri: text(3),
            album: text(4),
            album_uri: text(5),
            cover: text(6),
            ms: self.ms,
            explicit: self.explicit,
        }
    }
}

/// Written exactly as a `Song` is.
impl Serialize for Kept<'_> {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        let mut song = to.serialize_struct("Song", 8 + usize::from(self.explicit.is_some()))?;
        for (i, name) in NAMES.iter().enumerate() {
            song.serialize_field(name, &self.text(i))?;
        }
        song.serialize_field("ms", &self.ms)?;
        if let Some(explicit) = self.explicit {
            song.serialize_field("explicit", &explicit)?;
        }
        song.end()
    }
}

/// Every song that is known, by its address.
#[derive(Default)]
pub struct Known {
    songs: HashTable<Packed>,
    keys: RandomState,
}

impl Known {
    pub fn len(&self) -> usize {
        self.songs.len()
    }

    /// Forgets every song and gives the room back.
    pub fn clear(&mut self) {
        self.songs = HashTable::new();
    }

    pub fn get<U: AsRef<str> + ?Sized>(&self, uri: &U) -> Option<Kept<'_>> {
        let uri = Whole::split(0, uri.as_ref());
        self.songs.find(self.keys.hash_one(uri), |p| p.open().text(0) == uri).map(Packed::open)
    }

    /// Keeps `song`, unless that song is known already.
    pub fn learn(&mut self, song: Song) {
        if self.get(&song.uri).is_none() {
            self.put(Packed::of(&song));
        }
    }

    /// Keeps `song` in place of what was known of it.
    pub fn replace(&mut self, song: Song) {
        let uri = Whole::split(0, &song.uri);
        let hash = self.keys.hash_one(uri);
        match self.songs.find_mut(hash, |p| p.open().text(0) == uri) {
            Some(known) => *known = Packed::of(&song),
            None => self.put(Packed::of(&song)),
        }
    }

    fn put(&mut self, song: Packed) {
        let keys = &self.keys;
        let hash = |p: &Packed| keys.hash_one(p.open().text(0));
        self.songs.insert_unique(hash(&song), song, hash);
    }

    /// Forgets every song but those at `uris`, and gives the room back.
    pub fn forget_all_but(&mut self, uris: &[String]) {
        let wanted: std::collections::HashSet<Whole> = uris.iter().map(|u| Whole::split(0, u)).collect();
        self.songs.retain(|p| wanted.contains(&p.open().text(0)));
        let keys = &self.keys;
        self.songs.shrink_to_fit(|p| keys.hash_one(p.open().text(0)));
    }

    /// The songs at `uris` there are details for, in that order.
    fn all(&self, uris: &[String]) -> impl Iterator<Item = Kept<'_>> {
        uris.iter().filter_map(|u| self.get(u)).filter(Kept::has_details)
    }

    pub fn songs(&self, uris: &[String]) -> Vec<Song> {
        self.all(uris).map(|s| s.song()).collect()
    }

    /// The same songs as the window and the saved library take them: one after another with commas between,
    /// for putting inside a list.
    pub fn written(&self, uris: &[String]) -> Vec<u8> {
        let mut text = Vec::new();
        for (i, song) in self.all(uris).enumerate() {
            if i > 0 {
                text.push(b',');
            }
            // Writing into memory doesn't fail.
            let _ = serde_json::to_writer(&mut text, &song);
        }
        text
    }
}

/// The songs of a list go to the window as `Tell::Songs`, written in three so that their text isn't copied once
/// more: this, the songs as `Known::written` writes them, and `end`. `soon` marks a part of a saved list whose rest
/// follows at once: the window shows nothing of the list until it has all of it.
pub fn start(id: &str, name: &str) -> String {
    let quoted = |text: &str| serde_json::to_string(text).unwrap_or_default();
    format!(r#"{{"t":"songs","id":{},"name":{},"songs":["#, quoted(id), quoted(name))
}

pub fn end(first: bool, done: bool, soon: bool) -> String {
    format!("],\"first\":{first},\"done\":{done}{}}}\n", if soon { ",\"soon\":true" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(i: usize) -> Song {
        Song {
            uri: format!("spotify:track:{i:022}"),
            title: format!("A Title Of A Song {i}"),
            artist: format!("Some Artist {}", i / 8),
            artist_uri: format!("spotify:artist:{:022}", i / 8),
            album: format!("An Album Name {}", i / 5),
            album_uri: format!("spotify:album:{:022}", i / 5),
            cover: format!("https://i.scdn.co/image/ab67616d00001e02{:024x}", i / 5),
            ms: 200_000 + i as u32,
            explicit: [None, Some(false), Some(true)][i % 3],
        }
    }

    #[test]
    fn a_song_comes_back_and_is_written_as_it_was() {
        let odd = [
            song(7),
            Song::default(),
            Song {
                uri: "spotify:local:a:b".into(),
                title: "Quote \" and \\ and \n and \u{1}".into(),
                artist: "Sigur Rós, 坂本龍一 🎹".into(),
                ..Default::default()
            },
            // A start alone, a start in the wrong place, and texts too long for one byte of length.
            Song {
                uri: "spotify:track:".into(),
                artist_uri: "spotify:album:x".into(),
                cover: "http://i.scdn.co/image/ab".into(),
                title: "é".repeat(100),
                album: "a".repeat(20_000),
                ms: u32::MAX,
                ..Default::default()
            },
            // Real ids and a picture, kept as bytes, beside ones that only look like them.
            Song {
                uri: "spotify:track:0DiWol3AO6WpXZgp0goxAV".into(),
                title: "One More Time".into(),
                artist_uri: "spotify:artist:4tZwfgrHOc3mvqYlEYSvVi".into(),
                album_uri: "spotify:album:zzzzzzzzzzzzzzzzzzzzzz".into(),
                cover: "https://i.scdn.co/image/ab67616d0000b273B33d49d9f22d2f9a8ad6bd59".into(),
                ..Default::default()
            },
            Song {
                uri: "spotify:track:0DiWol3AO6WpXZgp0goxA".into(),
                artist: "spotify:artist:4tZwfgrHOc3mvqYlEYSvVi".into(),
                cover: "https://i.scdn.co/image/ab67616d0000b273b33d49d9f22d2f9a8ad6bd59".into(),
                ..Default::default()
            },
        ];
        let mut known = Known::default();
        for s in &odd {
            known.learn(s.clone());
            let kept = known.get(&s.uri).unwrap();
            assert_eq!(&kept.song(), s);
            assert_eq!(serde_json::to_string(&kept).unwrap(), serde_json::to_string(s).unwrap());
        }
        assert_eq!(known.len(), odd.len());
        assert!(known.get("spotify:track:0DiWol3AO6WpXZgp0goxAV").is_some() && known.get("spotify:track:0DiWol3AO6WpXZgp0goxAv").is_none());
        // An address with and without the usual start are two songs.
        assert!(known.get("spotify:track:spotify:track:").is_none() && known.get(&format!("{:022}", 7)).is_none());
    }

    #[test]
    fn what_is_known_stays_until_told_otherwise() {
        let mut known = Known::default();
        let (first, mut second) = (song(1), song(1));
        second.title = "Another".into();
        known.learn(first.clone());
        known.learn(second.clone());
        assert_eq!(known.get(&first.uri).unwrap().song(), first);
        known.replace(second.clone());
        assert_eq!((known.get(&first.uri).unwrap().song(), known.len()), (second.clone(), 1));
        // One Spotify dropped is remembered as that, and doesn't replace what is known.
        let gone = |uri: &str| Song { uri: uri.into(), ..Default::default() };
        known.learn(gone(&first.uri));
        known.learn(gone("spotify:track:gone"));
        assert!(known.get(&first.uri).unwrap().has_details() && !known.get("spotify:track:gone").unwrap().has_details());
        known.replace(song(2));
        let uris: Vec<String> = [song(2).uri, "spotify:track:gone".into(), "spotify:track:never".into(), first.uri.clone(), song(2).uri].into();
        assert_eq!(known.songs(&uris), [song(2), second.clone(), song(2)]);
        assert_eq!(known.written(&uris), serde_json::to_vec(&[song(2), second, song(2)]).unwrap()[1..].strip_suffix(b"]").unwrap());
        assert!(known.written(&uris[1..3]).is_empty());
        known.forget_all_but(&uris[..2]);
        assert!(known.len() == 2 && known.get(&song(2).uri).is_some() && known.get("spotify:track:gone").is_some() && known.get(&first.uri).is_none());
        known.clear();
        assert_eq!(known.len(), 0);
    }

    #[test]
    fn songs_go_out_in_pieces_as_one_message() {
        use crate::protocol::Tell;
        let songs = vec![Song { uri: "u".into(), title: "T".into(), ms: 3, ..Default::default() }, Song::default()];
        let written = serde_json::to_string(&songs).unwrap();
        let line = start("spotify:playlist:p", "A \"name\"\n") + &written[1..written.len() - 1] + &end(true, false, false);
        let whole = Tell::Songs { id: "spotify:playlist:p".into(), name: "A \"name\"\n".into(), songs, first: true, done: false };
        assert_eq!(line, serde_json::to_string(&whole).unwrap() + "\n");
        let none = Tell::Songs { id: "search".into(), name: String::new(), songs: Vec::new(), first: false, done: true };
        assert_eq!(start("search", "") + &end(false, true, false), serde_json::to_string(&none).unwrap() + "\n");
        let part: serde_json::Value = serde_json::from_str(&(start("liked", "L") + &end(true, false, true))).unwrap();
        assert_eq!(part, serde_json::json!({ "t": "songs", "id": "liked", "name": "L", "songs": [], "first": true, "done": false, "soon": true }));
    }

    #[test]
    fn real_songs_are_kept_in_less_room_than_their_text() {
        let real = Song {
            uri: "spotify:track:0DiWol3AO6WpXZgp0goxAV".into(),
            title: "One More Time".into(),
            artist: "Daft Punk".into(),
            artist_uri: "spotify:artist:4tZwfgrHOc3mvqYlEYSvVi".into(),
            album: "Discovery".into(),
            album_uri: "spotify:album:2noRn2Aes5aoNVsU6iWThc".into(),
            cover: "https://i.scdn.co/image/ab67616d0000b273b33d49d9f22d2f9a8ad6bd59".into(),
            ms: 320_357,
            explicit: Some(true),
        };
        let packed = Packed::of(&real);
        // Two marks, the length, three ids, a picture, and the other three texts with their lengths.
        assert_eq!(packed.0.len(), 2 + 4 + 3 * 16 + 20 + (1 + 13) + (1 + 9) + (1 + 9));
        assert_eq!(packed.0[1], 1 | 1 << 3 | 1 << 5 | 1 << 6);
        assert_eq!(packed.open().song(), real);
        assert_eq!(serde_json::to_string(&packed.open()).unwrap(), serde_json::to_string(&real).unwrap());
    }

    #[test]
    fn five_thousand_songs_take_little_room() {
        let songs: Vec<Song> = (0..5000).map(song).collect();
        // A song as eight texts of its own, the address twice: what a table of them holds, before the table's own room.
        let as_they_were: usize = songs
            .iter()
            .map(|s| {
                size_of::<Song>()
                    + size_of::<String>()
                    + 2 * s.uri.len()
                    + s.title.len()
                    + s.artist.len()
                    + s.artist_uri.len()
                    + s.album.len()
                    + s.album_uri.len()
                    + s.cover.len()
            })
            .sum();
        let (known, kept, most) = crate::counted::cost(|| {
            let mut known = Known::default();
            for s in &songs {
                known.learn(s.clone());
            }
            known
        });
        eprintln!("5000 songs known: {} bytes each, {} at the most; as eight texts each they took {}", kept / 5000, most / 5000, as_they_were / 5000);
        assert!(known.len() == 5000 && kept < 5000 * 220, "{kept}");
        assert!(kept * 2 < as_they_were as isize, "{kept} against {as_they_were}");
    }
}
