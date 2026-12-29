//! Runs the sound: Spotify's own player, Soloist, hidden, and keeps the window's picture of it true.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

use crate::library::Fail;
use crate::protocol::{Ask, Player, Queued, Song, Status, Tell};
use crate::rules::{self, Act, Rules, Watch};
use crate::{Shared, lock, now_ms, others, pair, platform, queue, settings, tell};

/// How many coming songs are asked for: more than the player lists, which is up to 80.
const QUEUE_ASKED: u32 = 200;

/// How many the player's own news of a change names.
const QUEUE_NEWS: usize = 10;

/// A line to the running Soloist.
#[derive(Clone)]
pub struct Line {
    send: mpsc::UnboundedSender<Value>,
    /// Set while the full list of coming songs has been asked for and not yet answered.
    asked_queue: Arc<std::sync::atomic::AtomicBool>,
}

impl Line {
    #[cfg(test)]
    pub fn to_nobody() -> (Line, mpsc::UnboundedReceiver<Value>) {
        let (send, told) = mpsc::unbounded_channel();
        (Line { send, asked_queue: Arc::default() }, told)
    }

    pub fn command(&self, name: &str, fields: Value) {
        let mut c = json!({ "type": "command", "command": name });
        if let (Some(c), Some(f)) = (c.as_object_mut(), fields.as_object()) {
            c.extend(f.clone());
        }
        let _ = self.send.send(c);
    }

    pub fn skip(&self, songs: u32) {
        (0..songs.min(QUEUE_ASKED)).for_each(|_| self.command("skip_next", json!({})));
    }

    pub fn shuffle(&self, on: bool) {
        self.command("set_shuffle", json!({ "enabled": on }));
    }

    /// The mode being left goes first, as Soloist asks.
    pub fn repeat(&self, mode: &str) {
        let on = |name: &str, on: bool| self.command(name, json!({ "enabled": on }));
        if mode == "track" {
            on("set_repeat_context", false);
            on("set_repeat_track", true);
        } else {
            on("set_repeat_track", false);
            on("set_repeat_context", mode == "context");
        }
    }

    /// Asks for the songs coming up. Soloist's own news of a change names only the first ten.
    pub fn queue(&self) {
        self.asked_queue.store(true, std::sync::atomic::Ordering::SeqCst);
        self.command("get_queue", json!({ "limit": QUEUE_ASKED }));
    }
}

/// What the player was doing when it was put to sleep, to give back when it wakes.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Nap {
    pub track: Song,
    pub position_ms: u32,
    pub shuffle: bool,
    pub repeat: String,
    /// The songs that were coming up. Those the person queued are queued again on waking.
    pub upcoming: Vec<Queued>,
    /// Where the person moved to in the song since the player was last told where to start.
    pub seek: Option<u32>,
    /// Skips asked for since, made once the player is heard.
    pub skips: Vec<Ask>,
}

/// What happens once the player has been stopped for settings the person wanted at once.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Afterwards {
    /// It played: carry on in the same place.
    CarryOn,
    /// Another device plays: only follow it again.
    Follow,
    /// Nothing played: rest until something is wanted.
    Rest,
}

/// How long nothing may play before Soloist is stopped to give its memory back. It starts again,
/// in about a second, the next time something is played. `SANGUINE_SLEEP_AFTER` gives another
/// number of seconds; 0 keeps it running always.
fn sleep_after() -> Option<Duration> {
    let seconds = std::env::var("SANGUINE_SLEEP_AFTER").ok().and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(600);
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

/// For trying sleep and waking beside a copy that is playing: the player sleeps even while the
/// account plays somewhere else, and waking stops short of starting any sound or touching the queue.
pub fn rehearsing() -> bool {
    std::env::var_os("SANGUINE_REHEARSE").is_some()
}

/// What Spotify's own apps call this player when they tell it what to do. Soloist keeps it in its
/// folder. `SANGUINE_REMOTE_DEVICE` names another player instead, for trying things on one that is
/// already running.
pub fn device_id() -> Option<String> {
    if let Ok(id) = std::env::var("SANGUINE_REMOTE_DEVICE") {
        return Some(id).filter(|id| !id.trim().is_empty());
    }
    let id = std::fs::read_to_string(root().join("data/.device_id")).ok()?;
    Some(id.trim().to_string()).filter(|id| !id.is_empty())
}

/// The name Spotify shows for this player, on a phone for instance.
pub fn device_name() -> String {
    std::env::var("SANGUINE_DEVICE_NAME").ok().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "Sanguine".into())
}

fn root() -> PathBuf {
    moved().unwrap_or_else(|| platform::data_home().join("soloist"))
}

/// The player's folder when a setting keeps it away from the real one.
pub fn moved() -> Option<PathBuf> {
    apart(std::env::var_os("SANGUINE_SOLOIST").map(PathBuf::from), crate::elsewhere())
}

/// `SANGUINE_SOLOIST` names the player's folder. Without it, a copy whose own files are kept somewhere
/// else keeps its player there too: signing it out or clearing its cache must not reach the real one.
fn apart(soloist: Option<PathBuf>, data: Option<PathBuf>) -> Option<PathBuf> {
    soloist.or_else(|| data.map(|data| data.join("soloist")))
}

/// The player's program, once it has been downloaded.
fn program() -> PathBuf {
    root().join("bin").join(platform::PLAYER)
}

pub const KEY_PAGE: &str = "https://developer.spotify.com/dashboard/soloist";

/// Whether this computer has a Soloist key, good or not.
pub fn has_key() -> bool {
    std::fs::read_dir(root().join("data/credentials")).is_ok_and(|mut files| files.next().is_some())
}

/// Saves the person's own Soloist key, which Spotify asks every user of Soloist to have. Answers what to
/// tell them when it can't be.
pub async fn save_key(key: &str) -> Result<(), &'static str> {
    let key = key.trim();
    if key.is_empty() || key.len() > 4096 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(BAD_KEY);
    }
    // It may be on its way already, for the sound.
    while !program().exists() {
        match fetch().await {
            Err(e) if e.to_string() == IN_USE => tokio::time::sleep(Duration::from_millis(500)).await,
            Err(e) => {
                log::error!("key: {e}");
                return Err("Couldn’t download Spotify’s player. Check your internet, then save the key again.");
            }
            Ok(()) => {}
        }
    }
    give_key(key).await.map_err(|e| {
        log::error!("key: {e}");
        BAD_KEY
    })
}

const BAD_KEY: &str = "That key didn’t work. Copy it again from Spotify’s page.";

async fn give_key(key: &str) -> Result<(), Fail> {
    private_data()?;
    let mut child = platform::quiet(program())
        .args(["setup-api-key", "--data-dir"])
        .arg(root().join("data"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut to) = child.stdin.take() {
        tokio::io::AsyncWriteExt::write_all(&mut to, format!("{key}\n").as_bytes()).await?;
    }
    if child.wait().await?.success() { Ok(()) } else { Err("Soloist didn't take the key".into()) }
}

/// Soloist's folder holds the key and the sign-in, so only this user may open it.
fn private_data() -> std::io::Result<()> {
    platform::make_private(&root().join("data"))
}

/// Claims Soloist's folder for running or replacing the player, and stops one that a crashed engine left
/// running there. The system lets go of a claim even when the engine crashes.
async fn claim() -> Result<std::fs::File, Fail> {
    private_data()?;
    let data = root().join("data");
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(data.join("engine.lock"))?;
    lock.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => Fail::from(IN_USE),
        std::fs::TryLockError::Error(e) => e.into(),
    })?;
    platform::stop_left_over(&data).await;
    Ok(lock)
}

const IN_USE: &str = "another copy of Sanguine is running the player";

/// Notes that the player has stopped.
pub fn gone(shared: &Shared) {
    *lock(&shared.line) = None;
    settings::running(shared, None);
    shared.sound.send_replace(false);
}

