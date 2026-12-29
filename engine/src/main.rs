//! Sanguine's engine: signs in to Spotify, reads the library, and runs the sound.
//!
//! The library and search go over a librespot session. The sound is Spotify's own player,
//! Soloist, hidden and signed in with the same account (`pair.rs`). The window starts this program and talks JSON lines over stdin
//! and stdout (see `protocol.rs`). When stdin closes, the window is gone, so it stops. Logs go to
//! stderr.

// A helper nobody looks at: on Windows it gets no console window of its own.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod ahead;
mod blocked;
mod budget;
mod cache;
#[cfg(test)]
mod counted;
mod cover;
mod desktop;
mod find;
mod holders;
mod home;
mod ids;
mod kept_sound;
mod library;
mod liked;
mod lyrics;
mod many;
mod nearby;
mod net;
mod news;
mod others;
mod pair;
mod platform;
mod playback;
mod plays;
mod protocol;
mod quality;
mod queue;
mod requests;
mod rules;
mod settings;
mod signin;
mod songs;
mod sound;
mod sync;
mod themes;
mod tuning;
mod update;
mod ws;

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use librespot_core::{Session, SessionConfig, authentication::Credentials, cache::Cache};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};

use protocol::{Ask, Maker, Player, Tell};

#[cfg(test)]
#[global_allocator]
static COUNTING: counted::Counting = counted::Counting;

fn tell(t: Tell) {
    if let Ok(mut line) = serde_json::to_vec(&t) {
        line.push(b'\n');
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&line).and_then(|_| out.flush());
        #[cfg(feature = "update-rehearsal")]
        update::note(&line);
    }
}

/// Tells the window the songs of a list, or some of them, as `Tell::Songs` does (see `songs::start`). `songs`
/// are written as `songs::Known::written` does.
fn tell_songs(id: &str, name: &str, first: bool, done: bool, songs: &[u8]) {
    write_songs(id, name, songs, &songs::end(first, done, false));
}

/// Tells the window a part of a saved list that isn't the last one.
fn tell_songs_soon(id: &str, name: &str, first: bool, songs: &[u8]) {
    write_songs(id, name, songs, &songs::end(first, false, true));
}

fn write_songs(id: &str, name: &str, songs: &[u8], end: &str) {
    let mut out = std::io::BufWriter::with_capacity(1 << 15, std::io::stdout().lock());
    let _ = out
        .write_all(songs::start(id, name).as_bytes())
        .and_then(|_| out.write_all(songs))
        .and_then(|_| out.write_all(end.as_bytes()))
        .and_then(|_| out.flush());
}

