//! What the person has set that the engine needs to know. Most of it is told to Soloist when it starts,
//! so a change waits until Soloist can be started again without cutting off a song.

use std::path::PathBuf;
use std::sync::atomic::Ordering::SeqCst;

use serde::{Deserialize, Serialize};

use crate::protocol::{Device, Song, Tell};
use crate::{Shared, cache, cover, data_dir, lock, platform, rules, tell};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Whether songs are brought to one volume, and which: `quiet`, `normal` or `loud`. The level is
    /// kept while it is off.
    pub normalize: bool,
    pub level: String,
    /// The system's name for where the sound goes, and the one people know. Empty for its own choice.
    pub device: String,
    pub device_name: String,
    /// Whether Sanguine keeps the device to itself.
    pub exclusive: bool,
    /// Whether the player always plays as loud as it can, for a device that has a volume of its own.
    pub full_volume: bool,
    /// How much room saved songs may take, in MB. 0 is no limit.
    pub cache_mb: u32,
    /// Whether the desktop says so when the song changes.
    pub notify: bool,
    /// Whether similar songs follow when the music ends.
    pub autoplay: bool,
    /// Whether explicit songs may play.
    pub explicit: bool,
    /// Whether playlists made here show on the person's profile.
    pub publish: bool,
    /// Whether newer versions of Sanguine are looked for.
    pub updates: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            normalize: true,
            level: "normal".into(),
            device: String::new(),
            device_name: String::new(),
            exclusive: false,
            full_volume: false,
            cache_mb: 1024,
            notify: false,
            autoplay: true,
            explicit: true,
            publish: false,
            updates: true,
        }
    }
}

/// The least room Soloist takes for saved songs, in MB.
const LEAST_MB: u32 = 100;

impl Settings {
    /// The same with anything Soloist wouldn't take put right.
    fn cleaned(mut self) -> Self {
        if !["quiet", "normal", "loud"].contains(&self.level.as_str()) {
            self.level = "normal".into();
        }
        if self.cache_mb > 0 {
            self.cache_mb = self.cache_mb.max(LEAST_MB);
        }
        if self.device.starts_with('-') || self.device.len() > 512 || self.device.chars().any(char::is_control) {
            (self.device, self.device_name) = Default::default();
        }
        self
    }

    /// What Soloist is started with. A device that isn't there is left out, so the sound goes where the system sends it.
    pub fn options(&self, devices: &[Device]) -> Vec<String> {
        let mut out = vec!["--volume-normalization".into(), if self.normalize { self.level.clone() } else { "off".into() }];
        out.extend(["--cache-size".into(), self.cache_mb.to_string()]);
        if devices.iter().any(|d| d.id == self.device) {
            out.extend(["--audio-device".into(), self.device.clone()]);
        }
        if self.exclusive {
            out.push("--exclusive".into());
        }
        if self.full_volume {
            out.push("--volume-passthrough".into());
        }
        out
    }

    /// Whether `song` may play. One not known to be explicit may.
    pub fn allows(&self, song: &Song) -> bool {
        self.explicit || song.explicit != Some(true)
    }

    /// Whether Soloist would do the same with either.
    fn sounds_like(&self, other: &Settings) -> bool {
        let level = |s: &Settings| s.normalize.then(|| s.level.clone());
        level(self) == level(other)
            && (&self.device, self.exclusive, self.full_volume, self.cache_mb) == (&other.device, other.exclusive, other.full_volume, other.cache_mb)
    }
}

pub fn saved() -> Settings {
    match std::fs::read(file()) {
        Ok(bytes) => serde_json::from_slice::<Settings>(&bytes).unwrap_or_default().cleaned(),
        Err(_) => older(&std::fs::read_to_string(data_dir().join("normalize.txt")).unwrap_or_default()),
    }
}

/// From before there was more than the volume level to keep: `loud`, or `loud off`.
fn older(text: &str) -> Settings {
    let mut words = text.split_whitespace();
    let level = words.next().unwrap_or_default().into();
    Settings { level, normalize: words.next() != Some("off"), ..Default::default() }.cleaned()
}

fn file() -> PathBuf {
    data_dir().join("settings.json")
}

pub fn choose(shared: &Shared, wanted: Settings) {
    let wanted = wanted.cleaned();
    cache::save(file(), &wanted);
    let before = std::mem::replace(&mut *lock(&shared.settings), wanted.clone());
    if !wanted.autoplay {
        rules::stop_going_on(shared);
    }
    // Suggestions are listed only while they are wanted.
    if before.autoplay != wanted.autoplay
        && let Some(line) = lock(&shared.line).as_ref()
    {
        line.queue();
    }
    show(shared);
}

/// Whether the running player has to be started again for what is wanted now.
pub fn waiting(shared: &Shared) -> bool {
    let wanted = lock(&shared.settings).clone();
    let running = lock(&shared.running);
    running.as_ref().is_some_and(|r| !r.sounds_like(&wanted) || shared.clear_songs.load(SeqCst))
}

/// Whether the volume is out of our hands: the running player was started that way, or the next one will be.
pub fn volume_fixed(shared: &Shared) -> bool {
    let next = lock(&shared.settings).full_volume;
    lock(&shared.running).as_ref().map_or(next, |r| r.full_volume)
}

/// Takes back what shows something of the person to others before someone else logs in here.
pub fn forget_person(shared: &Shared) {
    let kept = Settings { publish: false, ..lock(&shared.settings).clone() };
    choose(shared, kept);
}