/// Keeps Soloist running for as long as the task lives.
pub async fn stay(shared: Arc<Shared>) {
    let (mut misses, mut refusals) = (0u64, 0);
    let mut waiting = false;
    loop {
        let began = std::time::Instant::now();
        let had_key = has_key();
        let why = match run(&shared).await {
            Ok(why) => why,
            Err(e) => e.to_string(),
        };
        gone(&shared);
        shared.change(|p| {
            // What another device plays goes on without it.
            if p.status != Status::Idle && !others::elsewhere(&shared) {
                p.status = Status::Paused;
            }
        });
        // Not a failure: the other copy has the sound until it closes or its player sleeps.
        if why == IN_USE {
            if !std::mem::replace(&mut waiting, true) {
                tell(Tell::Notice { why: "Sanguine is open twice", fix: "Close the other copy", of: None });
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            continue;
        }
        waiting = false;
        if why == "asleep" {
            log::info!("sound asleep");
            let mut asleep = shared.asleep.subscribe();
            let next = lock(&shared.afterwards).take();
            if let Some(next) = next {
                after_applying(&shared, next);
            }
            while *asleep.borrow_and_update() {
                if asleep.changed().await.is_err() {
                    return;
                }
            }
            log::info!("sound waking");
            (misses, refusals) = (0, 0);
            continue;
        }
        log::error!("sound ended: {why}");
        misses = if began.elapsed() > Duration::from_secs(60) { 1 } else { misses + 1 };
        if (why.starts_with("expired") || why == "missing") && misses < 3 && fetch().await.is_ok() {
            continue;
        }
        let low = why.to_lowercase();
        // Soloist turns a sign-in down outright when Spotify doesn't know its key.
        let wrong_key = why.contains("Soloist refused the code");
        if low.contains("api key") || low.contains("api-key") || wrong_key {
            // Nothing more to do until the person gives their key.
            tell(Tell::Sound { needs_key: true, why: if had_key { BAD_KEY } else { "" } });
            shared.retry.notified().await;
            (misses, refusals) = (0, 0);
            continue;
        }
        if misses > 1 || why.starts_with("pairing") {
            let (why, fix) = explain(&why);
            tell(Tell::Notice { why, fix, of: None });
        }
        // Spotify shouldn't be asked for pairing codes over and over.
        refusals = if why.starts_with("pairing") { refusals + 1 } else { 0 };
        if refusals >= 3 {
            log::error!("the player was refused three times; waiting before asking again");
            let _ = tokio::time::timeout(Duration::from_secs(600), shared.retry.notified()).await;
            refusals = 0;
            continue;
        }
        tokio::time::sleep(Duration::from_secs((misses * 2).min(30))).await;
    }
}

/// Turns what went wrong into something worth showing, and what to do about it.
fn explain(why: &str) -> (&'static str, &'static str) {
    if why == "missing" {
        ("Couldn’t get Spotify’s player", "Check your internet")
    } else if why == "offline" {
        ("No connection", "Check your internet")
    } else if why.starts_with("pairing") {
        ("Couldn’t connect the sound", "Quit and reopen Sanguine")
    } else {
        ("The sound stopped", "It’s starting again")
    }
}

/// Downloads Spotify's current Soloist build. Builds stop working 90 days after they are made.
pub async fn fetch() -> Result<(), Fail> {
    let (url, file) = platform::player_download().ok_or("Spotify has no player for this kind of computer")?;
    let _claim = claim().await?;
    let (bin, new) = (root().join("bin"), root().join("new"));
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new)?;
    // Windows ships curl and tar too, and its tar also opens the zip Spotify offers there. Both stop
    // with this task, so a later try never finds one still writing here.
    let archive = new.join(file);
    let done = async |program: &mut tokio::process::Command| {
        // Without the pipes to the window, which would think the engine there for as long as one of these held them.
        program.stdin(Stdio::null()).stdout(Stdio::null()).kill_on_drop(true).status().await.map(|s| s.success())
    };
    let opened = done(platform::quiet("curl").args(["-fsSL", "--max-time", "180", "-o"]).arg(&archive).arg(&url)).await?
        && done(platform::quiet("tar").arg("-xf").arg(&archive).arg("-C").arg(&new)).await?;
    let _ = std::fs::remove_file(&archive);
    if !opened || !new.join(platform::PLAYER).exists() {
        let _ = std::fs::remove_dir_all(&new);
        return Err("the Soloist download failed".into());
    }
    if bin.exists() {
        std::fs::remove_dir_all(&bin)?;
    }
    Ok(std::fs::rename(new, bin)?)
}