fn account(state: &'static str, why: impl Into<String>) {
    tell(Tell::Account { state, why: why.into(), link: String::new() });
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

struct Shared {
    cache: Cache,
    player: Mutex<Player>,
    session: Mutex<Option<Session>>,
    /// Spotify's page for the login under way, while the browser is waited for.
    login: Mutex<Option<String>>,
    /// The running player, once it is signed in.
    line: Mutex<Option<sound::Line>>,
    /// The volume to keep, and until when (Unix ms), while playback starts.
    hold_volume: Mutex<(u32, u64)>,
    /// What is set now, and what the running player was started with.
    settings: Mutex<settings::Settings>,
    running: Mutex<Option<settings::Settings>>,
    /// Whether the saved songs are to be thrown away once the player isn't using them.
    clear_songs: std::sync::atomic::AtomicBool,
    /// Whether the player is being started again at once because the person asked, what tells it to, and
    /// what comes after.
    applying: std::sync::atomic::AtomicBool,
    /// What `Wanted::choice` was when that was asked for: a song chosen or a pause since then counts for more.
    applying_since: std::sync::atomic::AtomicU64,
    apply: tokio::sync::Notify,
    afterwards: Mutex<Option<sound::Afterwards>>,
    /// Whether the account plays on our player rather than on another device.
    here: std::sync::atomic::AtomicBool,
    /// Whether `line` is ready, for requests that arrive while it starts.
    sound: tokio::sync::watch::Sender<bool>,
    /// Lists already sent to the window this run, so an older saved copy never replaces them.
    shown: Mutex<std::collections::HashSet<String>>,
    /// Whether the player was stopped because nothing was playing.
    asleep: tokio::sync::watch::Sender<bool>,
    /// What it was doing then, kept until it plays again.
    nap: Mutex<Option<sound::Nap>>,
    /// The songs coming up as the window was last told them; nothing until the player has listed them.
    upcoming: Mutex<Option<Vec<protocol::Queued>>>,
    /// The player's own list of them, and what was removed from it.
    queue: Mutex<queue::Queue>,
    /// Held while the player's queue is being changed, so one change doesn't send a list that lacks another's songs.
    requeueing: tokio::sync::Mutex<()>,
    /// The song in the queue the player was just told to go to.
    jump: Mutex<Option<rules::Jump>>,
    /// The number of the request for songs like the last ones, until those are heard. 0 for none.
    going_on: std::sync::atomic::AtomicU64,
    /// The streaming quality as Spotify last gave it, held while it is read or changed, and how often it was changed.
    quality: tokio::sync::Mutex<Option<u32>>,
    quality_asked: std::sync::atomic::AtomicU64,
    tuning: tuning::Tuning,
    /// The last thing asked to play, for carrying on after a sleep.
    last_play: Mutex<Option<Value>>,
    /// One lock for each list, held from reading it until the window has all of it, so a load and a
    /// change of the same list never mix.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Everything being done for the signed-in account; nothing while that is being cleared away.
    work: Mutex<Option<Work>>,
    /// The newest request to start a song, or to pause. An older one still under way gives way to it.
    /// Skipping counts only when it has to wake the player; the other controls never do.
    wanted: tokio::sync::watch::Sender<Wanted>,
    /// Held while a song is being started, so songs are started one at a time and in order.
    starting: tokio::sync::Mutex<playback::Asked>,
    /// Woken when the person gives their Soloist key.
    retry: tokio::sync::Notify,
    /// Hears every change, for the desktop's media controls.
    news: tokio::sync::watch::Sender<Player>,
    /// What is known about each song, so nothing is asked of Spotify twice.
    songs: Mutex<songs::Known>,
    /// Each playlist as it was last read or left, for changing it without reading it again.
    rows: Mutex<HashMap<String, library::Rows>>,
    /// How the account's own playlists stood when the list of them was last read.
    own: Mutex<HashMap<String, library::Standing>>,
    /// Those that were taken out of the library and were on the person's profile, in case one is brought back.
    public: Mutex<std::collections::HashSet<String>>,
    /// What the window was told couldn't be taken out. Its Undo may have been asked for already.
    stayed: Mutex<std::collections::HashSet<requests::Taken>>,
    /// What the last changes of many songs did, for taking them back.
    made: Mutex<many::Made>,
    holders: holders::Holders,
    /// Who made the pages that were opened, as in `cache::save_makers`, so each is asked for once.
    makers: Mutex<HashMap<String, Maker>>,
    /// As in `cache::save_listeners`.
    listeners: Mutex<HashMap<String, (u64, u64)>>,
    /// The photos of artists that were opened, for showing them elsewhere.
    photos: Mutex<HashMap<String, String>>,
    /// The address of the playlist that Liked Songs are to Spotify's player, once it is known.
    liked: Mutex<String>,
    /// When Spotify's own home may be asked for again, in Unix ms.
    home_due: tokio::sync::Mutex<u64>,
    /// Pictures being downloaded, and who waits for each.
    fetching: Mutex<HashMap<String, Vec<cover::Waiting>>>,
    cover_slots: tokio::sync::Semaphore,
    /// Has the connection looked at now, when a request finds it dead.
    poke: tokio::sync::Notify,
    /// Woken when the connection comes up, for the requests that wait for it.
    up: tokio::sync::Notify,
    searches: find::Searches,
    ahead: ahead::Ahead,
    /// The radios that were found, as in `cache::save_radios`.
    radios: Mutex<HashMap<String, (protocol::Playlist, u64)>>,
    known: news::Known,
    blocked: blocked::Blocked,
    /// What was taken off Home with a playlist that was deleted, in case it is brought back.
    dropped: Mutex<HashMap<String, (Vec<protocol::Play>, home::Dropped)>>,
    others: others::Others,
    nearby: nearby::Nearby,
}

/// A list kept by one piece of work. When nobody else holds or waits for it, its lock is forgotten too, so
/// the table doesn't keep one for every list and artist ever opened.
struct Turn<'a> {
    turns: &'a Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    list: String,
    held: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        drop(self.held.take());
        let mut turns = lock(self.turns);
        // Only the table's own copy is left: nobody holds it or waits for it.
        if turns.get(&self.list).is_some_and(|t| Arc::strong_count(t) == 1) {
            turns.remove(&self.list);
        }
    }
}

/// How many pieces of `Shared::spawn`'s work are under way.
static BUSY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Held by a piece of work until it ends or is stopped. Reading a library takes several times the memory
/// that is kept of it, and the allocator holds on to the rest, so when the last piece ends it is handed back.
struct Busy;

impl Busy {
    fn new() -> Self {
        BUSY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        if BUSY.fetch_sub(1, std::sync::atomic::Ordering::Relaxed) == 1 {
            platform::give_memory_back();
        }
    }
}