pub fn show(shared: &Shared) {
    let settings = lock(&shared.settings).clone();
    tell(Tell::Settings { settings, waiting: waiting(shared), applying: shared.applying.load(SeqCst), volume_fixed: volume_fixed(shared) });
}

/// Has the running player started again at once, if something waits for that. `sound` does it.
pub fn apply_now(shared: &Shared) {
    if waiting(shared) && !shared.applying.swap(true, SeqCst) {
        shared.applying_since.store(shared.wanted.borrow().choice, SeqCst);
        shared.apply.notify_one();
    }
    show(shared);
}

pub fn applied(shared: &Shared) {
    if shared.applying.swap(false, SeqCst) {
        show(shared);
    }
}

/// Notes what the player is about to be started with, or that it stopped.
pub fn running(shared: &Shared, now: Option<Settings>) {
    let before = std::mem::replace(&mut *lock(&shared.running), now.clone());
    if now.is_none() {
        clear_songs(shared);
    }
    if before != now {
        show(shared);
    }
}

/// Where Soloist keeps the songs it has played. A player kept somewhere else, for a test, keeps them there too.
pub fn songs_dir() -> PathBuf {
    match crate::sound::moved() {
        Some(root) => root.join("cache"),
        None => platform::cache_home().join("soloist"),
    }
}

/// Throws away the saved pictures and what was played now, and the saved songs as soon as the player isn't using them.
pub fn clear_cache(shared: &Shared) {
    cover::clear();
    crate::plays::clear();
    shared.clear_songs.store(true, SeqCst);
    clear_songs(shared);
    show(shared);
    tell_storage();
}

fn clear_songs(shared: &Shared) {
    // Held so that the player can't start in the middle of it.
    let running = lock(&shared.running);
    if running.is_none() && shared.clear_songs.swap(false, SeqCst) {
        if let Err(e) = std::fs::remove_dir_all(songs_dir())
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("could not clear the saved songs: {e}");
        }
        drop(running);
        tell_storage();
    }
}

/// Tells how much room everything saved takes.
pub fn tell_storage() {
    tell(Tell::Storage { songs: size_of(&songs_dir()), pictures: size_of(&cover::dir()) });
}

fn size_of(dir: &std::path::Path) -> u64 {
    let Ok(inside) = std::fs::read_dir(dir) else { return 0 };
    inside
        .flatten()
        .map(|e| match e.metadata() {
            // Links are counted as themselves, never followed.
            Ok(m) if m.is_dir() => size_of(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_choices_are_carried_over() {
        assert_eq!((older("loud off").normalize, older("loud off").level.as_str()), (false, "loud"));
        assert_eq!(older("quiet"), Settings { level: "quiet".into(), ..Default::default() });
        for text in ["", "deafening", "\n"] {
            assert_eq!(older(text), Settings::default());
        }
    }

    #[test]
    fn what_is_missing_or_wrong_gives_the_usual() {
        let read = |t: &str| serde_json::from_str::<Settings>(t).unwrap().cleaned();
        assert_eq!(read("{}"), Settings::default());
        let s = read(r#"{"level":"deafening","cache_mb":5,"device":"--exclusive","device_name":"x","notify":true,"later":1}"#);
        assert_eq!(s, Settings { cache_mb: 100, notify: true, ..Default::default() });
        assert_eq!(read(r#"{"cache_mb":0}"#).cache_mb, 0);
    }

    #[test]
    fn soloist_is_told_what_was_chosen() {
        let here = [Device { id: "dac".into(), name: "My DAC".into() }];
        let s = Settings { normalize: false, device: "dac".into(), exclusive: true, full_volume: true, cache_mb: 0, ..Default::default() };
        assert_eq!(s.options(&here).join(" "), "--volume-normalization off --cache-size 0 --audio-device dac --exclusive --volume-passthrough");
        // Unplugged.
        assert_eq!(s.options(&[]).join(" "), "--volume-normalization off --cache-size 0 --exclusive --volume-passthrough");
        assert_eq!(Settings::default().options(&here).join(" "), "--volume-normalization normal --cache-size 1024");
    }

    #[test]
    fn choices_outlast_a_restart_and_a_log_out_but_the_next_person_publishes_nothing() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        std::fs::create_dir_all(data_dir()).unwrap();
        choose(&shared, Settings { full_volume: true, publish: true, ..Default::default() });
        assert!(saved().full_volume && saved().publish && volume_fixed(&shared));
        forget_person(&shared);
        assert_eq!(saved(), Settings { full_volume: true, ..Default::default() });
        // The player that runs says whether it takes a volume, not the one that comes after it.
        *lock(&shared.running) = Some(Settings::default());
        assert!(!volume_fixed(&shared) && waiting(&shared));
        let _ = std::fs::remove_file(file());
    }

    #[test]
    fn only_what_changes_the_sound_waits() {
        let s = Settings::default();
        assert!(s.sounds_like(&Settings { notify: true, publish: true, device_name: "x".into(), ..s.clone() }));
        assert!(
            !s.sounds_like(&Settings { cache_mb: 500, ..s.clone() })
                && !s.sounds_like(&Settings { exclusive: true, ..s.clone() })
                && !s.sounds_like(&Settings { full_volume: true, ..s.clone() })
        );
        let off = Settings { normalize: false, ..s.clone() };
        assert!(off.sounds_like(&Settings { level: "loud".into(), ..off.clone() }) && !off.sounds_like(&s));
    }
}