async fn run(shared: &Arc<Shared>) -> Result<String, Fail> {
    let root = root();
    let slept = lock(&shared.nap).is_some();
    lock(&shared.queue).restarted(slept);
    // Declared before the player, so it is let go only after the player has been stopped.
    let _claim = claim().await?;
    if !program().exists() {
        return Ok("missing".into());
    }
    let data = root.join("data");
    let wanted = lock(&shared.settings).clone();
    let devices = if wanted.device.is_empty() { Vec::new() } else { platform::desktop::devices().await };
    // Before anything is there to be cleared away.
    settings::running(shared, Some(wanted.clone()));
    let cache = settings::songs_dir();
    std::fs::create_dir_all(&cache)?;
    let full_volume = wanted.full_volume;
    let port_file = data.join("ws.port");
    let _ = std::fs::remove_file(&port_file);
    let mut child = platform::tied_to_us(&program())
        // Soloist's full chatter is only worth having when someone is looking for a problem.
        .args(if log::log_enabled!(log::Level::Debug) { &["--verbose"][..] } else { &[] })
        .args(["--device-name", &device_name(), "--integrator-name", "Sanguine", "--ws", "127.0.0.1:0", "--data-dir"])
        .arg(&data)
        .arg("--cache-dir")
        .arg(&cache)
        .args(["--initial-volume", &lock(&shared.player).volume.to_string()])
        .args(wanted.options(&devices))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let pid = child.id().ok_or("Soloist didn't start")?;
    let last = Arc::new(std::sync::Mutex::new(String::new()));
    if let Some(out) = child.stdout.take() {
        tokio::spawn(listen(out, last.clone()));
    }
    if let Some(err) = child.stderr.take() {
        tokio::spawn(listen(err, last.clone()));
    }

    let mut port = None;
    for _ in 0..150 {
        if let Some(status) = child.try_wait()? {
            tokio::time::sleep(Duration::from_millis(100)).await;
            return Ok(ended(status, &lock(&last)));
        }
        port = std::fs::read_to_string(&port_file).ok().and_then(|t| t.trim().parse::<u16>().ok());
        if port.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let port = port.ok_or("Soloist didn't open its control socket")?;
    let (mut heard, mut out) = crate::ws::connect(port).await?;
    let (send, mut wanted) = mpsc::unbounded_channel::<Value>();
    let asked_queue = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // Soloist restores a saved sign-in by itself within a moment. Only when none arrives is it
    // handed ours, and then it gets a while to take it.
    let (mut signed_in, mut asked) = (false, false);
    let mut check_at = tokio::time::Instant::now() + RESTORE_WAIT;
    // For going to sleep: when something last played or was asked for, and what is coming up.
    let rest = sleep_after();
    let mut quiet_since = tokio::time::Instant::now();
    let mut upcoming: Vec<Queued> = Vec::new();
    let mut look = tokio::time::interval(rest.map_or(Duration::from_secs(3600), |r| (r / 4).clamp(Duration::from_secs(1), Duration::from_secs(20))));
    // For starting again with other settings: how many looks in a row found nothing playing.
    let mut calm = 0;
    let mut soon = tokio::time::interval(Duration::from_secs(1));
    soon.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_ten: Vec<Queued> = Vec::new();
    let mut said = Player::default();
    let mut watch = Watch::default();
    let mut again = tokio::time::interval(Duration::from_secs(1));
    again.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            status = child.wait() => return Ok(ended(status?, &lock(&last))),
            Some(command) = wanted.recv() => {
                quiet_since = tokio::time::Instant::now();
                calm = 0;
                out.text(&command.to_string()).await?;
            }
            _ = look.tick() => {
                let Some(rest) = rest else { continue };
                if busy(shared) || !signed_in {
                    quiet_since = tokio::time::Instant::now();
                } else if quiet_since.elapsed() >= rest {
                    fall_asleep(shared, &upcoming, &mut child).await;
                    return Ok("asleep".into());
                }
            }
            // It takes new settings only when it starts, so it sleeps early to start with it next
            // time. The few seconds keep a gap between two songs from counting as quiet.
            _ = soon.tick(), if settings::waiting(shared) => {
                calm = if busy(shared) || !signed_in { 0 } else { calm + 1 };
                if calm > CALM {
                    fall_asleep(shared, &upcoming, &mut child).await;
                    return Ok("asleep".into());
                }
            }
            // It may have done nothing, and then there is no news of it either.
            _ = again.tick(), if watch.unsettled() => {
                let next = said.clone();
                follow_rules(shared, &mut watch, &mut said, next);
            }
            _ = shared.apply.notified(), if signed_in => {
                // It may have been set back meanwhile.
                if !settings::waiting(shared) {
                    settings::applied(shared);
                    continue;
                }
                *lock(&shared.afterwards) = Some(afterwards(shared));
                fall_asleep(shared, &upcoming, &mut child).await;
                return Ok("asleep".into());
            }
            _ = tokio::time::sleep_until(check_at), if !signed_in => {
                if asked {
                    return Ok(format!("pairing: Soloist didn't take the sign-in: {}", lock(&last)));
                }
                asked = true;
                let Some(session) = shared.session_soon().await else { return Ok("offline".into()) };
                if let Err(e) = pair::pair(&session, pid).await {
                    return Ok(format!("pairing: {e}"));
                }
                check_at = tokio::time::Instant::now() + Duration::from_secs(20);
            }
            frame = heard.next() => match frame {
                Some(Ok(crate::ws::Frame::Text(text))) => {
                    let Ok(mut event) = serde_json::from_str::<Value>(&text) else { continue };
                    // It is as loud as it can be, whatever volume it repeats. The one from before is kept for afterwards.
                    if full_volume && let Some(event) = event.as_object_mut() {
                        event.remove("volume");
                    }
                    if let Some(here) = event["is_active"].as_bool() {
                        let before = shared.here.swap(here, std::sync::atomic::Ordering::SeqCst);
                        others::heard_ours(shared, here, before, matches!(event["status"].as_str(), Some("playing" | "buffering")));
                    }
                    if event["type"] == "auth_state" {
                        let now = event["logged_in"] == true;
                        log::info!("sound signed in: {now}");
                        if signed_in && !now {
                            // Signed out later on: give it the same chance to come back.
                            (asked, check_at) = (false, tokio::time::Instant::now() + RESTORE_WAIT);
                        }
                        signed_in = now;
                        *lock(&shared.line) = signed_in.then(|| Line { send: send.clone(), asked_queue: asked_queue.clone() });
                        shared.sound.send_replace(signed_in);
                        if signed_in {
                            tell(Tell::Sound { needs_key: false, why: "" });
                        }
                    }
                    if event["type"] == "queue_changed" && others::elsewhere(shared) {
                        asked_queue.store(false, std::sync::atomic::Ordering::SeqCst);
                        continue;
                    }
                    if event["type"] == "queue_changed" {
                        // News of a change is cut short, so it is answered by asking for all of it.
                        let all = queued(&event["upcoming"]);
                        let asked = asked_queue.swap(false, std::sync::atomic::Ordering::SeqCst);
                        // One of ten songs may be news that came before the answer, unless it comes twice.
                        let ten = all.len() == QUEUE_NEWS && all != last_ten;
                        last_ten = if ten { all.clone() } else { Vec::new() };
                        if asked && !ten || all.len() > QUEUE_NEWS {
                            watch.listed(&all, &said.track.uri);
                            let whole = event["upcoming"].as_array().is_some_and(|there| there.len() == all.len()) && all.len() < QUEUE_ASKED as usize;
                            lock(&shared.queue).listed(all, queued(&event["previous"]), &said.track.uri, whole);
                            upcoming = queue::show_known(shared);
                            queue::settle_returned(shared);
                        } else if let Some(line) = lock(&shared.line).clone() {
                            line.queue();
                        }
                        continue;
                    }
                    if event["type"] == "error" {
                        log::error!("Soloist refused: {}", event["message"]);
                    }
                    if let Some(heard) = event["volume"].as_u64() {
                        let (keep, until) = *lock(&shared.hold_volume);
                        if now_ms() < until && heard != u64::from(keep) {
                            let _ = send.send(json!({ "type": "command", "command": "set_volume", "volume": keep }));
                            continue;
                        }
                        // Changed from a phone or the desktop's own controls: remember it. While another device plays it may be that one's.
                        if shared.here.load(std::sync::atomic::Ordering::SeqCst) || !busy(shared) {
                            crate::save_volume(heard.min(100) as u32);
                        }
                    }
                    let mut next = said.clone();
                    apply(&mut next, &event, now_ms());
                    // The rules are for what plays here, and the window is told of the other device by Spotify.
                    if others::keeps_own(shared, &next) {
                        said = next;
                        continue;
                    }
                    if next.track.uri != said.track.uri {
                        lock(&shared.queue).started(&next.track.uri);
                    }
                    if !follow_rules(shared, &mut watch, &mut said, next) {
                        continue;
                    }
                    hear(shared, &mut said, &event);
                    crate::playback::drop_stale_nap(shared);
                }
                Some(Ok(crate::ws::Frame::Ping(body))) => out.pong(&body).await?,
                Some(Ok(crate::ws::Frame::Other)) => {}
                Some(Err(e)) => return Err(e.into()),
                None => return Ok(format!("closed its socket: {}", lock(&last))),
            }
        }
    }
}

const RESTORE_WAIT: Duration = Duration::from_secs(2);

/// Seconds without music before the player is started again for new settings.
const CALM: u32 = 5;

/// Whether the music plays, here or on another device: our player stays awake for either, to take it over.
pub fn busy(shared: &Shared) -> bool {
    matches!(lock(&shared.player).status, Status::Playing | Status::Loading) && !rehearsing()
}

/// How far into its song the player is at `now`.
pub fn place(p: &Player, now: u64) -> u32 {
    let ran = if p.status == Status::Playing { now.saturating_sub(p.at_ms) as u32 } else { 0 };
    let at = p.position_ms.saturating_add(ran);
    if p.track.ms > 0 { at.min(p.track.ms) } else { at }
}

fn afterwards(shared: &Shared) -> Afterwards {
    // A song being started here plays here, whatever was reported last.
    let starting = shared.starting.try_lock().is_err();
    match (busy(shared), starting || shared.here.load(std::sync::atomic::Ordering::SeqCst)) {
        (true, true) => Afterwards::CarryOn,
        (true, false) => Afterwards::Follow,
        (false, _) => Afterwards::Rest,
    }
}