struct Work {
    tasks: tokio::task::JoinSet<()>,
    /// Changes to the account, made one after another in the order they were asked for.
    changes: tokio::sync::mpsc::UnboundedSender<Ask>,
}

#[derive(Clone, Copy, Default)]
struct Wanted {
    number: u64,
    /// Whether it was a pause.
    quiet: bool,
    /// The newest that was a pause or a chosen song, rather than waking the player to carry on.
    choice: u64,
}

impl Shared {
    fn new(cache: Cache, volume: u32) -> Shared {
        Shared {
            player: Mutex::new(Player { volume, repeat: "off".into(), ..Default::default() }),
            cache,
            session: Mutex::default(),
            login: Mutex::default(),
            line: Mutex::default(),
            hold_volume: Mutex::default(),
            settings: Mutex::new(settings::saved()),
            running: Mutex::default(),
            clear_songs: Default::default(),
            applying: Default::default(),
            applying_since: Default::default(),
            apply: tokio::sync::Notify::new(),
            afterwards: Mutex::default(),
            here: Default::default(),
            sound: tokio::sync::watch::channel(false).0,
            shown: Mutex::default(),
            asleep: tokio::sync::watch::channel(false).0,
            nap: Mutex::default(),
            upcoming: Mutex::default(),
            queue: Mutex::default(),
            requeueing: Default::default(),
            jump: Mutex::default(),
            going_on: Default::default(),
            quality: Default::default(),
            quality_asked: Default::default(),
            tuning: Default::default(),
            last_play: Mutex::default(),
            turns: Mutex::default(),
            work: Mutex::default(),
            wanted: tokio::sync::watch::channel(Wanted::default()).0,
            starting: Default::default(),
            retry: tokio::sync::Notify::new(),
            news: tokio::sync::watch::channel(Player::default()).0,
            songs: Mutex::default(),
            rows: Mutex::default(),
            own: Mutex::default(),
            public: Mutex::default(),
            stayed: Mutex::default(),
            made: Mutex::default(),
            holders: Default::default(),
            makers: Mutex::default(),
            listeners: Mutex::default(),
            photos: Mutex::default(),
            liked: Mutex::default(),
            home_due: Default::default(),
            fetching: Mutex::default(),
            cover_slots: tokio::sync::Semaphore::new(cover::AT_ONCE),
            poke: tokio::sync::Notify::new(),
            up: tokio::sync::Notify::new(),
            searches: Default::default(),
            ahead: Default::default(),
            radios: Mutex::default(),
            known: Default::default(),
            blocked: Default::default(),
            dropped: Mutex::default(),
            others: Default::default(),
            nearby: Default::default(),
        }
    }

    fn session(&self) -> Option<Session> {
        lock(&self.session).clone()
    }

    /// The connection, waiting up to 30 seconds for it to come up.
    async fn session_soon(&self) -> Option<Session> {
        for _ in 0..60 {
            // Listening before looking, so one that comes up in between isn't slept through.
            let up = self.up.notified();
            tokio::pin!(up);
            up.as_mut().enable();
            match self.session() {
                Some(session) if !session.is_invalid() => return Some(session),
                Some(_) => self.poke.notify_one(),
                None => {}
            }
            let _ = tokio::time::timeout(Duration::from_millis(500), up).await;
        }
        None
    }

    /// Keeps the connection that just came up, and has those waiting for it go on at once.
    fn connected(&self, session: Session) {
        *lock(&self.session) = Some(session);
        self.up.notify_waiters();
    }

    /// Runs work that belongs to the signed-in account.
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.run(Box::pin(task), true);
    }

    /// The same for work that lasts for as long as something needs it, as listening to Spotify does. It isn't counted
    /// as busy: while it ran, the memory of everything else done meanwhile would never be handed back.
    fn spawn_lasting(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.run(Box::pin(task), false);
    }

    /// Runs `task`, counted as busy or not. Boxed, so the wrapping below is compiled once and not again for every kind of work.
    fn run(&self, task: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>, busy: bool) {
        if let Some(work) = lock(&self.work).as_mut() {
            // Finished ones would otherwise be kept until signing out.
            while work.tasks.try_join_next().is_some() {}
            let busy = busy.then(Busy::new);
            work.tasks.spawn(async move {
                let _busy = busy;
                task.await
            });
        }
    }

    /// Waits for this list to be free, and keeps it for the caller.
    async fn turn(&self, list: &str) -> Turn<'_> {
        let turn = lock(&self.turns).entry(list.into()).or_default().clone();
        Turn { turns: &self.turns, list: list.into(), held: Some(turn.lock_owned().await) }
    }

    /// Notes a new request to start a song, or to pause (`quiet`). Answers its number.
    fn next_play(&self, quiet: bool) -> u64 {
        self.wanted.send_modify(|w| *w = Wanted { number: w.number + 1, quiet, choice: w.number + 1 });
        self.wanted.borrow().number
    }

    /// Notes a new request to carry on with what was playing. Answers its number.
    fn next_wake(&self) -> u64 {
        self.wanted.send_modify(|w| *w = Wanted { number: w.number + 1, quiet: false, choice: w.choice });
        self.wanted.borrow().number
    }

    fn is_latest_play(&self, number: u64) -> bool {
        self.wanted.borrow().number == number
    }

    /// Returns once there is a newer request than `number` to start a song or to pause.
    async fn superseded(&self, number: u64) {
        let _ = self.wanted.subscribe().wait_for(|w| w.number != number).await;
    }

    /// Changes the player and tells the window when something is different.
    fn change(&self, f: impl FnOnce(&mut Player)) {
        let mut p = lock(&self.player);
        let before = p.clone();
        f(&mut p);
        liked::name(self, &mut p);
        if *p != before {
            tell(Tell::Player { player: p.clone() });
            self.news.send_replace(p.clone());
        }
    }
}