/// The player has been stopped for new settings: brings back what it was doing.
fn after_applying(shared: &Arc<Shared>, next: Afterwards) {
    match next {
        Afterwards::Rest => settings::applied(shared),
        Afterwards::Follow => {
            // Without a nap there is nothing for it to take back from the other device.
            *lock(&shared.nap) = None;
            shared.asleep.send_replace(false);
            settings::applied(shared);
        }
        Afterwards::CarryOn => {
            let wanted = *shared.wanted.borrow();
            if wanted.choice == shared.applying_since.load(std::sync::atomic::Ordering::SeqCst) {
                crate::requests::answer(shared, Ask::Resume);
            } else if wanted.quiet {
                return settings::applied(shared);
            }
            // A song chosen meanwhile wakes the player by itself, and is waited for the same way.
            let account = shared.clone();
            let shared = shared.clone();
            account.spawn(async move {
                let mut news = shared.news.subscribe();
                // Paused alone is not the end: that is also what a start that failed and is tried again looks
                // like. The request itself gives up, with an error, well before this does.
                let over = |p: &Player| p.status == Status::Playing || !p.error.is_empty() || shared.wanted.borrow().quiet;
                let _ = tokio::time::timeout(Duration::from_secs(90), news.wait_for(over)).await;
                settings::applied(&shared);
                shared.change(|p| {
                    if p.status != Status::Playing && !p.error.is_empty() {
                        p.error = "No sound. Press play, or change the setting back.".into();
                    }
                });
            });
        }
    }
}

/// What there is to go on with later. With the music on another device it is all from there, the songs coming up and the list
/// they are from too, as the song that shows is.
pub fn nap_of(shared: &Shared, upcoming: &[Queued]) -> Nap {
    let there = others::music_there(shared);
    if let Some((_, context)) = &there {
        *lock(&shared.last_play) = Some(context).filter(|c| !c.is_empty()).map(|c| json!({ "context_uri": c }));
    }
    let p = lock(&shared.player);
    Nap {
        track: p.track.clone(),
        position_ms: place(&p, now_ms()),
        shuffle: p.shuffle,
        repeat: p.repeat.clone(),
        upcoming: there.map_or_else(|| upcoming.to_vec(), |t| t.0),
        seek: None,
        skips: Vec::new(),
    }
}

/// Stops the player, noting what it was doing for when it wakes.
async fn fall_asleep(shared: &Shared, upcoming: &[Queued], child: &mut tokio::process::Child) {
    let nap = nap_of(shared, upcoming);
    // Marked asleep before the line goes, so a request that finds no line knows why. One still there
    // was never given back, and has more in it.
    lock(&shared.nap).get_or_insert(nap);
    shared.asleep.send_replace(true);
    shared.sound.send_replace(false);
    *lock(&shared.line) = None;
    platform::stop(child).await;
}

/// Why Soloist stopped. It exits with 10 when its build is too old to run.
fn ended(status: std::process::ExitStatus, said: &str) -> String {
    if status.code() == Some(10) { format!("expired: {said}") } else { format!("{status}: {said}") }
}

/// Forgets Soloist's saved sign-in, keeping its key and its name.
pub fn forget() {
    for part in ["settings", "cache"] {
        let _ = std::fs::remove_dir_all(root().join("data").join(part));
    }
}

/// Keeps the last thing Soloist printed that says something went wrong.
async fn listen(from: impl tokio::io::AsyncRead + Unpin, last: Arc<std::sync::Mutex<String>>) {
    let mut lines = BufReader::new(from).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        log::debug!("soloist: {line}");
        if line.contains("rror") || line.contains("expired") || line.contains("failed") {
            *lock(&last) = line;
        }
    }
}

/// Corrects the player when what it now does, `next`, isn't to play. Answers whether that is for the window to know.
fn follow_rules(shared: &Arc<Shared>, watch: &mut Watch, said: &mut Player, mut next: Player) -> bool {
    let (line, now) = (lock(&shared.line).clone(), now_ms());
    let Some(line) = line.filter(|_| shared.here.load(std::sync::atomic::Ordering::SeqCst)) else { return true };
    let wanted = *shared.wanted.borrow();
    if !wanted.quiet {
        watch.chosen(wanted.choice);
    }
    watch.jumps(lock(&shared.jump).take());
    let set = Rules::of(shared);
    // Not every report says these, and the library may know.
    if next.track.explicit.is_none() || next.track.artist_uri.is_empty() {
        let known = lock(&shared.songs).get(&next.track.uri).map(|s| s.song());
        if let Some(known) = known {
            next.track.explicit = next.track.explicit.or(known.explicit);
            if next.track.artist_uri.is_empty() {
                next.track.artist_uri = known.artist_uri;
            }
        }
    }
    let pause = || line.command("pause", json!({}));
    match watch.next(&set, said, &next, wanted.quiet, now) {
        Act::Nothing => {}
        Act::Skip(songs) => line.skip(songs),
        Act::Hold { tell } => {
            if tell {
                pause();
            }
            *said = next;
            return false;
        }
        Act::Rest(song) => {
            // As if it slept there: pressing play starts that song again, in the list it was in.
            let nap =
                Nap { track: song, position_ms: 0, shuffle: next.shuffle, repeat: next.repeat.clone(), upcoming: Vec::new(), seek: None, skips: Vec::new() };
            lock(&shared.nap).get_or_insert(nap);
        }
        Act::Alike(song) => {
            if next.status == Status::Playing || next.status == Status::Loading {
                pause();
            }
            let number = shared.next_play(false);
            shared.going_on.store(number, std::sync::atomic::Ordering::SeqCst);
            shared.change(|p| p.status = Status::Loading);
            let account = shared.clone();
            shared.spawn(async move { rules::play_alike(&account, song, number).await });
        }
        Act::Stop => {
            pause();
            let blocked = set.blocked.contains(&next.track.artist_uri);
            tell(Tell::Notice { why: if blocked { "This artist is blocked" } else { "Explicit songs are off" }, fix: "", of: None });
        }
    }
    true
}

/// Takes in one Soloist event. `said` is what this run of Soloist has reported so far.
fn hear(shared: &Shared, said: &mut Player, event: &Value) {
    let now = now_ms();
    apply(said, event, now);
    let nap = lock(&shared.nap);
    shared.change(|p| {
        let loading = p.status == Status::Loading;
        let from = p.context.clone();
        apply(p, event, now);
        let Some(nap) = nap.as_ref() else { return };
        if said.status == Status::Playing {
            (p.track, p.position_ms, p.at_ms) = (said.track.clone(), said.position_ms, said.at_ms);
        } else {
            // It wakes with a song and settings of its own; what is shown is what it will get.
            (p.track, p.position_ms, p.at_ms) = (nap.track.clone(), nap.position_ms, now);
            (p.shuffle, p.repeat, p.context) = (nap.shuffle, nap.repeat.clone(), from);
            if loading {
                p.status = Status::Loading;
            }
        }
    });
}

/// Applies one Soloist event to the player. Unknown kinds change nothing.
pub fn apply(p: &mut Player, e: &Value, now: u64) {
    if e["item"].is_object() {
        let song = song(&e["item"]);
        if !song.uri.is_empty() {
            if song.uri != p.track.uri {
                (p.position_ms, p.at_ms) = (0, now);
            }
            p.track = song;
            p.error.clear();
        }
    }
    if let Some(s) = e["status"].as_str() {
        let status = match s {
            "playing" => Status::Playing,
            "paused" => Status::Paused,
            "buffering" => Status::Loading,
            _ => Status::Idle,
        };
        // A change without a position starts counting from where it had got to.
        if status != p.status && !e["position"].is_object() {
            if p.status == Status::Playing {
                p.position_ms = p.position_ms.saturating_add(now.saturating_sub(p.at_ms) as u32);
            }
            p.at_ms = now;
        }
        p.status = status;
    }
    if let Some(uri) = e["context"]["uri"].as_str() {
        p.context = page_of(uri);
    }
    if let Some(at) = e["position"]["position_ms"].as_u64() {
        (p.position_ms, p.at_ms) = (at as u32, e["position"]["timestamp_ms"].as_u64().unwrap_or(now));
    }
    if let Some(v) = e["volume"].as_u64() {
        p.volume = v as u32;
    }
    if let Some(on) = e["options"]["shuffle"].as_bool() {
        p.shuffle = on;
    }
    if let Some(r) = e["options"]["repeat"].as_str() {
        p.repeat = r.into();
    }
}

/// The page the window has for what is played from: the liked songs are a part of the account at Spotify, and a list of
/// songs that the window made has none.
pub fn page_of(context: &str) -> String {
    if context.starts_with("spotify:internal:") {
        String::new()
    } else if context.starts_with("spotify:user:") && context.ends_with(":collection") {
        "liked".into()
    } else {
        context.into()
    }
}

/// The songs in a list of the player's, in its order.
fn queued(list: &Value) -> Vec<Queued> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    list.as_array()
        .into_iter()
        .flatten()
        .map(|e| Queued { song: song(&e["item"]), from: text(&e["source"]), uid: text(&e["uid"]) })
        .filter(|q| !q.song.uri.is_empty())
        .collect()
}

fn song(item: &Value) -> Song {
    let d = &item["decorations"];
    let name = |e: &Value| e["decorations"]["identity"]["name"].as_str().unwrap_or_default().to_string();
    let uri = |e: &Value| e["uri"].as_str().unwrap_or_default().to_string();
    let none = Vec::new();
    let makers = d["creators"].as_array().unwrap_or(&none);
    let covers = d["visual_identity"]["cover"].as_array().unwrap_or(&none);
    let cover = ["default", "large", "xlarge", "small"].iter().find_map(|size| covers.iter().find(|c| c["size"] == *size)).or(covers.first());
    Song {
        uri: uri(item),
        title: name(item),
        artist: makers.iter().map(|c| name(&c["entity"])).filter(|n| !n.is_empty()).collect::<Vec<_>>().join(", "),
        artist_uri: makers.first().map(|c| uri(&c["entity"])).unwrap_or_default(),
        album: name(&d["parent"]["entity"]),
        album_uri: uri(&d["parent"]["entity"]),
        cover: cover.and_then(|c| c["url"].as_str()).unwrap_or_default().into(),
        ms: d["playback"]["duration_ms"].as_u64().unwrap_or(0) as u32,
        explicit: d["playback"]["content_ratings"].as_array().map(|all| all.iter().any(|r| r == "explicit")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soloists_events_move_the_player() {
        let mut p = Player::default();
        apply(
            &mut p,
            &json!({
                "type": "playback_state", "status": "playing", "volume": 42,
                "item": { "uri": "spotify:track:1", "decorations": {
                    "identity": { "name": "One" }, "playback": { "duration_ms": 9000 },
                    "creators": [{ "entity": { "uri": "spotify:artist:a", "decorations": { "identity": { "name": "A" } } } }],
                    "parent": { "entity": { "uri": "spotify:album:b", "decorations": { "identity": { "name": "B" } } } },
                    "visual_identity": { "cover": [{ "url": "s", "size": "small" }, { "url": "d", "size": "default" }] } } },
                "position": { "position_ms": 10, "timestamp_ms": 100, "speed": 1.0 },
                "options": { "shuffle": true, "repeat": "context" }
            }),
            500,
        );
        assert_eq!((p.track.title.as_str(), p.track.artist.as_str(), p.track.album.as_str(), p.track.cover.as_str(), p.track.ms), ("One", "A", "B", "d", 9000));
        assert_eq!((p.status, p.volume, p.shuffle, p.repeat.as_str(), p.position_ms, p.at_ms), (Status::Playing, 42, true, "context", 10, 100));
        apply(&mut p, &json!({ "type": "playback_changed", "status": "paused" }), 600);
        assert_eq!((p.status, p.position_ms, p.at_ms), (Status::Paused, 510, 600));
        apply(&mut p, &json!({ "type": "from the future", "item": null }), 700);
        assert_eq!(p.track.title, "One");
    }

    #[test]
    fn coming_songs_keep_their_order_and_reason() {
        let item = |uri: &str| json!({ "uri": uri, "decorations": { "identity": { "name": "N" } } });
        let q = queued(
            &json!([{ "uid": "1", "source": "queue", "item": item("a") }, { "uid": "2", "source": "context", "item": item("b") }, { "uid": "3", "source": "context", "item": {} }]),
        );
        assert_eq!(q.iter().map(|q| (q.song.uri.as_str(), q.from.as_str(), q.uid.as_str())).collect::<Vec<_>>(), [("a", "queue", "1"), ("b", "context", "2")]);
    }

    #[test]
    fn what_it_plays_from_is_the_windows_page() {
        for (context, page) in [
            ("spotify:playlist:p", "spotify:playlist:p"),
            ("spotify:user:me:collection", "liked"),
            ("spotify:internal:sanguine", ""),
            ("spotify:album:a", "spotify:album:a"),
        ] {
            let mut p = Player { context: "before".into(), ..Default::default() };
            apply(&mut p, &json!({ "status": "playing" }), 1);
            assert_eq!(p.context, "before");
            apply(&mut p, &json!({ "context": { "uri": context } }), 1);
            assert_eq!(p.context, page);
        }
    }

    #[test]
    fn a_song_of_liked_songs_plays_from_that_page_by_whatever_address_the_player_names() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        crate::liked::learn(&shared, "spotify:playlist:liked");
        let mut said = Player::default();
        // The list before may still be told of after a press.
        for (context, page) in [("spotify:playlist:p", "spotify:playlist:p"), ("spotify:playlist:liked", "liked"), ("spotify:playlist:p", "spotify:playlist:p")]
        {
            hear(&shared, &mut said, &json!({ "type": "context_changed", "context": { "uri": context, "entity_type": "playlist" } }));
            assert_eq!(lock(&shared.player).context, page);
        }
    }

    #[test]
    fn a_song_that_plays_is_further_than_it_was_last_reported() {
        let mut p = Player { status: Status::Playing, position_ms: 10_000, at_ms: 1_000, ..Default::default() };
        assert_eq!(place(&p, 4_500), 13_500);
        p.track.ms = 12_000;
        assert_eq!(place(&p, 4_500), 12_000);
        p.status = Status::Paused;
        assert_eq!(place(&p, 4_500), 10_000);
    }

    #[test]
    fn a_copy_with_files_of_its_own_keeps_its_player_with_them() {
        let (data, player) = (Some("/tmp/copy/engine".into()), Some("/tmp/second".into()));
        assert_eq!(apart(None, data.clone()), Some("/tmp/copy/engine/soloist".into()));
        assert_eq!(apart(player, data), Some("/tmp/second".into()));
        assert_eq!(apart(None, None), None);
    }

    #[test]
    fn a_test_stays_out_of_the_real_folders() {
        for dir in [crate::data_dir(), crate::cover::dir(), root(), settings::songs_dir()] {
            assert!(!dir.starts_with(platform::data_home()) && !dir.starts_with(platform::cache_home()), "{dir:?}");
        }
    }

    /// The engine's own loop around the stand-in for Soloist, which the settings below are applied to.
    #[cfg(target_os = "linux")]
    mod applying {
        use super::*;
        use std::sync::atomic::Ordering::SeqCst;

        /// Where the player lives comes from the environment, so these run one at a time.
        static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

        struct Stage {
            shared: Arc<Shared>,
            dir: PathBuf,
            running: tokio::task::JoinHandle<()>,
        }

        async fn until(what: &str, seconds: u64, is: impl Fn() -> bool) {
            let end = std::time::Instant::now() + Duration::from_secs(seconds);
            while !is() {
                assert!(std::time::Instant::now() < end, "never came: {what}");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }

        impl Stage {
            async fn set(name: &str, env: &[(&str, &str)]) -> Stage {
                let dir = std::env::temp_dir().join(format!("sanguine-applying-{}-{name}", std::process::id()));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(dir.join("bin")).unwrap();
                let real = concat!(env!("CARGO_MANIFEST_DIR"), "/../scripts/tests/fake-soloist");
                std::os::unix::fs::symlink(real, dir.join("bin/soloist")).unwrap();
                // SAFETY: the tests run one at a time (`.cargo/config.toml`), so no other reads them meanwhile.
                unsafe {
                    std::env::set_var("SANGUINE_SOLOIST", &dir);
                    std::env::set_var("SANGUINE_DATA", dir.join("engine"));
                    for name in ["FAKE_KEEPS", "FAKE_FORGETS", "FAKE_STATUS", "FAKE_ELSEWHERE", "FAKE_FAIL", "FAKE_LIST"] {
                        std::env::remove_var(name);
                    }
                    for (name, value) in env {
                        std::env::set_var(name, value);
                    }
                }
                std::fs::create_dir_all(dir.join("engine")).unwrap();
                let cache = librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap();
                let shared = Arc::new(Shared::new(cache, 55));
                crate::open_work(&shared);
                let running = tokio::spawn(stay(shared.clone()));
                let stage = Stage { shared, dir, running };
                until("the first song", 10, || !lock(&stage.shared.player).track.uri.is_empty() && lock(&stage.shared.line).is_some()).await;
                stage
            }

            fn starts(&self) -> Vec<Vec<String>> {
                let text = std::fs::read_to_string(self.dir.join("starts")).unwrap_or_default();
                text.lines().map(|l| serde_json::from_value(serde_json::from_str::<Value>(l).unwrap()["args"].clone()).unwrap()).collect()
            }

            /// Chooses two settings and has them applied at once.
            async fn apply(&self) {
                let wanted = settings::Settings { level: "loud".into(), cache_mb: 500, ..Default::default() };
                settings::choose(&self.shared, wanted);
                assert!(settings::waiting(&self.shared));
                settings::apply_now(&self.shared);
                // Pressed again, nothing more happens.
                settings::apply_now(&self.shared);
                until("the player stopping", 5, || lock(&self.shared.line).is_none()).await;
            }

            async fn clear(self) {
                self.running.abort();
                let _ = self.running.await;
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_song_that_plays_comes_back_where_it_was() {
            let _one = ONE.lock().await;
            let s = Stage::set("playing", &[]).await;
            until("what comes next", 5, || lock(&s.shared.upcoming).is_none()).await;
            s.apply().await;
            until("the player coming back", 10, || lock(&s.shared.line).is_some()).await;
            // Both settings by one press.
            let starts = s.starts();
            assert_eq!(starts.len(), 2);
            let told = starts[1].join(" ");
            assert!(told.contains("--volume-normalization loud --cache-size 500") && told.contains("--initial-volume 55"), "{told}");
            // It is asked to carry on: the same song, where it had got to, with what was set.
            let nap = lock(&s.shared.nap).as_ref().map(|n| (n.track.uri.clone(), n.position_ms, n.shuffle, n.repeat.clone())).unwrap();
            assert_eq!((nap.0.as_str(), nap.2, nap.3.as_str()), ("spotify:track:0", true, "context"));
            assert!((42_000..52_000).contains(&nap.1), "{}", nap.1);
            assert_eq!(lock(&s.shared.player).status, Status::Loading);
            assert!(s.shared.applying.load(SeqCst) && !settings::waiting(&s.shared));
            // Heard again, it is over. The player says so itself, after what it said on starting: a status
            // set here by hand could be undone by that, before anyone had seen it.
            lock(&s.shared.line).clone().unwrap().command("play", json!({}));
            until("the end of it", 5, || !s.shared.applying.load(SeqCst)).await;
            assert!(lock(&s.shared.player).error.is_empty());
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_paused_song_stays_paused() {
            let _one = ONE.lock().await;
            for status in ["paused", "idle"] {
                let s = Stage::set(status, &[("FAKE_STATUS", status)]).await;
                s.apply().await;
                until("the end of it", 5, || !s.shared.applying.load(SeqCst)).await;
                tokio::time::sleep(Duration::from_millis(300)).await;
                // It rests, and starts with the new settings when something is played.
                assert_eq!((s.starts().len(), *s.shared.asleep.borrow(), settings::waiting(&s.shared)), (1, true, false));
                assert_ne!(lock(&s.shared.player).status, Status::Loading);
                assert_eq!(lock(&s.shared.nap).as_ref().map(|n| n.position_ms), Some(42_000));
                s.clear().await;
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_pause_while_the_player_starts_again_is_kept() {
            let _one = ONE.lock().await;
            let s = Stage::set("pause", &[]).await;
            // Before the player has noticed that it is to start again, and once it has.
            for early in [true, false] {
                s.shared.applying_since.store(s.shared.wanted.borrow().choice, SeqCst);
                s.shared.applying.store(true, SeqCst);
                let mut number = 0;
                if early {
                    number = s.shared.next_play(true);
                }
                let next = afterwards(&s.shared);
                assert_eq!(next, Afterwards::CarryOn);
                if !early {
                    number = s.shared.next_play(true);
                }
                after_applying(&s.shared, next);
                let wanted = *s.shared.wanted.borrow();
                assert_eq!((wanted.number, wanted.quiet, s.shared.applying.load(SeqCst)), (number, true, false));
            }
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn music_on_another_device_is_left_alone() {
            let _one = ONE.lock().await;
            let s = Stage::set("elsewhere", &[("FAKE_ELSEWHERE", "1")]).await;
            let before = s.shared.wanted.borrow().number;
            s.apply().await;
            until("the player coming back", 10, || lock(&s.shared.line).is_some()).await;
            until("the other device's song", 5, || lock(&s.shared.player).status == Status::Playing).await;
            assert_eq!((s.starts().len(), s.shared.wanted.borrow().number), (2, before));
            assert!(lock(&s.shared.nap).is_none() && !s.shared.applying.load(SeqCst));
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn when_it_cannot_start_again_it_says_what_to_do() {
            let _one = ONE.lock().await;
            let s = Stage::set("fails", &[("FAKE_FAIL", "1")]).await;
            s.apply().await;
            until("a second try", 10, || s.starts().len() >= 3).await;
            assert!(s.shared.applying.load(SeqCst));
            // What carrying on ends with when there is no sound after 20 seconds.
            let number = s.shared.wanted.borrow().number;
            crate::playback::stopped(&s.shared, number, "The sound didn’t start. Try again in a moment.");
            until("the end of it", 5, || !s.shared.applying.load(SeqCst)).await;
            until("the advice", 5, || lock(&s.shared.player).error.contains("change the setting back")).await;
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn at_full_volume_no_other_is_taken_and_the_old_one_comes_back() {
            let _one = ONE.lock().await;
            let s = Stage::set("full", &[]).await;
            settings::choose(&s.shared, settings::Settings { full_volume: true, ..Default::default() });
            // Until the player has started again the volume is still ours.
            assert!(settings::waiting(&s.shared) && !settings::volume_fixed(&s.shared));
            settings::apply_now(&s.shared);
            until("the player coming back", 10, || s.starts().len() == 2 && lock(&s.shared.line).is_some()).await;
            assert!(s.starts()[1].contains(&"--volume-passthrough".into()) && settings::volume_fixed(&s.shared));
            // From the window or the desktop, and from a phone.
            crate::requests::answer(&s.shared, Ask::Volume { percent: 90 });
            lock(&s.shared.line).clone().unwrap().command("set_volume", json!({ "volume": 80 }));
            lock(&s.shared.line).clone().unwrap().command("play", json!({}));
            until("the end of it", 5, || !s.shared.applying.load(SeqCst)).await;
            assert_eq!(lock(&s.shared.player).volume, 55);
            settings::choose(&s.shared, settings::Settings::default());
            assert!(settings::volume_fixed(&s.shared));
            settings::apply_now(&s.shared);
            until("the player coming back", 10, || s.starts().len() == 3 && lock(&s.shared.line).is_some()).await;
            assert!(!settings::volume_fixed(&s.shared) && s.starts()[2].join(" ").contains("--initial-volume 55"));
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_setting_changed_back_leaves_nothing_to_apply() {
            let _one = ONE.lock().await;
            let s = Stage::set("back", &[]).await;
            settings::choose(&s.shared, settings::Settings { exclusive: true, ..Default::default() });
            assert!(settings::waiting(&s.shared));
            settings::choose(&s.shared, settings::Settings::default());
            assert!(!settings::waiting(&s.shared));
            settings::apply_now(&s.shared);
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!((s.starts().len(), s.shared.applying.load(SeqCst)), (1, false));
            assert_eq!(lock(&s.shared.player).status, Status::Playing);
            s.clear().await;
        }

        /// Moves on to the next song, as at the end of one, and waits for `uri` to be shown with `status`.
        async fn on_to(s: &Stage, uri: &str, status: Status) {
            until("what comes next", 5, || lock(&s.shared.upcoming).is_some()).await;
            lock(&s.shared.line).as_ref().unwrap().skip(1);
            until(uri, 5, || {
                let p = lock(&s.shared.player);
                p.track.uri == format!("spotify:track:{uri}") && p.status == status
            })
            .await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn without_autoplay_the_music_rests_at_the_last_song() {
            let _one = ONE.lock().await;
            let s = Stage::set("autoplay", &[("FAKE_LIST", "a b *c *d")]).await;
            settings::choose(&s.shared, settings::Settings { autoplay: false, ..Default::default() });
            until("the suggestions leaving", 5, || lock(&s.shared.upcoming).as_ref().is_some_and(|u| u.len() == 1)).await;
            on_to(&s, "b", Status::Playing).await;
            on_to(&s, "b", Status::Paused).await;
            assert_eq!(lock(&s.shared.player).position_ms, 0);
            assert_eq!(lock(&s.shared.nap).as_ref().map(|n| n.track.uri.clone()), Some("spotify:track:b".into()));
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn explicit_songs_are_passed_over_until_none_are_left() {
            let _one = ONE.lock().await;
            let s = Stage::set("explicit", &[("FAKE_LIST", "a !b !c d !e")]).await;
            settings::choose(&s.shared, settings::Settings { explicit: false, autoplay: false, ..Default::default() });
            on_to(&s, "d", Status::Playing).await;
            on_to(&s, "e", Status::Paused).await;
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn songs_of_a_blocked_artist_are_passed_over_until_none_are_left() {
            let _one = ONE.lock().await;
            let s = Stage::set("blocked", &[("FAKE_LIST", "a ~b ~c d ~e f ~g")]).await;
            settings::choose(&s.shared, settings::Settings { autoplay: false, ..Default::default() });
            s.shared.blocked.block("spotify:artist:blocked");
            // This player has yet to hear of it, as the real one just after.
            on_to(&s, "d", Status::Playing).await;
            on_to(&s, "f", Status::Playing).await;
            on_to(&s, "g", Status::Paused).await;
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_song_picked_in_the_queue_is_the_one_that_plays() {
            let _one = ONE.lock().await;
            let s = Stage::set("jump", &[("FAKE_LIST", "a !b c d")]).await;
            settings::choose(&s.shared, settings::Settings { explicit: false, ..Default::default() });
            crate::requests::answer(&s.shared, Ask::ShowQueue);
            until("what comes next", 5, || lock(&s.shared.upcoming).is_some()).await;
            crate::requests::answer(&s.shared, Ask::SkipTo { n: 2 });
            until("c", 5, || lock(&s.shared.player).track.uri == "spotify:track:c").await;
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert_eq!(lock(&s.shared.player).track.uri, "spotify:track:c");
            s.clear().await;
        }

        fn coming(s: &Stage) -> String {
            let songs = lock(&s.shared.upcoming).clone().unwrap_or_default();
            songs.iter().map(|q| q.song.uri.trim_start_matches("spotify:track:")).collect::<Vec<_>>().join(" ")
        }

        /// A stage that plays `a` and has `list` coming up.
        async fn queue_of(name: &str, list: &str, env: (&str, &str)) -> Stage {
            let s = Stage::set(name, &[("FAKE_LIST", &format!("a {list}")), env]).await;
            crate::requests::answer(&s.shared, Ask::ShowQueue);
            until("what comes next", 5, || coming(&s) == list.replace(['*', '+'], "")).await;
            s
        }

        /// Removes the song at `n`, as the window asks for it.
        fn take_out(s: &Stage, n: u32) {
            let q = lock(&s.shared.upcoming).as_ref().unwrap()[n as usize].clone();
            crate::requests::answer(&s.shared, Ask::RemoveFromQueue { n, uri: q.song.uri, uid: q.uid, asked: 1 });
        }

        async fn settled(s: &Stage) {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(tokio::time::timeout(Duration::from_secs(8), s.shared.requeueing.lock()).await.expect("it settles"));
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn songs_removed_from_the_queue_leave_the_player_too() {
            let _one = ONE.lock().await;
            let s = queue_of("removed", "+b b c d *e f g h i j k l m", ("FAKE_KEEPS", "0")).await;
            // The second of two copies, and several faster than Spotify answers.
            take_out(&s, 1);
            assert_eq!(coming(&s), "b c d e f g h i j k l m");
            take_out(&s, 2);
            take_out(&s, 2);
            assert_eq!(coming(&s), "b c f g h i j k l m");
            settled(&s).await;
            for next in ["b", "c", "f"] {
                on_to(&s, next, Status::Playing).await;
            }
            crate::requests::answer(&s.shared, Ask::ShowQueue);
            until("the rest", 5, || coming(&s) == "g h i j k l m").await;
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn an_undone_removal_is_undone_in_the_player_too() {
            let _one = ONE.lock().await;
            // It still knows the song by its uid, or it has to be queued again.
            for forgets in ["0", "1"] {
                let s = queue_of("undone", "+b c d e", ("FAKE_FORGETS", forgets)).await;
                take_out(&s, 1);
                settled(&s).await;
                crate::requests::answer(&s.shared, Ask::PutBack { removed: 1, asked: 2 });
                assert_eq!(coming(&s), "b c d e");
                tokio::time::sleep(Duration::from_millis(2_600)).await;
                settled(&s).await;
                assert_eq!(coming(&s), "b c d e");
                // The player's own list says the same, with nothing left to do.
                *lock(&s.shared.upcoming) = None;
                crate::requests::answer(&s.shared, Ask::ShowQueue);
                until("its list", 5, || coming(&s) == "b c d e").await;
                let queued = crate::playback::by_hand(lock(&s.shared.upcoming).as_ref().unwrap()).len();
                assert_eq!(queued, if forgets == "1" { 2 } else { 1 });
                for next in ["b", "c", "d"] {
                    on_to(&s, next, Status::Playing).await;
                }
                s.clear().await;
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_removed_song_that_shuffling_brings_back_goes_again() {
            let _one = ONE.lock().await;
            let s = queue_of("removed-shuffle", "b c d", ("FAKE_KEEPS", "0")).await;
            take_out(&s, 1);
            settled(&s).await;
            crate::requests::answer(&s.shared, Ask::Shuffle { on: false });
            crate::requests::answer(&s.shared, Ask::ShowQueue);
            until("the list as it was, without it", 5, || coming(&s) == "b d").await;
            settled(&s).await;
            on_to(&s, "b", Status::Playing).await;
            on_to(&s, "d", Status::Playing).await;
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_song_the_player_keeps_comes_back() {
            let _one = ONE.lock().await;
            for env in [("FAKE_KEEPS", "1"), ("FAKE_ELSEWHERE", "1")] {
                let s = queue_of("kept", "b c d", env).await;
                // Elsewhere it is given back at once, by another thread, which could be before the look at it here.
                let turn = s.shared.requeueing.lock().await;
                take_out(&s, 1);
                assert_eq!(coming(&s), "b d");
                drop(turn);
                settled(&s).await;
                assert_eq!(coming(&s), "b c d");
                s.clear().await;
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_song_picked_right_after_a_removal_is_the_one_that_plays() {
            let _one = ONE.lock().await;
            let s = queue_of("removed-jump", "b c d e", ("FAKE_KEEPS", "1")).await;
            take_out(&s, 0);
            take_out(&s, 1);
            crate::requests::answer(&s.shared, Ask::SkipTo { n: 2 });
            until("e", 5, || lock(&s.shared.player).track.uri == "spotify:track:e").await;
            s.clear().await;
        }

        fn find(s: &Stage, uri: &str) -> (u32, String, String) {
            let songs = lock(&s.shared.upcoming).clone().unwrap_or_default();
            let n = songs.iter().position(|q| q.song.uri == format!("spotify:track:{uri}")).unwrap();
            (n as u32, songs[n].song.uri.clone(), songs[n].uid.clone())
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_moved_song_moves_in_the_player_too() {
            let _one = ONE.lock().await;
            let s = queue_of("moved", "+b c d *e", ("FAKE_KEEPS", "0")).await;
            for (song, to, asked) in [("e", 0, 1), ("c", 4, 2)] {
                let (n, uri, uid) = find(&s, song);
                crate::requests::answer(&s.shared, Ask::MoveInQueue { n, uri, uid, to, asked });
            }
            assert_eq!(coming(&s), "e b d c");
            settled(&s).await;
            // The player's own list, with nothing left to change in it.
            *lock(&s.shared.upcoming) = None;
            crate::requests::answer(&s.shared, Ask::ShowQueue);
            until("its list", 5, || coming(&s) == "e b d c").await;
            assert_eq!(crate::playback::by_hand(lock(&s.shared.upcoming).as_ref().unwrap()).len(), 2);
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_song_played_from_the_queue_leaves_the_others_there() {
            let _one = ONE.lock().await;
            let s = queue_of("play-now", "+b c d *e", ("FAKE_KEEPS", "0")).await;
            let (n, uri, uid) = find(&s, "d");
            crate::requests::answer(&s.shared, Ask::PlayFromQueue { n, uri, uid, asked: 1 });
            until("d", 8, || lock(&s.shared.player).track.uri == "spotify:track:d").await;
            crate::requests::answer(&s.shared, Ask::ShowQueue);
            until("the others", 5, || coming(&s) == "b c e").await;
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn where_the_player_keeps_its_order_nothing_moves_or_plays() {
            let _one = ONE.lock().await;
            let s = queue_of("moved-refused", "b c d", ("FAKE_KEEPS", "1")).await;
            let (n, uri, uid) = find(&s, "d");
            crate::requests::answer(&s.shared, Ask::PlayFromQueue { n, uri, uid, asked: 1 });
            assert_eq!(coming(&s), "d b c");
            until("the old order", 12, || coming(&s) == "b c d").await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(lock(&s.shared.player).track.uri, "spotify:track:a");
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_song_put_back_is_not_mistaken_for_the_next_one() {
            let _one = ONE.lock().await;
            for ask in [Ask::SkipTo { n: 1 }, Ask::Next] {
                let s = queue_of("undone-early", "b c d", ("FAKE_FORGETS", "1")).await;
                take_out(&s, 0);
                settled(&s).await;
                crate::requests::answer(&s.shared, Ask::PutBack { removed: 1, asked: 2 });
                crate::requests::answer(&s.shared, ask);
                tokio::time::sleep(Duration::from_millis(300)).await;
                assert_eq!(lock(&s.shared.player).track.uri, "spotify:track:a");
                // Once the player has it, it plays.
                until("it is there", 8, || !lock(&s.shared.queue).awaits(1)).await;
                settled(&s).await;
                on_to(&s, "b", Status::Playing).await;
                s.clear().await;
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_song_put_back_that_does_not_play_at_once_is_said_not_to() {
            let _one = ONE.lock().await;
            let s = queue_of("undone-play", "b c d", ("FAKE_FORGETS", "0")).await;
            take_out(&s, 1);
            settled(&s).await;
            crate::requests::answer(&s.shared, Ask::PutBack { removed: 1, asked: 2 });
            let (n, uri, uid) = find(&s, "c");
            crate::requests::answer(&s.shared, Ask::MoveInQueue { n, uri: uri.clone(), uid, to: 0, asked: 3 });
            let plays = crate::queue::play_first(&s.shared, &uri).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(plays, lock(&s.shared.player).track.uri == uri);
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn a_song_played_from_the_queue_of_a_sleeping_player_is_the_one_that_plays() {
            let _one = ONE.lock().await;
            // Queued by hand after another, or from the list, which has it queued again.
            for list in ["+b +d e", "+b c d"] {
                let s = queue_of("nap-play", list, ("FAKE_KEEPS", "0")).await;
                let upcoming = lock(&s.shared.upcoming).clone().unwrap();
                let (n, uri, uid) = find(&s, "d");
                *lock(&s.shared.nap) = Some(Nap {
                    track: Song { uri: "spotify:track:a".into(), ..Default::default() },
                    position_ms: 0,
                    shuffle: false,
                    repeat: "off".into(),
                    upcoming,
                    seek: None,
                    skips: Vec::new(),
                });
                crate::requests::answer(&s.shared, Ask::PlayFromQueue { n, uri, uid, asked: 1 });
                // The wake it asked for gives way, as one that is over has let go of its turn by now.
                s.shared.next_wake();
                until("its turn is over", 5, || s.shared.starting.try_lock().is_ok()).await;
                let nap = lock(&s.shared.nap).take().unwrap();
                lock(&s.shared.queue).restarted(true);
                // The player reports and lists what it has by itself, before it is given anything back.
                lock(&s.shared.line).as_ref().unwrap().command("get_state", json!({}));
                crate::requests::answer(&s.shared, Ask::ShowQueue);
                tokio::time::sleep(Duration::from_millis(200)).await;
                crate::playback::catch_up(&s.shared, nap).await;
                until("d", 8, || lock(&s.shared.player).track.uri == "spotify:track:d").await;
                tokio::time::sleep(Duration::from_millis(300)).await;
                assert_eq!(lock(&s.shared.player).track.uri, "spotify:track:d");
                s.clear().await;
            }
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn songs_picked_one_right_after_another_count_from_the_last() {
            let _one = ONE.lock().await;
            let s = queue_of("jump-again", "b c d e f g", ("FAKE_KEEPS", "1")).await;
            take_out(&s, 1);
            // The window shows `b d e f g`, then `e f g`.
            crate::requests::answer(&s.shared, Ask::SkipTo { n: 2 });
            crate::requests::answer(&s.shared, Ask::SkipTo { n: 2 });
            until("f", 5, || lock(&s.shared.player).track.uri == "spotify:track:f").await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(lock(&s.shared.player).track.uri, "spotify:track:f");
            s.clear().await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn saved_songs_go_once_the_player_is_not_using_them() {
            let _one = ONE.lock().await;
            let s = Stage::set("clear", &[]).await;
            let song = s.dir.join("cache/a/song");
            std::fs::create_dir_all(song.parent().unwrap()).unwrap();
            std::fs::write(&song, "x").unwrap();
            settings::clear_cache(&s.shared);
            assert!(song.exists() && settings::waiting(&s.shared));
            settings::apply_now(&s.shared);
            until("the player coming back", 10, || s.starts().len() == 2 && lock(&s.shared.line).is_some()).await;
            assert!(!song.exists() && !settings::waiting(&s.shared));
            s.clear().await;
        }
    }

    #[test]
    fn problems_are_explained() {
        assert!(explain("missing").0 == "Couldn’t get Spotify’s player");
        assert!(explain("pairing: Spotify wouldn't give a pairing code (400)").0 == "Couldn’t connect the sound");
    }
}