fn data_dir() -> PathBuf {
    elsewhere().unwrap_or_else(|| platform::data_home().join("engine"))
}

/// The folder `SANGUINE_DATA` names for a copy that keeps away from the real one.
fn elsewhere() -> Option<PathBuf> {
    let named = std::env::var_os("SANGUINE_DATA").map(PathBuf::from);
    // A test that names none still gets one of its own: what the real Sanguine saved would change what it proves.
    #[cfg(test)]
    let named = named.or_else(|| Some(std::env::temp_dir().join(format!("sanguine-engine-tests-{}", std::process::id()))));
    named
}

fn main() {
    platform::run(serve);
}

// One thread does everything, since the program mostly waits: each further one keeps a stack and a
// pool of memory of its own.
#[tokio::main(flavor = "current_thread")]
async fn serve() {
    let args: Vec<_> = std::env::args_os().collect();
    let log = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).build();
    log::set_max_level(log.filter());
    let _ = log::set_boxed_logger(Box::new(budget::Listening(log)));
    if let [_, what, orders] = args.as_slice()
        && what == update::helper::ARGUMENT
    {
        return update::helper::finish(std::path::Path::new(orders)).await;
    }
    if let [_, what, from, to] = args.as_slice()
        && what == "pack-theme"
    {
        if let Err(why) = themes::pack_by_hand(std::path::Path::new(from), std::path::Path::new(to)) {
            eprintln!("{why}");
            std::process::exit(1);
        }
        return;
    }
    let dir = data_dir();
    // Only this user may read the folder, because the saved sign-in is in it.
    let private = platform::make_private(&dir);
    let cache = match private.map_err(|e| e.to_string()).and_then(|_| Cache::new(Some(&dir), None, None, None).map_err(|e| e.to_string())) {
        Ok(c) => c,
        Err(e) => {
            log::error!("can't write to {}: {e}", dir.display());
            return account("failed", format!("Sanguine can’t save its files. Check that you can write to {}.", dir.display()));
        }
    };
    let shared = Arc::new(Shared::new(cache, saved_volume()));
    *lock(&shared.makers) = cache::makers();
    *lock(&shared.listeners) = cache::listeners();
    *lock(&shared.photos) = cache::photos();
    *lock(&shared.radios) = cache::radios();
    *lock(&shared.liked) = cache::liked();
    budget::read_kept();
    // On this thread once the start is over: a thread of its own would leave a pool of memory behind it.
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        cover::prune();
        // The settings have these in their places the first time they are opened.
        settings::tell_storage();
        tell(Tell::Devices { list: platform::desktop::devices().await });
    });
    tell(Tell::Player { player: lock(&shared.player).clone() });
    // Before anything that asks for work, which would come to nothing.
    open_work(&shared);
    update::begin(&shared);
    tokio::spawn(update::watch(shared.clone()));
    #[cfg(feature = "update-rehearsal")]
    tokio::spawn(update::clicked(shared.clone()));
    settings::show(&shared);
    tokio::spawn(watch_desktop());
    tokio::spawn(announce_songs(shared.clone()));
    let (keys, mut pressed) = tokio::sync::mpsc::unbounded_channel();
    // A second engine, run for a test, must not take the media keys from the real one.
    if std::env::var_os("SANGUINE_NO_SOUND").is_none() && std::env::var_os("SANGUINE_NO_MEDIA_KEYS").is_none() {
        platform::media::start(&shared, keys);
    }
    let ending = Ending;
    part_with_free_accounts();
    // Said before anyone logs in, so the key can be fetched while the library is.
    if std::env::var_os("SANGUINE_NO_SOUND").is_none() && !sound::has_key() {
        tell(Tell::Sound { needs_key: true, why: "" });
    }
    let mut running = None;
    let mut worn: Option<tokio::task::JoinHandle<()>> = None;
    match shared.cache.credentials() {
        Some(c) => {
            // Before the home page, which has artists on it.
            tell(Tell::Photos { list: lock(&shared.photos).clone().into_iter().collect() });
            plays::show();
            home::show_saved();
            // What was saved last time shows at once; the real thing follows when Spotify answers.
            if let Some(list) = cache::playlists() {
                *lock(&shared.known.listed) = list.iter().map(|p| p.id.clone()).collect();
                tell(Tell::Playlists { list });
                shared.spawn(sync::show_first(shared.clone()));
            }
            if let Some(me) = cache::me() {
                tell(Tell::Me(me));
            }
            blocked::show_saved(&shared);
            quality::show_saved();
            tuning::show_saved();
            running = Some(tokio::spawn(stay_connected(shared.clone(), c)));
        }
        None => account("out", ""),
    }

    let mut lines = BufReader::new(platform::stdin()).lines();
    loop {
        let line = tokio::select! {
            line = lines.next_line() => match line { Ok(Some(l)) => l, _ => break },
            Some(key) = pressed.recv() => {
                requests::answer(&shared, key);
                continue;
            }
            Some(end) = async { Some(running.as_mut()?.await) } => {
                running = None;
                // The player went with the connection.
                sound::gone(&shared);
                if let Ok(End::LoginGone(why)) = end {
                    // Kept, it would be tried again instead of asking in the browser, and the next
                    // login may be another account.
                    forget_account(&shared).await;
                    account("ended", why);
                }
                continue;
            }
        };
        let ask = match serde_json::from_str::<Ask>(&line) {
            Ok(a) => a,
            Err(e) => {
                log::warn!("unreadable request: {e}");
                continue;
            }
        };
        match ask {
            Ask::Ready => update::started(),
            Ask::Connect => {
                if running.is_none() {
                    let shared = shared.clone();
                    running = Some(tokio::spawn(async move {
                        match signin::connect(&shared).await {
                            Some(c) => stay_connected(shared, c).await,
                            None => End::Stopped,
                        }
                    }));
                } else if let Some(link) = lock(&shared.login).clone() {
                    signin::open(&shared, link);
                } else {
                    // The connection is there, but the library didn't come.
                    shared.spawn(sync::open_again(shared.clone()));
                }
            }
            Ask::SignOut => {
                if let Some(r) = running.take() {
                    r.abort();
                    let _ = r.await;
                }
                forget_account(&shared).await;
                account("out", "");
            }
            Ask::SoloistKey { key } => {
                let shared = shared.clone();
                tokio::spawn(async move {
                    match sound::save_key(&key).await {
                        Ok(()) => shared.retry.notify_one(),
                        Err(why) => tell(Tell::Sound { needs_key: true, why }),
                    }
                });
            }
            Ask::OpenKeyPage => {
                tokio::spawn(platform::open_in_browser(sound::KEY_PAGE));
            }
            Ask::OpenAccountPage { page } => {
                tokio::spawn(async move {
                    if !platform::open_in_browser(page.address()).await {
                        tell(Tell::Notice { why: "Your browser didn’t open", fix: "Try again", of: Some(Ask::OpenAccountPage { page }) });
                    }
                });
            }
            Ask::Set { settings } => settings::choose(&shared, settings),
            Ask::ApplyNow => settings::apply_now(&shared),
            Ask::LookAround => {
                tokio::spawn(async { tell(Tell::Devices { list: platform::desktop::devices().await }) });
                tokio::task::spawn_blocking(settings::tell_storage);
                let account = shared.clone();
                shared.spawn(async move {
                    tokio::join!(quality::show(&account), tuning::show(&account));
                });
            }
            Ask::Quality { value } => {
                let account = shared.clone();
                shared.spawn(async move { quality::choose(&account, value).await });
            }
            Ask::Tune { tune } => {
                let account = shared.clone();
                shared.spawn(async move { tuning::choose(&account, tune).await });
            }
            Ask::ClearCache => {
                let shared = shared.clone();
                tokio::task::spawn_blocking(move || settings::clear_cache(&shared));
            }
            Ask::AtLogin { how } => {
                if let Err(e) = platform::desktop::set_at_login(&how) {
                    log::error!("opening at login: {e}");
                    tell(Tell::Notice { why: "Couldn’t change the setting", fix: "Try again", of: None });
                }
                tell_computer(None);
            }
            // One on its way while the account is forgotten would leave its history to the next.
            Ask::Played { thing, started } if shared.cache.credentials().is_some() => plays::note(thing, started),
            Ask::Played { .. } => {}
            // The greeting goes by the clock, which may have been moved since.
            Ask::Home => {
                tell_computer(None);
                shared.spawn(home::refresh(shared.clone()));
            }
            Ask::OpenText { path } => {
                tokio::spawn(async move { platform::open_in_browser(&path).await });
            }
            Ask::Update => {
                tokio::spawn(update::run(shared.clone()));
            }
            Ask::CheckUpdates => {
                tokio::spawn(update::check());
            }
            Ask::OpenReleases => {
                tokio::spawn(platform::open_in_browser(update::RELEASES));
            }
            Ask::AddTheme => {
                tokio::spawn(themes::add());
            }
            Ask::ReplaceTheme => {
                tokio::spawn(themes::replace());
            }
            Ask::RemoveTheme { id } => {
                tokio::spawn(themes::remove(id));
            }
            Ask::ExportTheme { id, own, maker } => {
                tokio::spawn(themes::export(id, own, maker));
            }
            Ask::ShowTheme { id } => {
                tokio::spawn(async move { themes::show(&id).await });
            }
            Ask::MoreThemes => {
                tokio::spawn(themes::more());
            }
            Ask::ThemePicture => {
                tokio::spawn(themes::picture());
            }
            Ask::WearTheme { id, own } => {
                if let Some(old) = worn.replace(tokio::spawn(themes::watch(themes::Worn { id, own }))) {
                    old.abort();
                }
            }
            ask => requests::answer(&shared, ask),
        }
    }
    if let Some(r) = running {
        r.abort();
        let _ = r.await;
    }
    drop(ending);
    std::process::exit(0);
}

const OFFLINE: &str = "Can’t reach Spotify. Check your internet and try again.";
const FREE: &str = "This account doesn’t have Premium. Log in with one that does.";

/// Whether the program is ending by itself, because the window closed or `main` broke down.
static CLOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

struct Ending;

impl Drop for Ending {
    fn drop(&mut self) {
        CLOSING.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// librespot ends the whole program when it learns that an account has no Premium. The login is let go of
/// and the window told on the way out, or the next start would only end the same way.
fn part_with_free_accounts() {
    unsafe extern "C" {
        fn atexit(last: extern "C" fn()) -> std::ffi::c_int;
    }
    extern "C" fn last() {
        if !CLOSING.load(std::sync::atomic::Ordering::SeqCst) {
            forget_files();
            account("ended", FREE);
        }
    }
    // SAFETY: C's own function, given one that lives as long as the program and never unwinds into it.
    unsafe { atexit(last) };
}

/// Removes everything the account left on this computer.
fn forget_files() {
    signin::forget();
    sound::forget();
    cache::clear();
    cover::clear();
}

/// Tells the window about the computer it is on, `dark` or not when that is new.
fn tell_computer(dark: Option<bool>) {
    static LOOK: Mutex<&str> = Mutex::new("");
    let look = {
        let mut look = lock(&LOOK);
        if let Some(dark) = dark {
            *look = if dark { "dark" } else { "light" };
        }
        *look
    };
    tell(Tell::Computer {
        calm: CALM.load(std::sync::atomic::Ordering::Relaxed),
        version: update::ours().to_string(),
        offset: chrono::Local::now().offset().local_minus_utc() / 60,
        look,
        at_login: platform::desktop::at_login().unwrap_or_default(),
        notifies: cfg!(target_os = "linux"),
        updates: update::able(),
        notes: update::notes(),
    });
}

/// Whether the desktop asks for less motion.
static CALM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

async fn watch_desktop() {
    tell_computer(None);
    if platform::less_motion().await {
        CALM.store(true, std::sync::atomic::Ordering::Relaxed);
        tell_computer(None);
    }
    platform::desktop::watch_look(|dark| tell_computer(Some(dark))).await;
}

/// Has the desktop say which song plays when it changes, if the person wants that.
async fn announce_songs(shared: Arc<Shared>) {
    let mut news = shared.news.subscribe();
    let (mut playing, mut last) = (String::new(), 0);
    while news.changed().await.is_ok() {
        let song = {
            let p = news.borrow_and_update();
            if p.status != protocol::Status::Playing || p.track.title.is_empty() || p.track.uri == playing {
                continue;
            }
            p.track.clone()
        };
        // The first one is what the person just started.
        let first = std::mem::replace(&mut playing, song.uri.clone()).is_empty();
        if first || !lock(&shared.settings).notify {
            continue;
        }
        // One skipped at once isn't worth saying, and the picture may still be on its way.
        tokio::time::sleep(Duration::from_millis(700)).await;
        if lock(&shared.player).track.uri == song.uri {
            last = platform::desktop::announce(&song, cover::saved(&song.cover), last).await;
        }
    }
}

/// Makes room for work done for an account.
fn open_work(shared: &Arc<Shared>) {
    let (changes, asked) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = tokio::task::JoinSet::new();
    // Not through `Shared::spawn`: this one lasts as long as the account, and nothing would ever count as over.
    tasks.spawn(requests::make_changes(shared.clone(), asked));
    tasks.spawn(ahead::stay(shared.clone()));
    tasks.spawn(news::stay(shared.clone()));
    tasks.spawn(liked::stay(shared.clone()));
    *lock(&shared.work) = Some(Work { tasks, changes });
}

/// Stops everything being done for the account and forgets all there is about it. The connection
/// has ended by now, and the player with it.
async fn forget_account(shared: &Arc<Shared>) {
    // While there is none, a task that is just finishing can't start another.
    let work = lock(&shared.work).take();
    if let Some(mut work) = work {
        work.tasks.shutdown().await;
    }
    if let Some(session) = lock(&shared.session).take() {
        session.shutdown();
    }
    sound::gone(shared);
    // The player may have been stopped halfway through starting again for new settings.
    *lock(&shared.afterwards) = None;
    settings::applied(shared);
    settings::forget_person(shared);
    *lock(&shared.login) = None;
    forget_files();
    lock(&shared.songs).clear();
    lock(&shared.rows).clear();
    lock(&shared.own).clear();
    lock(&shared.public).clear();
    lock(&shared.stayed).clear();
    *lock(&shared.made) = Default::default();
    shared.holders.forget().await;
    shared.known.forget();
    shared.blocked.forget();
    lock(&shared.dropped).clear();
    lock(&shared.makers).clear();
    lock(&shared.listeners).clear();
    lock(&shared.photos).clear();
    lock(&shared.radios).clear();
    lock(&shared.liked).clear();
    ahead::forget(shared);
    shared.searches.keep("", Vec::new());
    *shared.home_due.lock().await = 0;
    *shared.quality.lock().await = None;
    shared.tuning.forget().await;
    nearby::forget(shared);
    others::forget(shared);
    *lock(&shared.nap) = None;
    *lock(&shared.last_play) = None;
    *lock(&shared.queue) = Default::default();
    shared.asleep.send_replace(false);
    lock(&shared.shown).clear();
    lock(&shared.turns).clear();
    lock(&shared.fetching).clear();
    *lock(&shared.upcoming) = None;
    shared.change(|p| *p = Player { volume: p.volume, repeat: "off".into(), ..Default::default() });
    open_work(shared);
}

/// Why the connection is no longer kept.
enum End {
    /// Spotify no longer takes the login, and what to tell the person when it didn't just run out.
    LoginGone(&'static str),
    /// Anything else. The window has been told.
    Stopped,
}

/// Keeps the connection and the sound going together. Both run inside this one task, so once it has
/// been aborted and awaited the player has been stopped too.
async fn stay_connected(shared: Arc<Shared>, credentials: Credentials) -> End {
    let connected = tokio::sync::Notify::new();
    let sound = async {
        connected.notified().await;
        // Tests of the library alone leave the sound off.
        if std::env::var_os("SANGUINE_NO_SOUND").is_none() {
            sound::stay(shared.clone()).await;
        }
        std::future::pending().await
    };
    tokio::select! {
        end = keep_connection(&shared, credentials, &connected) => end,
        end = sound => end,
    }
}

/// Connects, and connects again whenever the line drops, until the sign-in stops being good.
async fn keep_connection(shared: &Arc<Shared>, first: Credentials, connected: &tokio::sync::Notify) -> End {
    let mut credentials = first;
    let mut misses: u64 = 0;
    let mut ever = false;
    loop {
        if !ever {
            account("connecting", "");
        }
        let began = std::time::Instant::now();
        match connect(shared, credentials.clone()).await {
            Ok(session) => {
                account("in", "");
                // The browser's token works once; the sign-in it turned into lasts.
                if let Some(saved) = shared.cache.credentials() {
                    credentials = saved;
                }
                // Again after a break when it never came.
                if !ever || cache::playlists().is_none() {
                    shared.spawn(sync::open_library(shared.clone(), session.clone()));
                }
                if !ever {
                    ahead::look_soon(shared, ahead::BLOCKED);
                    shared.spawn(sync::send_me(session.clone()));
                    shared.spawn(home::refresh(shared.clone()));
                    // Once for each login. From then on there is a saved answer to show until the settings are opened.
                    if cache::quality().is_none() || cache::tunes().is_none() {
                        let shared = shared.clone();
                        shared.clone().spawn(async move {
                            tokio::join!(quality::show(&shared), tuning::show(&shared));
                        });
                    }
                    connected.notify_one();
                }
                ever = true;
                // Looked at seldom while all is quiet; a request that finds the line dead asks for
                // a look at once.
                while !session.is_invalid() {
                    let _ = tokio::time::timeout(Duration::from_secs(15), shared.poke.notified()).await;
                }
                *lock(&shared.session) = None;
                log::warn!("connection to Spotify ended");
            }
            Err(e) => {
                let text = e.to_string();
                log::error!("could not connect: {text}");
                if text.contains("Premium") || text.contains("premium") {
                    return End::LoginGone(FREE);
                }
                if text.contains("BadCredentials") || text.contains("Bad credentials") {
                    return End::LoginGone("");
                }
                if !ever && misses >= 4 {
                    account("failed", OFFLINE);
                    return End::Stopped;
                }
            }
        }
        misses = if began.elapsed() > Duration::from_secs(60) { 0 } else { misses + 1 };
        tokio::time::sleep(Duration::from_secs(misses.clamp(1, 30))).await;
    }
}

async fn connect(shared: &Arc<Shared>, credentials: Credentials) -> Result<Session, library::Fail> {
    let config = SessionConfig { device_id: device_id(), ..Default::default() };
    let session = Session::new(config, Some(shared.cache.clone()));
    // `library::read` tries again where that is safe.
    session.spclient().set_strategy(librespot_core::spclient::RequestStrategy::TryTimes(1));
    session.connect(credentials, true).await?;
    shared.connected(session.clone());
    Ok(session)
}

/// Stays the same between runs, so Spotify sees one computer rather than a new one each time.
fn device_id() -> String {
    let path = data_dir().join("device_id");
    if let Ok(id) = std::fs::read_to_string(&path)
        && id.len() == 40
        && id.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return id;
    }
    // librespot makes a new random UUID for every default configuration.
    let id = format!("{:0>40}", SessionConfig::default().device_id.replace('-', ""));
    let _ = std::fs::write(path, &id);
    id
}

/// Remembers the volume for next time. Soloist repeats it with every piece of news, so the file
/// is only written when it is a different one.
fn save_volume(percent: u32) {
    static LAST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);
    if LAST.swap(percent, std::sync::atomic::Ordering::SeqCst) != percent {
        let _ = std::fs::write(data_dir().join("volume.txt"), percent.to_string());
    }
}

fn saved_volume() -> u32 {
    std::fs::read_to_string(data_dir().join("volume.txt")).ok().and_then(|t| t.trim().parse().ok()).filter(|v| *v <= 100).unwrap_or(60)
}

/// Says that the request `of` came to nothing.
fn failed(what: &str, e: library::Fail, why: &'static str, of: Ask) {
    log::error!("{what}: {e}");
    tell(Tell::Notice { why, fix: "Try again", of: Some(of) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn a_list_is_kept_by_one_at_a_time_and_forgotten_when_nobody_wants_it() {
        let shared = Arc::new(Shared::new(Cache::new(None::<&str>, None, None, None).unwrap(), 50));
        let first = shared.turn("a").await;
        let other = shared.turn("b").await;
        let waiting = tokio::spawn({
            let shared = shared.clone();
            async move {
                let _second = shared.turn("a").await;
                lock(&shared.turns).len()
            }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        drop(other);
        // The one still waited for stays.
        assert_eq!(lock(&shared.turns).keys().collect::<Vec<_>>(), ["a"]);
        drop(first);
        assert_eq!(waiting.await.unwrap(), 1);
        assert!(lock(&shared.turns).is_empty());
    }

    /// Work that lasts, as listening to Spotify does, never keeps the memory of the rest from being handed back.
    #[tokio::test(flavor = "current_thread")]
    async fn lasting_work_is_never_counted_as_busy() {
        let shared = Arc::new(Shared::new(Cache::new(None::<&str>, None, None, None).unwrap(), 50));
        *lock(&shared.work) = Some(Work { tasks: tokio::task::JoinSet::new(), changes: tokio::sync::mpsc::unbounded_channel().0 });
        // Many, so that what other tests run meanwhile can't hide it.
        const MANY: usize = 1000;
        let busy = || BUSY.load(std::sync::atomic::Ordering::Relaxed);
        (0..MANY).for_each(|_| shared.spawn_lasting(std::future::pending()));
        tokio::task::yield_now().await;
        assert!(busy() < MANY, "{}", busy());
        (0..MANY).for_each(|_| shared.spawn(std::future::pending()));
        tokio::task::yield_now().await;
        assert!(busy() >= MANY, "{}", busy());
        let mut work = lock(&shared.work).take().unwrap();
        work.tasks.shutdown().await;
        assert!(busy() < MANY, "{}", busy());
    }
}
