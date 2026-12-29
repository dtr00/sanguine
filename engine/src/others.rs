//! The other devices of the account: which there are, moving the music between them and this computer, and controlling it
//! while another one plays. Spotify is only listened to while someone looks at the list, the music is being moved, or
//! another device has it. With the music here, everything goes to Soloist and nothing in this file is asked.
//!
//! Moving is Spotify's own `transfer`: it takes the song, its place, the queue, shuffle and repeat along. A queue is only sent to
//! change it where it plays: `their_queue`.

mod their_queue;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use librespot_core::Session;
use librespot_protocol::connect::{Capabilities, Cluster, ClusterUpdate, DeviceInfo, MemberType, PutStateRequest};
use librespot_protocol::devices::DeviceType;
use librespot_protocol::player::{PlayerState, ProvidedTrack};
use protobuf::{Message as _, MessageField};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::library::{Fail, hex, image_url, in_time};
use crate::news::{PING, Said};
use crate::protocol::{self, Ask, Looking, Other, Player, Queued, Song, Status, Tell};
use crate::ws::Frame;
use crate::{Shared, lock, nearby, now_ms, playback, queue, requests, saved_volume, sound, sync, tell};

/// How many songs coming up are shown, as with our own player.
const SHOWN: usize = 50;

/// How long Spotify gets to say that the music moved, and how long the way to that may take before.
const MOVES_IN: Duration = Duration::from_secs(10);

/// The same for a device that was just logged in to be in the account.
const JOINS_IN: Duration = Duration::from_secs(20);

/// How often it is looked whether Spotify still has to be listened to, and how many times it needn't before that ends.
const LOOK: Duration = Duration::from_secs(5);
const LINGERS: u32 = 3;

#[derive(Default)]
pub struct Others {
    known: Mutex<Known>,
    /// Goes up whenever `known` changes.
    news: tokio::sync::watch::Sender<u64>,
    line: Mutex<Line>,
    #[cfg(test)]
    stand_in: Mutex<Option<StandIn>>,
}

#[cfg(test)]
pub fn has_stand_in(shared: &Shared) -> bool {
    lock(&shared.others.stand_in).is_some()
}

/// Answers what is asked of Spotify in tests: what, of which device, and with which body.
#[cfg(test)]
type StandIn = Box<dyn Fn(&str, &str, &Value) -> bool + Send>;

/// What was asked for while another device plays or the music moves, done one after another.
#[derive(Default)]
struct Line {
    asks: VecDeque<Ask>,
    busy: bool,
}

#[derive(Default)]
struct Known {
    told: protocol::Others,
    /// The device that has the music, as Spotify names it, and all about it when it isn't our player.
    at: String,
    away: Option<Away>,
    /// Whether Spotify knows our player now.
    ours_there: bool,
    /// Whether a task listens to Spotify, and whether it hears it.
    listening: bool,
    live: bool,
    /// Why it does: the list is looked at, or our player says that another one plays.
    looked_at: bool,
    lost: bool,
    /// Whether the window shows what another device plays, and what our player said last meanwhile.
    mirrors: bool,
    own: Option<Player>,
    /// The songs Spotify was asked about last, and those the window was told are coming up.
    asked_about: Vec<String>,
    /// What was taken out of the queue of another device.
    undoes: their_queue::Undoes,
    shown: Option<Vec<Queued>>,
}

/// The music on another device.
#[derive(Debug, Default, Clone)]
struct Away {
    id: String,
    /// Its `track` is as much as Spotify says of it by itself.
    player: Player,
    /// The songs coming up. What Spotify says of each is in `queue`.
    next: Vec<Queued>,
    /// All of what Spotify says of its queue.
    queue: their_queue::Theirs,
    context: String,
    cannot: Vec<&'static str>,
    /// Whether it can't go back a song, which starts this one again instead.
    first: bool,
    sets_options: bool,
}

impl Known {
    fn needed(&self) -> bool {
        self.looked_at || self.lost || self.away.is_some() || self.told.moving.is_some()
    }
}

/// Has another device play, for tests elsewhere.
#[cfg(test)]
pub fn move_away(shared: &Shared) {
    lock(&shared.others.known).away = Some(Away::default());
}

/// Whether another device has the music, so that it is the one to be told what to do.
pub fn elsewhere(shared: &Shared) -> bool {
    lock(&shared.others.known).away.is_some()
}

/// Whether the device `id` still has the music, had it in the last minute, or is about to get it.
pub fn needs(shared: &Arc<Shared>, id: &str) -> impl Fn() -> bool + use<> {
    let (shared, id, last) = (shared.clone(), id.to_string(), std::cell::Cell::new(Instant::now()));
    move || {
        let known = lock(&shared.others.known);
        if known.at == id || known.told.moving.as_ref() == Some(&id) {
            last.set(Instant::now());
        }
        last.get().elapsed() < Duration::from_secs(60)
    }
}

/// The songs coming up on the other device that has the music, and the list they are from.
pub fn music_there(shared: &Shared) -> Option<(Vec<Queued>, String)> {
    lock(&shared.others.known).away.as_ref().map(|a| (a.next.clone(), a.context.clone()))
}

/// The next account has its own.
pub fn forget(shared: &Shared) {
    *lock(&shared.others.known) = Known::default();
    *lock(&shared.others.line) = Line::default();
    show(shared);
}

/// Our player reports: whether it has the music, had it before, and says that something plays.
pub fn heard_ours(shared: &Arc<Shared>, here: bool, before: bool, plays: bool) {
    let listen_now = {
        let mut known = lock(&shared.others.known);
        let was = std::mem::replace(&mut known.lost, !here && (plays || before));
        // Without a line to Spotify it is the one to believe.
        if here && !known.live && known.away.take().is_some() {
            known.told.on.clear();
            known.told.cannot.clear();
        }
        known.lost && !was
    };
    if listen_now {
        listen(shared);
    }
    if here {
        mirror(shared);
        show(shared);
    }
}

/// Notes what our player says while the window shows another device. Answers whether it does.
pub fn keeps_own(shared: &Shared, said: &Player) -> bool {
    let mut known = lock(&shared.others.known);
    let away = known.mirrors || known.away.is_some();
    if away {
        known.own = Some(said.clone());
    }
    away
}

/// Takes a request that is about the other devices, or for the one that plays. Answers whether it did.
pub fn takes(shared: &Arc<Shared>, ask: &Ask) -> bool {
    let others = &shared.others;
    match ask {
        Ask::WatchOthers { on } => {
            {
                let mut known = lock(&others.known);
                known.looked_at = *on;
                if *on && known.told.looking == Looking::Failed {
                    known.told.looking = Looking::Now;
                }
            }
            if *on {
                listen(shared);
            }
            nearby::opened(shared, *on);
            return true;
        }
        Ask::FindNearby => {
            nearby::find(shared);
            return true;
        }
        Ask::MoveTo { .. } => {}
        Ask::ShowQueue if elsewhere(shared) => {
            show_queue_again(shared);
            return true;
        }
        Ask::Play { .. }
        | Ask::Resume
        | Ask::Pause
        | Ask::Next
        | Ask::Previous
        | Ask::Seek { .. }
        | Ask::Volume { .. }
        | Ask::Shuffle { .. }
        | Ask::Repeat { .. }
        | Ask::Queue { .. }
        | Ask::QueueAll { .. }
        | Ask::SkipTo { .. }
        | Ask::RemoveFromQueue { .. }
        | Ask::RemoveAllFromQueue { .. }
        | Ask::PutAllBack { .. }
        | Ask::MoveInQueue { .. }
        | Ask::PutBack { .. }
        | Ask::PlayFromQueue { .. } => {
            if !lock(&others.line).busy && !elsewhere(shared) {
                return false;
            }
        }
        _ => return false,
    }
    // Signed out there is nobody to do it for.
    if lock(&shared.work).is_none() {
        return true;
    }
    if let Ask::MoveTo { id } = ask {
        // Picked twice, it is on its way there already.
        if lock(&others.known).told.moving.replace(id.clone()).as_ref() == Some(id) {
            return true;
        }
        show(shared);
        listen(shared);
    }
    let start = {
        let mut line = lock(&others.line);
        line.add(ask.clone());
        !std::mem::replace(&mut line.busy, true)
    };
    if start {
        shared.spawn(work(shared.clone()));
    }
    true
}

impl Line {
    /// Of several of a kind that wait right behind each other only the last counts, as while the volume is dragged. Of
    /// several devices it is the last one wherever it waits.
    fn add(&mut self, ask: Ask) {
        let same = |old: &Ask| matches!((old, &ask), (Ask::Volume { .. }, Ask::Volume { .. }) | (Ask::Seek { .. }, Ask::Seek { .. }));
        if self.asks.back().is_some_and(same) {
            self.asks.pop_back();
        }
        if let Ask::MoveTo { .. } = ask {
            self.asks.retain(|old| !matches!(old, Ask::MoveTo { .. }));
        }
        self.asks.push_back(ask);
    }
}

async fn work(shared: Arc<Shared>) {
    loop {
        let ask = {
            let mut line = lock(&shared.others.line);
            let next = line.asks.pop_front();
            line.busy = next.is_some();
            next
        };
        let Some(ask) = ask else { break };
        if let Ask::MoveTo { id } = &ask {
            let mut now = id.clone();
            let (done, sorry) = match bring_in(&shared, id).await {
                Some(Ok(id)) => {
                    now = id;
                    (move_to(&shared, &now).await, "Couldn’t move the music")
                }
                Some(Err(e)) => (Err(e), "Couldn’t connect to the device"),
                None => (Ok(()), ""),
            };
            let last = {
                // Another one may have been picked meanwhile.
                let mut known = lock(&shared.others.known);
                let last = known.told.moving.as_ref() == Some(&now);
                if last {
                    known.told.moving = None;
                }
                last
            };
            show(&shared);
            if let Err(e) = done {
                log::error!("moving the music: {e}");
                if last && e.is::<nearby::Gone>() {
                    // It left the list, so there is nothing to try again.
                    tell(Tell::Notice { why: "Couldn’t find that device", fix: "Search again", of: None });
                } else if last {
                    tell(Tell::Notice { why: sorry, fix: "Try again", of: Some(ask) });
                }
            }
        } else if !elsewhere(&shared) {
            // It came back while this waited.
            requests::answer_here(&shared, ask);
        } else if let Err(e) = there(&shared, &ask).await {
            log::error!("another device: {e}");
            refused(&shared, ask);
        }
    }
    mirror(&shared);
}

/// The song that was picked doesn't play. The queue is to be told after this, as `queue::refused` says.
fn not_played(shared: &Shared) {
    tell(Tell::NotPlayed {});
    tell(Tell::Player { player: lock(&shared.player).clone() });
}

/// The other device didn't do `ask`, so all is as it was.
fn refused(shared: &Shared, ask: Ask) {
    if let Ask::SkipTo { .. } = ask {
        not_played(shared);
        show_queue_again(shared);
    }
    match ask {
        Ask::Play { .. } => shared.change(|p| p.error = "Couldn’t play that. Try again.".into()),
        Ask::Queue { .. } => tell(Tell::Notice { why: "Couldn’t add the song", fix: "Try again", of: Some(ask) }),
        _ => tell(Tell::Notice { why: "Couldn’t reach the device", fix: "Try again", of: None }),
    }
    // The window showed it as done already.
    tell(Tell::Player { player: lock(&shared.player).clone() });
}

/// Has the device that plays do `ask`.
async fn there(shared: &Shared, ask: &Ask) -> Result<(), Fail> {
    let Some(away) = lock(&shared.others.known).away.clone() else { return Ok(()) };
    let say = async |command: Value| tell_device(shared, &away.id, command).await;
    let set = |what: &str, on: bool| json!({ "endpoint": what, "value": on });
    let seek = |ms: u32| json!({ "endpoint": "seek_to", "value": ms, "position": ms });
    match ask {
        Ask::Play { .. } => {
            let Some((plan, _)) = requests::plan(shared, ask) else { return Ok(()) };
            say(playback::command(&plan, &username(shared).await?)).await
        }
        Ask::Resume => say(json!({ "endpoint": "resume" })).await,
        Ask::Pause => say(json!({ "endpoint": "pause" })).await,
        Ask::Next => say(json!({ "endpoint": "skip_next" })).await,
        Ask::Previous if away.first => say(seek(0)).await,
        Ask::Previous => say(json!({ "endpoint": "skip_prev" })).await,
        Ask::Seek { ms } => say(seek(*ms)).await,
        Ask::Volume { percent } => call(shared, "PUT", "connect/volume", &away.id, json!({ "volume": (*percent).min(100) * 65_535 / 100 })).await,
        Ask::Shuffle { on } => say(set("set_shuffling_context", *on)).await,
        Ask::Repeat { mode } => {
            let (list, song) = (mode == "context", mode == "track");
            if away.sets_options {
                return say(json!({ "endpoint": "set_options", "repeating_context": list, "repeating_track": song })).await;
            }
            say(set("set_repeating_track", song)).await?;
            say(set("set_repeating_context", list)).await
        }
        Ask::Queue { uri } => say(queued(uri)).await,
        Ask::QueueAll { uris, asked } => {
            let mut made = 0;
            for uri in uris {
                if let Err(e) = say(queued(uri)).await {
                    log::error!("queueing many on another device: {e}");
                    break;
                }
                made += 1;
            }
            tell(Tell::Many { asked: *asked, made, left: uris.len() - made, offline: false });
            Ok(())
        }
        Ask::SkipTo { n } => {
            // By what the window shows, as the device may have gone on since.
            let shown = lock(&shared.others.known).shown.as_ref().and_then(|s| s.get((*n as usize).checked_sub(1)?).cloned()).ok_or("no such song")?;
            let track = away.queue.next.iter().find(|t| t.uid == shown.uid && t.uri == shown.song.uri && is_song(t)).ok_or("that song is over")?;
            say(json!({ "endpoint": "skip_next", "track": as_spotify_has_it(track) })).await
        }
        // These say themselves how it went.
        Ask::RemoveFromQueue { .. }
        | Ask::RemoveAllFromQueue { .. }
        | Ask::MoveInQueue { .. }
        | Ask::PutBack { .. }
        | Ask::PutAllBack { .. }
        | Ask::PlayFromQueue { .. } => {
            their_queue::answer(shared, ask).await;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn queued(uri: &str) -> Value {
    json!({ "endpoint": "add_to_queue", "track": { "uri": uri, "metadata": { "is_queued": "true" }, "provider": "queue" } })
}

async fn username(shared: &Shared) -> Result<String, Fail> {
    #[cfg(test)]
    if has_stand_in(shared) {
        return Ok("me".into());
    }
    Ok(shared.session_soon().await.ok_or("no connection to Spotify")?.username())
}

/// Gives a device a command, in the words Spotify's own apps use with one another.
async fn tell_device(shared: &Shared, to: &str, mut command: Value) -> Result<(), Fail> {
    command["logging_params"] = json!({ "command_id": random_name()?, "page_instance_ids": [], "interaction_ids": [] });
    call(shared, "POST", "player/command", to, json!({ "command": command })).await
}

pub fn random_name() -> Result<String, Fail> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "no random numbers")?;
    Ok(hex(&bytes))
}

/// Asks Spotify for `what` of the device `to`.
async fn call(shared: &Shared, method: &str, what: &str, to: &str, body: Value) -> Result<(), Fail> {
    #[cfg(test)]
    if let Some(answer) = lock(&shared.others.stand_in).as_ref() {
        return if answer(what, to, &body) { Ok(()) } else { Err("refused".into()) };
    }
    let session = shared.session_soon().await.ok_or("no connection to Spotify")?;
    ask_spotify(&session, method, what, to, &body).await
}

async fn ask_spotify(session: &Session, method: &str, what: &str, to: &str, body: &Value) -> Result<(), Fail> {
    let path = format!("/connect-state/v1/{what}/from/{}/to/{to}", session.device_id());
    let (method, body) = (method.parse()?, body.to_string());
    let asked = session.spclient().request(&method, &path, None, Some(body.as_bytes()));
    // The words of an error could hold the address, and with it the device.
    in_time(asked).await.map(drop).map_err(|e| format!("Spotify refused {what}: {:?}", e.kind).into())
}

/// Playing or paused.
fn moves_as_it_is() -> Value {
    json!({ "transfer_options": { "restore_paused": "restore" } })
}

/// Has a device of the home network come into the account first. Answers what `near` is called there, or nothing when another
/// one was picked before that: then it is given up where it stands.
async fn bring_in(shared: &Arc<Shared>, near: &str) -> Option<Result<String, Fail>> {
    if !nearby::is_near(near) {
        return Some(Ok(near.to_string()));
    }
    let joined = async {
        let before: Vec<String> = lock(&shared.others.known).told.list.iter().map(|o| o.id.clone()).collect();
        let id = nearby::join(shared, near).await?;
        log::info!("a device of the network took its login");
        if until_in(shared, JOINS_IN, |k| k.told.list.iter().any(|o| o.id == id)).await.is_err() {
            let new = lock(&shared.others.known).told.list.iter().filter(|o| !before.contains(&o.id)).count();
            return Err(format!("it took its login, but Spotify doesn't list it under the id it should have. Other devices that came meanwhile: {new}").into());
        }
        // From now on it is this one the music is on its way to.
        let mut known = lock(&shared.others.known);
        if known.told.moving.as_deref() == Some(near) {
            known.told.moving = Some(id.clone());
        }
        drop(known);
        show(shared);
        Ok(id)
    };
    let mut news = shared.others.news.subscribe();
    tokio::select! {
        biased;
        _ = news.wait_for(|_| lock(&shared.others.known).told.moving.as_deref() != Some(near)) => None,
        done = joined => Some(done),
    }
}

/// Moves the music to the device `id`, or to this computer when that is empty. It is there once Spotify says so.
async fn move_to(shared: &Arc<Shared>, id: &str) -> Result<(), Fail> {
    let ours = id.is_empty();
    until(shared, |k| k.live).await.map_err(|()| "Spotify can't be heard")?;
    // No song is started and no queue changed meanwhile, or that would take the music back.
    let _starting = shared.starting.lock().await;
    let _queue = shared.requeueing.lock().await;
    if !ours {
        if lock(&shared.others.known).at == id {
            return Ok(());
        }
        return go(shared, id).await;
    }
    if lock(&shared.others.known).away.is_none() && lock(&shared.line).is_some() {
        return Ok(());
    }
    shared.asleep.send_replace(false);
    if !playback::sound_ready(shared).await {
        return Err("the player isn't ready".into());
    }
    let our_id = sound::device_id().ok_or("the player has no name yet")?;
    // Right after it signed in, Spotify may not know it yet.
    until(shared, |k| k.ours_there).await.map_err(|()| "Spotify doesn't know our player")?;
    let context = lock(&shared.others.known).away.as_ref().map(|a| a.context.clone());
    // What it did before it slept is not what it does next.
    let nap = lock(&shared.nap).take();
    playback::hold_volume(shared);
    let done = go(shared, &our_id).await;
    if done.is_err() {
        *lock(&shared.nap) = nap;
    } else {
        lock(&shared.queue).came_over();
        *lock(&shared.last_play) = context.filter(|c| !c.is_empty()).map(|c| json!({ "context_uri": c }));
    }
    done
}

/// Asks once, as asking twice could move it twice.
async fn go(shared: &Shared, to: &str) -> Result<(), Fail> {
    call(shared, "POST", "connect/transfer", to, moves_as_it_is()).await?;
    until(shared, |k| k.at == to).await.map_err(|()| "Spotify took the request and the music stayed".into())
}

/// Waits until what is known is as `is` wants it.
async fn until(shared: &Shared, is: impl Fn(&Known) -> bool) -> Result<(), ()> {
    until_in(shared, MOVES_IN, is).await
}

async fn until_in(shared: &Shared, long: Duration, is: impl Fn(&Known) -> bool) -> Result<(), ()> {
    let mut news = shared.others.news.subscribe();
    let wait = news.wait_for(|_| is(&lock(&shared.others.known)));
    match tokio::time::timeout(long, wait).await {
        Ok(Ok(_)) => Ok(()),
        _ => Err(()),
    }
}

/// Tells the window what is known of the devices, if that is new.
pub fn show(shared: &Shared) {
    static LAST: Mutex<Option<protocol::Others>> = Mutex::new(None);
    let mut now = lock(&shared.others.known).told.clone();
    now.near = nearby::told(shared, &now.list, &sound::device_id().unwrap_or_default());
    let mut last = lock(&LAST);
    if last.as_ref() != Some(&now) {
        *last = Some(now.clone());
        tell(Tell::Others(now));
    }
}

/// Has the window show the device that plays, or our own player again. While something is asked of the device it waits, as
/// until then that still tells of how it was.
fn mirror(shared: &Shared) {
    if lock(&shared.others.line).busy {
        return;
    }
    let (away, own) = {
        let mut known = lock(&shared.others.known);
        let away = known.away.clone();
        let was = std::mem::replace(&mut known.mirrors, away.is_some());
        if away.is_none() && !was {
            return;
        }
        if away.is_none() {
            known.shown = None;
        }
        let own = if away.is_none() { known.own.take() } else { None };
        (away, own)
    };
    if let Some(mut away) = away {
        details(shared, &mut away.player.track);
        shared.change(|p| *p = away.player);
        return show_queue(shared);
    }
    let nap = lock(&shared.nap).as_ref().map(|n| (n.track.clone(), n.position_ms, n.shuffle, n.repeat.clone()));
    shared.change(|p| {
        if let Some((track, position_ms, shuffle, repeat)) = nap {
            *p = Player { status: Status::Paused, track, position_ms, at_ms: now_ms(), shuffle, repeat, ..Default::default() };
        } else if let Some(own) = own {
            *p = own;
        } else if p.status != Status::Idle {
            p.status = Status::Paused;
        }
        p.volume = saved_volume();
    });
    if let Some(line) = lock(&shared.line).clone() {
        line.queue();
    }
}

/// Fills in what is known of a song beyond what Spotify says of it by itself.
fn details(shared: &Shared, song: &mut Song) {
    if let Some(known) = lock(&shared.songs).get(&song.uri) {
        *song = known.song();
    }
}

/// The same as `show_queue`, also when nothing about it is new.
pub fn show_queue_again(shared: &Shared) {
    lock(&shared.others.known).shown = None;
    show_queue(shared);
}

/// Tells the window what is coming up on the device that plays. A song is left out until its name is known.
fn show_queue(shared: &Shared) {
    let songs = {
        let known = lock(&shared.others.known);
        let Some(away) = known.away.as_ref() else { return };
        let mut songs = away.next.clone();
        songs.iter_mut().for_each(|q| details(shared, &mut q.song));
        songs.retain(|q| !q.song.title.is_empty());
        if known.shown.as_ref() == Some(&songs) {
            return;
        }
        songs
    };
    lock(&shared.others.known).shown = Some(songs.clone());
    queue::show(shared, songs);
}

/// Has Spotify listened to, unless it is.
fn listen(shared: &Arc<Shared>) {
    let start = !std::mem::replace(&mut lock(&shared.others.known).listening, true);
    if start {
        shared.spawn_lasting(stay(shared.clone()));
    }
    shared.others.news.send_modify(|n| *n += 1);
}

/// Listens to Spotify for as long as that is needed.
async fn stay(shared: Arc<Shared>) {
    let mut misses = 0;
    loop {
        {
            let mut known = lock(&shared.others.known);
            if !known.needed() {
                known.listening = false;
                return;
            }
        }
        let ended = match shared.session_soon().await {
            Some(session) => hear(&shared, &session).await,
            None => Err("no connection to Spotify".into()),
        };
        let was_live = std::mem::replace(&mut lock(&shared.others.known).live, false);
        let Err(e) = ended else { continue };
        log::warn!("the other devices: {e}");
        misses = if was_live { 1 } else { misses + 1 };
        {
            let mut known = lock(&shared.others.known);
            if known.told.looking == Looking::Now {
                known.told.looking = Looking::Failed;
            }
        }
        show(&shared);
        tokio::time::sleep(Duration::from_secs((misses * 2).min(30))).await;
    }
}

/// Listens until nobody needs it any more, or the line breaks.
async fn hear(shared: &Arc<Shared>, session: &Session) -> Result<(), Fail> {
    let (mut heard, mut talk) = crate::net::dealer(session).await?;
    let (mut look, mut ping) = (tokio::time::interval(LOOK), tokio::time::interval_at(Instant::now() + PING, PING));
    let (mut unneeded, mut answered) = (0, true);
    loop {
        tokio::select! {
            _ = look.tick() => {
                unneeded = if lock(&shared.others.known).needed() { 0 } else { unneeded + 1 };
                if unneeded > LINGERS {
                    let _ = tokio::time::timeout(Duration::from_secs(2), talk.close()).await;
                    return Ok(());
                }
            }
            _ = ping.tick() => {
                if !std::mem::replace(&mut answered, false) {
                    return Err("Spotify went quiet".into());
                }
                talk.ping().await.map_err(|_| "the line broke")?;
            }
            said = heard.next() => {
                answered = true;
                match said.ok_or("Spotify closed the line")?.map_err(|_| "the line broke")? {
                    Frame::Text(text) => if let Some(cluster) = understand(session, &text).await? {
                        take_in(shared, &cluster);
                    },
                    Frame::Ping(body) => talk.pong(&body).await.map_err(|_| "the line broke")?,
                    Frame::Other => {}
                }
            }
        }
    }
}

/// What one message says of the devices. The first one of a line has the name of that line, with which Spotify is asked to
/// tell of them.
async fn understand(session: &Session, text: &str) -> Result<Option<Cluster>, Fail> {
    let Ok(said) = serde_json::from_str::<Said>(text) else { return Ok(None) };
    if said.uri.starts_with("hm://pusher/v1/connections/") {
        let line = said.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("spotify-connection-id")).map(|(_, id)| id).ok_or("the line has no name")?;
        return Ok(Some(join(session, line).await?));
    }
    if !said.uri.starts_with("hm://connect-state/v1/cluster") {
        return Ok(None);
    }
    Ok(cluster_in(&said).unwrap_or_else(|| {
        log::warn!("news of the devices couldn't be read");
        None
    }))
}

/// Joins the devices as one that only looks, the way Spotify's web page does before it can play. The others don't show it.
async fn join(session: &Session, line: &str) -> Result<Cluster, Fail> {
    let path = format!("/connect-state/v1/devices/hobs_{}", session.device_id().chars().take(35).collect::<String>());
    let capabilities = Capabilities { can_be_player: false, hidden: true, needs_full_player_state: true, ..Default::default() };
    let info = DeviceInfo { capabilities: MessageField::some(capabilities), ..Default::default() };
    let request = PutStateRequest {
        member_type: MemberType::CONNECT_STATE.into(),
        device: MessageField::some(librespot_protocol::connect::Device { device_info: MessageField::some(info), ..Default::default() }),
        ..Default::default()
    };
    let headers = http::HeaderMap::from_iter([
        (http::HeaderName::from_static("x-spotify-connection-id"), line.parse()?),
        (http::header::CONTENT_TYPE, http::HeaderValue::from_static("application/x-protobuf")),
    ]);
    // Not by librespot's own way for such messages, which takes a description of every one of them into the program: half a megabyte.
    let body = request.write_to_bytes()?;
    let asked = session.spclient().request(&http::Method::PUT, &path, Some(headers), Some(&body));
    let reply = in_time(asked).await.map_err(|e| format!("Spotify wouldn't tell of the devices: {:?}", e.kind))?;
    Cluster::parse_from_bytes(&reply).map_err(|_| "the devices couldn't be read".into())
}

/// The devices in a piece of news, which comes packed as this program asked. The outer nothing is one that can't be read.
fn cluster_in(said: &Said) -> Option<Option<Cluster>> {
    Some(ClusterUpdate::parse_from_bytes(&said.payload()?).ok()?.cluster.into_option())
}

/// Notes what Spotify says of the devices, and has the window show it.
pub fn take_in(shared: &Arc<Shared>, cluster: &Cluster) {
    let ours = sound::device_id().unwrap_or_default();
    let (list, away) = read(cluster, &ours, now_ms());
    let ask_about = {
        let mut known = lock(&shared.others.known);
        known.told = protocol::Others {
            looking: Looking::Done,
            on: away.as_ref().map(|a| a.id.clone()).unwrap_or_default(),
            cannot: away.as_ref().map(|a| a.cannot.clone()).unwrap_or_default(),
            moving: known.told.moving.take(),
            list,
            near: Default::default(),
        };
        known.live = true;
        known.at = cluster.active_device_id.clone();
        known.ours_there = !ours.is_empty() && cluster.device.contains_key(&ours);
        let songs: Vec<String> = away
            .iter()
            .flat_map(|a| std::iter::once(a.player.track.uri.clone()).chain(a.next.iter().map(|q| q.song.uri.clone())))
            .filter(|uri| !uri.is_empty())
            .collect();
        known.away = away;
        let new = !songs.is_empty() && songs != known.asked_about;
        if new {
            known.asked_about = songs.clone();
        }
        new.then_some(songs)
    };
    shared.others.news.send_modify(|n| *n += 1);
    show(shared);
    mirror(shared);
    if let Some(songs) = ask_about {
        let owner = shared;
        let shared = shared.clone();
        owner.spawn(async move { name_songs(&shared, songs).await });
    }
}

/// Finds out what the songs of another device are called and who made them. Those that are known aren't asked about.
async fn name_songs(shared: &Shared, songs: Vec<String>) {
    let missing = songs.iter().any(|uri| lock(&shared.songs).get(uri).is_none());
    if !missing {
        return;
    }
    let Some(session) = shared.session_soon().await else { return };
    match sync::known_songs(shared, &session, &songs).await {
        Ok(_) => mirror(shared),
        Err(_) => log::warn!("the songs of another device couldn't be looked up"),
    }
}

/// The devices of `cluster` besides ours, by their names, and the music when one of them has it.
fn read(cluster: &Cluster, ours: &str, now: u64) -> (Vec<Other>, Option<Away>) {
    let mut list: Vec<Other> = cluster
        .device
        .iter()
        .filter(|(id, _)| *id != ours && !id.starts_with("hobs_"))
        .filter(|(_, d)| !d.capabilities.hidden && d.capabilities.can_be_player)
        .map(|(id, d)| other(id, d))
        .collect();
    let away = Some(&cluster.active_device_id).filter(|id| !id.is_empty() && *id != ours).map(|id| {
        // One that keeps itself out of the list still has the music.
        if !list.iter().any(|o| o.id == *id) {
            list.push(
                cluster
                    .device
                    .get(id)
                    .map_or_else(|| Other { id: id.clone(), name: "Another device".into(), kind: "speaker", why: "", cast: false }, |d| other(id, d)),
            );
        }
        music(id, cluster.device.get(id), cluster.player_state.get_or_default(), cluster.server_timestamp_ms, now)
    });
    list.sort_by_cached_key(|o| (o.name.to_lowercase(), o.id.clone()));
    (list, away)
}

fn other(id: &str, d: &DeviceInfo) -> Other {
    let kind = match d.device_type.enum_value_or_default() {
        DeviceType::COMPUTER | DeviceType::CHROMEBOOK => "computer",
        DeviceType::SMARTPHONE => "phone",
        DeviceType::TABLET => "tablet",
        DeviceType::TV | DeviceType::STB | DeviceType::CAST_VIDEO => "tv",
        DeviceType::GAME_CONSOLE => "console",
        DeviceType::AUTOMOBILE | DeviceType::CAR_THING => "car",
        DeviceType::SMARTWATCH => "watch",
        _ => "speaker",
    };
    let name = d.name.trim();
    let why = if d.is_offline {
        "offline"
    } else if !d.capabilities.is_controllable
        || d.capabilities.connect_disabled
        || !d.disallow_playback_reasons.is_empty()
        || !d.disallow_transfer_reasons.is_empty()
    {
        "closed"
    } else {
        ""
    };
    Other {
        id: id.into(),
        name: if name.is_empty() { "Unnamed device".into() } else { name.into() },
        kind,
        why,
        cast: matches!(d.device_type.enum_value_or_default(), DeviceType::CAST_AUDIO | DeviceType::CAST_VIDEO),
    }
}

fn music(id: &str, device: Option<&DeviceInfo>, state: &PlayerState, server_now: i64, now: u64) -> Away {
    let (options, limits) = (state.options.get_or_default(), state.restrictions.get_or_default());
    let status = match (state.is_playing && !state.is_paused, state.is_buffering) {
        (true, true) => Status::Loading,
        (true, false) => Status::Playing,
        (false, _) if state.track.uri.is_empty() => Status::Idle,
        (false, _) => Status::Paused,
    };
    // Counted on Spotify's clock, as this computer's may be off.
    let since = if server_now > 0 && state.timestamp > 0 { u64::try_from(server_now - state.timestamp).unwrap_or(0) } else { 0 };
    let capabilities = device.map_or(Capabilities::default_instance(), |d| d.capabilities.get_or_default());
    let mut cannot = Vec::new();
    let mut unless = |able: bool, what: &'static str| {
        if !able {
            cannot.push(what)
        }
    };
    let open = device.is_none_or(|_| capabilities.is_controllable) && limits.disallow_remote_control_reasons.is_empty();
    let (first, seeks) = (!limits.disallow_skipping_prev_reasons.is_empty(), open && limits.disallow_seeking_reasons.is_empty());
    unless(open, "play");
    unless(seeks, "seek");
    unless(open && limits.disallow_skipping_next_reasons.is_empty(), "next");
    unless(open && (!first || seeks), "previous");
    unless(open && limits.disallow_toggling_shuffle_reasons.is_empty(), "shuffle");
    unless(open && limits.disallow_toggling_repeat_context_reasons.is_empty() && limits.disallow_toggling_repeat_track_reasons.is_empty(), "repeat");
    unless(open && limits.disallow_add_to_queue_reasons.is_empty(), "queue");
    // What is said of a list's own songs is of the list, and isn't meant for the queue.
    let sets = open && limits.disallow_set_queue_reasons.is_empty();
    unless(sets && limits.disallow_removing_from_next_tracks_reasons.is_empty(), "unqueue");
    unless(sets && limits.disallow_reordering_in_next_tracks_reasons.is_empty(), "reorder");
    unless(open && !capabilities.disable_volume, "volume");
    let mut track = song(&state.track);
    if track.ms == 0 {
        track.ms = u32::try_from(state.duration).unwrap_or(0);
    }
    Away {
        id: id.into(),
        player: Player {
            status,
            track,
            position_ms: u32::try_from(state.position_as_of_timestamp).unwrap_or(0),
            at_ms: now.saturating_sub(since),
            volume: device.map_or(0, |d| (d.volume.min(65_535) * 100 + 32_767) / 65_535),
            shuffle: options.shuffling_context,
            context: sound::page_of(&state.context_uri),
            repeat: if options.repeating_track {
                "track"
            } else if options.repeating_context {
                "context"
            } else {
                "off"
            }
            .into(),
            error: String::new(),
        },
        next: state
            .next_tracks
            .iter()
            .filter(|t| is_song(t))
            .take(SHOWN)
            .map(|t| Queued { song: song(t), from: t.provider.clone(), uid: t.uid.clone() })
            .collect(),
        queue: their_queue::Theirs::read(state),
        context: Some(&state.context_uri).filter(|uri| uri.starts_with("spotify:") && !uri.starts_with("spotify:internal:")).cloned().unwrap_or_default(),
        cannot,
        first,
        sets_options: capabilities.supports_set_options_command,
    }
}

/// Between two rounds of a list there is a mark that isn't a song.
fn is_song(t: &ProvidedTrack) -> bool {
    (t.uri.starts_with("spotify:track:") || t.uri.starts_with("spotify:episode:")) && t.metadata.get("hidden").is_none_or(|h| h != "true")
}

fn as_spotify_has_it(t: &ProvidedTrack) -> Value {
    json!({ "uri": t.uri, "uid": t.uid, "provider": t.provider, "metadata": t.metadata })
}

fn song(t: &ProvidedTrack) -> Song {
    let said = |name: &str| t.metadata.get(name).cloned().unwrap_or_default();
    let or = |one: &str, other: String| if one.is_empty() { other } else { one.to_string() };
    Song {
        uri: t.uri.clone(),
        title: said("title"),
        artist: said("artist_name"),
        artist_uri: or(&t.artist_uri, said("artist_uri")),
        album: said("album_title"),
        album_uri: or(&t.album_uri, said("album_uri")),
        cover: image_url(&said("image_url")),
        ms: said("duration").parse().unwrap_or(0),
        explicit: None,
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use base64::Engine as _;

    const OURS: &str = "ours";

    fn device(name: &str, kind: DeviceType) -> DeviceInfo {
        let capabilities = Capabilities { can_be_player: true, is_controllable: true, supports_set_options_command: true, ..Default::default() };
        DeviceInfo {
            name: name.into(),
            device_type: kind.into(),
            volume: 32_768,
            can_play: true,
            capabilities: MessageField::some(capabilities),
            ..Default::default()
        }
    }

    fn track(name: &str, from: &str) -> ProvidedTrack {
        let metadata = [("title", name), ("artist_name", "Ann"), ("duration", "200000")].map(|(k, v)| (k.to_string(), v.to_string()));
        ProvidedTrack { uri: format!("spotify:track:{name}"), uid: format!("u-{name}"), provider: from.into(), metadata: metadata.into(), ..Default::default() }
    }

    /// Our player, a phone and a speaker, of which `active` has the music.
    pub fn cluster(active: &str) -> Cluster {
        let mut state = PlayerState {
            is_playing: true,
            timestamp: 1_000,
            position_as_of_timestamp: 42_000,
            duration: 200_000,
            context_uri: "spotify:playlist:p".into(),
            track: MessageField::some(track("now", "context")),
            ..Default::default()
        };
        state.next_tracks =
            vec![track("a", "queue"), track("b", "context"), ProvidedTrack { uri: "spotify:delimiter".into(), ..Default::default() }, track("c", "autoplay")];
        state.options.mut_or_insert_default().shuffling_context = true;
        let mut all = Cluster { active_device_id: active.into(), server_timestamp_ms: 3_000, player_state: MessageField::some(state), ..Default::default() };
        all.device.insert(OURS.into(), device("Sanguine", DeviceType::SPEAKER));
        all.device.insert("p".into(), device("phone", DeviceType::SMARTPHONE));
        all.device.insert("k".into(), device("Kitchen", DeviceType::SPEAKER));
        all
    }

    #[test]
    fn the_list_has_the_others_by_name_and_says_which_cannot_be_used() {
        let mut all = cluster("p");
        let mut far = device("", DeviceType::TV);
        far.is_offline = true;
        all.device.insert("t".into(), far);
        let mut closed = device("Car", DeviceType::AUTOMOBILE);
        closed.capabilities.mut_or_insert_default().is_controllable = false;
        all.device.insert("c".into(), closed);
        let mut looks = device("Web", DeviceType::COMPUTER);
        looks.capabilities.mut_or_insert_default().hidden = true;
        all.device.insert("w".into(), looks.clone());
        looks.capabilities.mut_or_insert_default().hidden = false;
        all.device.insert("hobs_1".into(), looks);
        let (list, away) = read(&all, OURS, 10_000);
        assert_eq!(
            list.iter().map(|o| (o.name.as_str(), o.kind, o.why)).collect::<Vec<_>>(),
            [("Car", "car", "closed"), ("Kitchen", "speaker", ""), ("phone", "phone", ""), ("Unnamed device", "tv", "offline")]
        );
        assert_eq!(away.unwrap().id, "p");
        for active in ["", OURS] {
            assert!(read(&cluster(active), OURS, 0).1.is_none());
        }
        // One that isn't told of still has the music.
        let (list, away) = read(&cluster("gone"), OURS, 0);
        assert!(away.is_some() && list.iter().any(|o| o.id == "gone" && o.name == "Another device"));
    }

    #[test]
    fn what_another_device_plays_is_read_as_it_is() {
        let mut all = cluster("k");
        let away = read(&all, OURS, 10_000).1.unwrap();
        let p = &away.player;
        assert_eq!((p.status, p.track.title.as_str(), p.track.artist.as_str(), p.track.ms), (Status::Playing, "now", "Ann", 200_000));
        // It was there two seconds ago by Spotify's clock.
        assert_eq!((p.position_ms, p.at_ms, p.volume, p.shuffle, p.repeat.as_str()), (42_000, 8_000, 50, true, "off"));
        assert_eq!(
            away.next.iter().map(|q| (q.song.title.as_str(), q.from.as_str())).collect::<Vec<_>>(),
            [("a", "queue"), ("b", "context"), ("c", "autoplay")]
        );
        assert!(away.cannot.is_empty() && away.context == "spotify:playlist:p" && !away.first);
        let state = all.player_state.mut_or_insert_default();
        state.is_paused = true;
        state.options.mut_or_insert_default().repeating_track = true;
        let limits = state.restrictions.mut_or_insert_default();
        limits.disallow_skipping_prev_reasons = vec!["no_prev_track".into()];
        limits.disallow_toggling_shuffle_reasons = vec!["endless_context".into()];
        all.device.get_mut("k").unwrap().capabilities.mut_or_insert_default().disable_volume = true;
        let away = read(&all, OURS, 10_000).1.unwrap();
        assert_eq!((away.player.status, away.player.repeat.as_str(), away.first), (Status::Paused, "track", true));
        assert_eq!(away.cannot, ["shuffle", "volume"]);
        all.device.get_mut("k").unwrap().capabilities.mut_or_insert_default().is_controllable = false;
        assert_eq!(read(&all, OURS, 0).1.unwrap().cannot, ["play", "seek", "next", "previous", "shuffle", "repeat", "queue", "unqueue", "reorder", "volume"]);
        // A device may refuse another order alone, or any change. That a list's own songs stay in it is no word about the queue.
        let mut all = cluster("k");
        let limits = all.player_state.mut_or_insert_default().restrictions.mut_or_insert_default();
        limits.disallow_removing_from_context_tracks_reasons = vec!["not_supported".into()];
        assert!(read(&all, OURS, 0).1.unwrap().cannot.is_empty());
        let limits = all.player_state.mut_or_insert_default().restrictions.mut_or_insert_default();
        limits.disallow_reordering_in_next_tracks_reasons = vec!["no".into()];
        assert_eq!(read(&all, OURS, 0).1.unwrap().cannot, ["reorder"]);
        let limits = all.player_state.mut_or_insert_default().restrictions.mut_or_insert_default();
        limits.disallow_set_queue_reasons = vec!["no".into()];
        assert_eq!(read(&all, OURS, 0).1.unwrap().cannot, ["unqueue", "reorder"]);
    }

    #[test]
    fn news_is_read_zipped_or_not() {
        let update = ClusterUpdate { cluster: MessageField::some(cluster("p")), ..Default::default() };
        let bytes = update.write_to_bytes().unwrap();
        let mut zip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut zip, &bytes).unwrap();
        let text = |b: &[u8]| json!([base64::engine::general_purpose::STANDARD.encode(b)]);
        let said = |headers: Value, payloads: Value| {
            serde_json::from_value::<Said>(json!({ "uri": "hm://connect-state/v1/cluster", "headers": headers, "payloads": payloads })).unwrap()
        };
        let zipped = said(json!({ "Transfer-Encoding": "gzip" }), text(&zip.finish().unwrap()));
        for news in [zipped, said(json!({}), text(&bytes))] {
            assert_eq!(cluster_in(&news).unwrap().unwrap().active_device_id, "p");
        }
        assert!(cluster_in(&said(json!({}), json!(["!"]))).is_none() && cluster_in(&said(json!({}), json!([]))).is_none());
    }

    #[test]
    fn what_waits_is_only_as_much_as_counts() {
        let mut line = Line::default();
        for ask in [
            Ask::Volume { percent: 1 },
            Ask::Volume { percent: 2 },
            Ask::MoveTo { id: "p".into() },
            Ask::Next,
            Ask::Next,
            Ask::MoveTo { id: "k".into() },
            Ask::Volume { percent: 3 },
        ] {
            line.add(ask);
        }
        assert_eq!(line.asks, [Ask::Volume { percent: 2 }, Ask::Next, Ask::Next, Ask::MoveTo { id: "k".into() }, Ask::Volume { percent: 3 }]);
    }

    pub type Asked = Arc<Mutex<Vec<(String, String, Value)>>>;

    /// An engine with our player, to a stand-in for Spotify that agrees as long as `agrees`.
    pub struct Stage {
        pub shared: Arc<Shared>,
        asked: Asked,
        told: tokio::sync::mpsc::UnboundedReceiver<Value>,
        agrees: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Stage {
        pub fn set() -> Stage {
            // SAFETY: the tests run one at a time (`.cargo/config.toml`).
            unsafe { std::env::set_var("SANGUINE_REMOTE_DEVICE", OURS) };
            let shared = Arc::new(Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50));
            crate::open_work(&shared);
            // Nothing listens in a test: what Spotify says is given to `take_in`.
            lock(&shared.others.known).listening = true;
            let (line, told) = sound::Line::to_nobody();
            *lock(&shared.line) = Some(line);
            let (asked, agrees) = (Asked::default(), Arc::new(std::sync::atomic::AtomicBool::new(true)));
            let (notes, yes) = (asked.clone(), agrees.clone());
            *lock(&shared.others.stand_in) = Some(Box::new(move |what, to, body| {
                lock(&notes).push((what.into(), to.into(), body.clone()));
                yes.load(std::sync::atomic::Ordering::SeqCst)
            }));
            Stage { shared, asked, told, agrees }
        }

        pub fn ask(&self, ask: Ask) {
            requests::answer(&self.shared, ask);
        }

        /// Waits until all that was asked is over. Windows alone takes 2 seconds to say that nobody is at an address, and the
        /// engine gives a device 4 to answer.
        pub async fn done(&self) {
            let over = async {
                loop {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    if !lock(&self.shared.others.line).busy {
                        return;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(10), over).await.expect("it ends");
        }

        pub fn nothing_asked(&self) -> bool {
            lock(&self.asked).is_empty()
        }

        /// The same as they were sent, each with its device.
        pub fn bodies(&self) -> Vec<(String, Value)> {
            std::mem::take(&mut *lock(&self.asked)).into_iter().map(|(_, to, body)| (to, body)).collect()
        }

        pub fn refuses(&self) {
            self.agrees.store(false, std::sync::atomic::Ordering::SeqCst);
        }

        /// What Spotify was asked since, each as its device and words.
        pub fn asked(&self) -> Vec<String> {
            let all = std::mem::take(&mut *lock(&self.asked));
            all.iter()
                .map(|(what, to, body)| {
                    let command = &body["command"];
                    let words = if command.is_null() {
                        body.to_string()
                    } else {
                        format!("{} {}{}{}", command["endpoint"].as_str().unwrap(), command["value"], command["track"]["uid"], command["repeating_track"])
                            .replace("null", "")
                            .trim()
                            .to_string()
                    };
                    format!("{what} {to} {words}")
                })
                .collect()
        }

        /// The song the window shows, by `what`, and the volume.
        fn shows(&self, what: impl Fn(&Player) -> String) -> (String, u32) {
            let p = lock(&self.shared.player);
            (what(&p), p.volume)
        }

        /// Where the window is told the music is, and is going.
        pub fn on(&self) -> (String, Option<String>) {
            let known = lock(&self.shared.others.known);
            (known.told.on.clone(), known.told.moving.clone())
        }

        fn ours_told(&mut self) -> Vec<String> {
            std::iter::from_fn(|| self.told.try_recv().ok()).map(|c| c["command"].as_str().unwrap_or_default().to_string()).collect()
        }
    }

    impl Drop for Stage {
        fn drop(&mut self) {
            // SAFETY: as above.
            unsafe { std::env::remove_var("SANGUINE_REMOTE_DEVICE") };
        }
    }

    #[tokio::test]
    async fn a_player_that_sleeps_meanwhile_keeps_the_music_of_the_other_device_whole() {
        let s = Stage::set();
        let ours = vec![Queued { song: Song { uri: "ours".into(), ..Default::default() }, ..Default::default() }];
        *lock(&s.shared.last_play) = Some(json!({ "context_uri": "spotify:playlist:ours" }));
        assert_eq!(sound::nap_of(&s.shared, &ours).upcoming, ours);
        take_in(&s.shared, &cluster("k"));
        let nap = sound::nap_of(&s.shared, &ours);
        assert_eq!((nap.track.title.as_str(), nap.upcoming.iter().map(|q| q.song.title.as_str()).collect::<Vec<_>>()), ("now", vec!["a", "b", "c"]));
        assert_eq!(lock(&s.shared.last_play).clone().unwrap(), json!({ "context_uri": "spotify:playlist:p" }));
    }

    #[tokio::test]
    async fn liked_songs_on_another_device_are_the_windows_page() {
        let s = Stage::set();
        let mut all = cluster("k");
        all.player_state.mut_or_insert_default().context_uri = "spotify:playlist:liked".into();
        take_in(&s.shared, &all);
        assert_eq!(s.shows(|p| p.context.clone()).0, "spotify:playlist:liked");
        crate::liked::learn(&s.shared, "spotify:playlist:liked");
        assert_eq!(s.shows(|p| p.context.clone()).0, "liked");
        take_in(&s.shared, &all);
        assert_eq!(s.shows(|p| p.context.clone()).0, "liked");
    }

    #[tokio::test]
    async fn with_the_music_here_spotify_is_asked_nothing() {
        let mut s = Stage::set();
        for active in ["", OURS] {
            take_in(&s.shared, &cluster(active));
            for ask in [
                Ask::Resume,
                Ask::Pause,
                Ask::Next,
                Ask::Seek { ms: 5 },
                Ask::Volume { percent: 40 },
                Ask::Shuffle { on: true },
                Ask::Queue { uri: "u".into() },
            ] {
                s.ask(ask);
            }
            assert_eq!(s.ours_told(), ["play", "pause", "skip_next", "seek", "set_volume", "set_shuffle", "add_to_queue"]);
        }
        assert!(s.asked().is_empty() && !lock(&s.shared.others.line).busy);
    }

    #[tokio::test]
    async fn another_device_that_plays_is_shown_and_told_what_to_do() {
        let mut s = Stage::set();
        s.shared.change(|p| p.track.uri = "mine".into());
        take_in(&s.shared, &cluster("k"));
        assert_eq!(s.shows(|p| p.track.title.clone()), ("now".into(), 50));
        // Our own player still reports, which the window isn't to hear.
        assert!(keeps_own(&s.shared, &Player { track: Song { uri: "own".into(), ..Default::default() }, ..Default::default() }));
        for ask in [
            Ask::Pause,
            Ask::Resume,
            Ask::Next,
            Ask::Previous,
            Ask::Seek { ms: 9 },
            Ask::Volume { percent: 10 },
            Ask::Volume { percent: 100 },
            Ask::Shuffle { on: false },
            Ask::Repeat { mode: "track".into() },
            Ask::Queue { uri: "u".into() },
            Ask::SkipTo { n: 2 },
        ] {
            s.ask(ask);
        }
        s.done().await;
        assert_eq!(
            s.asked(),
            [
                "player/command k pause",
                "player/command k resume",
                "player/command k skip_next",
                "player/command k skip_prev",
                "player/command k seek_to 9",
                r#"connect/volume k {"volume":65535}"#,
                "player/command k set_shuffling_context false",
                "player/command k set_options true",
                "player/command k add_to_queue",
                r#"player/command k skip_next "u-b""#
            ]
        );
        s.ask(Ask::Play { context: "spotify:playlist:q".into(), uri: "spotify:track:z".into(), uris: Vec::new(), at: 0, copy: 0, found_by: String::new() });
        s.done().await;
        assert_eq!(s.asked(), ["player/command k play"]);
        assert!(s.ours_told().is_empty() && lock(&s.shared.last_play).is_none());
        // Once it is over there, the window has our player again, at our volume.
        take_in(&s.shared, &cluster(OURS));
        assert_eq!(s.shows(|p| p.track.uri.clone()), ("own".into(), saved_volume()));
        assert_eq!(s.ours_told(), ["get_queue"]);
    }

    #[tokio::test]
    async fn the_music_moves_there_and_back_by_transfer_alone() {
        let mut s = Stage::set();
        take_in(&s.shared, &cluster(OURS));
        s.ask(Ask::MoveTo { id: "p".into() });
        // What is asked on the way goes to the device it ends up on.
        s.ask(Ask::Next);
        assert_eq!(lock(&s.shared.others.known).told.moving.as_deref(), Some("p"));
        tokio::time::sleep(Duration::from_millis(30)).await;
        let moves = r#"{"transfer_options":{"restore_paused":"restore"}}"#;
        assert_eq!(s.asked(), [format!("connect/transfer p {moves}")]);
        take_in(&s.shared, &cluster("p"));
        s.done().await;
        assert_eq!(s.asked(), ["player/command p skip_next"]);
        assert_eq!(s.on(), ("p".into(), None));
        // Back, to a player that slept with another song.
        let nap = sound::Nap {
            track: Song { uri: "old".into(), ..Default::default() },
            position_ms: 1,
            shuffle: false,
            repeat: "off".into(),
            upcoming: Vec::new(),
            seek: None,
            skips: Vec::new(),
        };
        *lock(&s.shared.nap) = Some(nap);
        s.ask(Ask::MoveTo { id: String::new() });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(s.asked(), [format!("connect/transfer {OURS} {moves}")]);
        take_in(&s.shared, &cluster(OURS));
        s.done().await;
        assert!(!elsewhere(&s.shared) && lock(&s.shared.nap).is_none());
        // It goes on in the list that played there.
        assert_eq!(lock(&s.shared.last_play).clone().unwrap(), json!({ "context_uri": "spotify:playlist:p" }));
        assert!(!s.ours_told().iter().any(|c| c != "get_queue"));
    }

    #[tokio::test]
    async fn a_queue_that_comes_back_with_the_music_is_not_changed_by_what_was_asked_before() {
        let s = Stage::set();
        let song = |uri: &str| Queued { song: Song { uri: uri.into(), ..Default::default() }, from: "queue".into(), uid: uri.into() };
        *lock(&s.shared.nap) = Some(sound::Nap {
            track: song("old").song,
            position_ms: 1,
            shuffle: false,
            repeat: "off".into(),
            upcoming: ["x", "y", "z"].map(song).to_vec(),
            seek: None,
            skips: Vec::new(),
        });
        // The player slept, and starts again as it does for the music that comes.
        s.ask(Ask::MoveInQueue { n: 1, uri: "y".into(), uid: "y".into(), to: 0, asked: 1 });
        s.ask(Ask::RemoveFromQueue { n: 2, uri: "z".into(), uid: "z".into(), asked: 2 });
        take_in(&s.shared, &cluster("p"));
        lock(&s.shared.queue).restarted(true);
        s.ask(Ask::MoveTo { id: String::new() });
        tokio::time::sleep(Duration::from_millis(30)).await;
        take_in(&s.shared, &cluster(OURS));
        s.done().await;
        let mut queue = lock(&s.shared.queue);
        for _ in 0..2 {
            queue.listed(["x", "y", "z"].map(song).to_vec(), Vec::new(), "now", true);
            assert_eq!(queue.shown(true), ["x", "y", "z"].map(song));
        }
    }

    #[tokio::test]
    async fn a_refused_move_leaves_everything_as_it_was() {
        let s = Stage::set();
        take_in(&s.shared, &cluster("p"));
        *lock(&s.shared.nap) = Some(sound::Nap {
            track: Song { uri: "old".into(), ..Default::default() },
            position_ms: 1,
            shuffle: false,
            repeat: "off".into(),
            upcoming: Vec::new(),
            seek: None,
            skips: Vec::new(),
        });
        s.refuses();
        for id in ["k", ""] {
            s.ask(Ask::MoveTo { id: id.into() });
            s.done().await;
            // Asked once and not again by itself.
            assert_eq!(s.asked().len(), 1);
            assert_eq!(s.on(), ("p".into(), None));
        }
        assert!(lock(&s.shared.nap).is_some() && lock(&s.shared.last_play).is_none());
    }

    #[tokio::test]
    async fn spotify_is_listened_to_only_while_there_is_a_reason() {
        let s = Stage::set();
        let needed = || lock(&s.shared.others.known).needed();
        assert!(!needed());
        s.ask(Ask::WatchOthers { on: true });
        assert!(needed());
        s.ask(Ask::WatchOthers { on: false });
        // Our player at rest and playing is no reason. Another device that takes over is one, until the music is back.
        for (here, before, plays, reason) in [
            (false, false, false, false),
            (true, false, true, false),
            (false, true, false, true),
            (true, false, true, false),
            (false, false, true, true),
            (true, false, false, false),
        ] {
            heard_ours(&s.shared, here, before, plays);
            assert_eq!(needed(), reason, "{here} {before} {plays}");
        }
        take_in(&s.shared, &cluster("p"));
        assert!(needed());
        take_in(&s.shared, &cluster(""));
        assert!(!needed());
    }
}

/// Looks at the devices of a real account, for `scripts/check-devices`. It reads the login where it is and writes nothing,
/// and says no names, addresses or songs: only kinds, numbers and whether things are the same.
#[cfg(test)]
mod on_the_account {
    use super::*;

    struct Look {
        session: Session,
        socket: crate::net::Dealer,
        ours: String,
        last: Cluster,
    }

    impl Look {
        async fn begin() -> Result<Look, Fail> {
            let named = std::path::PathBuf::from(std::env::var_os("SANGUINE_CHECK_FOLDER").ok_or("name Sanguine's folder")?);
            let folder = if named.join("engine").is_dir() { named.join("engine") } else { named };
            let login = std::fs::read(folder.join("credentials.json")).map_err(|_| "there is no login in that folder")?;
            let login = serde_json::from_slice(&login).map_err(|_| "the login couldn't be read")?;
            let player = folder.parent().unwrap_or(&folder).join("soloist/data/.device_id");
            let ours = std::fs::read_to_string(player).unwrap_or_default().trim().to_string();
            // Under a name of its own, so that the Sanguine that is open keeps its connection. Without a cache nothing is saved.
            let session = Session::new(librespot_core::SessionConfig { device_id: format!("{:0>40}", random_name()?), ..Default::default() }, None);
            in_time(session.connect(login, false)).await.map_err(|e| format!("couldn't log in: {:?}", e.kind))?;
            let socket = crate::net::dealer(&session).await?;
            let mut look = Look { session, socket, ours, last: Cluster::default() };
            if !look.wait(20, |_| true).await? {
                return Err("Spotify said nothing of the devices".into());
            }
            Ok(look)
        }

        /// Hears Spotify until the devices are as `is` wants them. Answers whether they were in time.
        async fn wait(&mut self, seconds: u64, is: impl Fn(&Cluster) -> bool) -> Result<bool, Fail> {
            let end = Instant::now() + Duration::from_secs(seconds);
            while let Ok(said) = tokio::time::timeout_at(end, self.socket.0.next()).await {
                let Frame::Text(text) = said.ok_or("Spotify closed the line")?.map_err(|_| "the line broke")? else { continue };
                if let Some(cluster) = understand(&self.session, &text).await? {
                    self.last = cluster;
                    if is(&self.last) {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }

        /// This computer first, as number 0, then the others as the menu has them.
        fn list(&self) -> Vec<(String, &'static str, &'static str)> {
            let (others, _) = read(&self.last, &self.ours, now_ms());
            let ours = self.last.device.contains_key(&self.ours);
            std::iter::once((self.ours.clone(), "this computer", if ours { "" } else { "asleep or closed" }))
                .chain(others.into_iter().map(|o| (o.id, o.kind, o.why)))
                .collect()
        }

        /// Gives the device that has the music `next` as its queue. Answers whether it shows it then.
        async fn give(&mut self, next: &[ProvidedTrack], out: &[(String, String)]) -> Result<bool, Fail> {
            let (at, had) = (self.last.active_device_id.clone(), their_queue::Theirs::read(self.last.player_state.get_or_default()));
            let mut command = had.command(next);
            command["logging_params"] = json!({ "command_id": random_name()?, "page_instance_ids": [], "interaction_ids": [] });
            let began = Instant::now();
            ask_spotify(&self.session, "POST", "player/command", &at, &json!({ "command": command })).await?;
            let there = self
                .wait(10, |c| {
                    let now = &c.player_state.get_or_default().next_tracks;
                    c.active_device_id == at && *now != had.next && their_queue::took(now, next, out)
                })
                .await?;
            let now = self.last.player_state.get_or_default();
            println!(
                "it shows that: {there}, after {} ms; songs Spotify names now: {}, another revision: {}, still paused: {}, same song: {}",
                began.elapsed().as_millis(),
                now.next_tracks.len(),
                now.queue_revision != had.revision,
                now.is_paused,
                now.track.uri == had.playing.0
            );
            Ok(there)
        }

        /// Takes the last song that Spotify names out of the queue and puts it back.
        async fn queue(&mut self) -> Result<(), Fail> {
            let state = self.last.player_state.get_or_default().clone();
            let at = self.last.active_device_id.clone();
            if at.is_empty() || at == self.ours {
                return Err("no other device has the music".into());
            }
            if state.is_playing && !state.is_paused {
                return Err("something plays: pause it and try again. Nothing was changed".into());
            }
            let limits = state.restrictions.get_or_default();
            println!(
                "queued by hand: {}, marks between rounds: {}, hidden: {}, it forbids any change: {}, removing: {}, another order: {}",
                state.next_tracks.iter().filter(|t| t.provider == "queue").count(),
                state.next_tracks.iter().filter(|t| t.uri.starts_with("spotify:delimiter")).count(),
                state.next_tracks.iter().filter(|t| t.metadata.get("hidden").is_some_and(|h| h == "true")).count(),
                !limits.disallow_set_queue_reasons.is_empty(),
                !limits.disallow_removing_from_next_tracks_reasons.is_empty(),
                !limits.disallow_reordering_in_next_tracks_reasons.is_empty()
            );
            let Some(last) = state.next_tracks.iter().rposition(is_song).filter(|_| state.next_tracks.len() > 1) else {
                return Err("there are too few songs coming up".into());
            };
            let mut without = state.next_tracks.clone();
            let gone = without.remove(last);
            println!("removing the last of {}", state.next_tracks.len());
            let out = self.give(&without, &[(gone.uri.clone(), gone.uid.clone())]).await?;
            // What the device adds to the end by itself comes a moment later.
            self.wait(3, |_| false).await?;
            let now = &self.last.player_state.get_or_default().next_tracks;
            println!("it is out: {out}, the device added songs after it by itself: {}", now.len() > without.len());
            if self.last.active_device_id != at || self.last.player_state.get_or_default().track.uri != state.track.uri {
                return Err("the music was moved or another song was started meanwhile, so nothing more was sent. LOOK AT THE QUEUE".into());
            }
            if !out && *now == state.next_tracks {
                return Err("the device kept its queue as it was".into());
            }
            println!("putting it back");
            let back = self.give(&state.next_tracks, &[]).await?;
            self.wait(3, |_| false).await?;
            let now = &self.last.player_state.get_or_default().next_tracks;
            let names = |all: &[ProvidedTrack]| all.iter().map(|t| (t.uri.clone(), t.uid.clone())).collect::<Vec<_>>();
            println!("it is back: {back}, the same queue as at first: {}", names(now).starts_with(&names(&state.next_tracks)));
            if back { Ok(()) } else { Err("THE SONG IS NOT BACK. It was the last one that Spotify names".into()) }
        }

        fn print(&self) {
            for (n, (id, kind, why)) in self.list().iter().enumerate() {
                let has = if !id.is_empty() && *id == self.last.active_device_id { ", has the music" } else { "" };
                println!("{n}: {kind}{has}{}", if why.is_empty() { String::new() } else { format!(", {why}") });
            }
            let state = self.last.player_state.get_or_default();
            println!(
                "playing: {}, songs coming up that Spotify names: {}, names with them: {}, positions said: {}",
                state.is_playing && !state.is_paused,
                state.next_tracks.len(),
                state.next_tracks.iter().filter(|t| t.metadata.contains_key("title")).count(),
                state.position_as_of_timestamp > 0
            );
        }

        async fn go(&mut self, to: &str) -> Result<bool, Fail> {
            let before = self.last.player_state.get_or_default().clone();
            let began = Instant::now();
            ask_spotify(&self.session, "POST", "connect/transfer", to, &moves_as_it_is()).await?;
            let there = self.wait(15, |c| c.active_device_id == to).await?;
            println!("it is there: {there}, after {} ms", began.elapsed().as_millis());
            // The new device tells more of itself a moment later.
            self.wait(4, |_| false).await?;
            let now = self.last.player_state.get_or_default();
            let queued = |s: &PlayerState| s.next_tracks.iter().filter(|t| t.provider == "queue").map(|t| t.uri.clone()).collect::<Vec<_>>();
            let first = |s: &PlayerState| s.next_tracks.iter().filter(|t| is_song(t)).take(5).map(|t| t.uri.clone()).collect::<Vec<_>>();
            println!(
                "same song: {}, paused as before: {}, shuffle and repeat: {}, queued by hand: {}, next five: {}, place moved by {} ms",
                now.track.uri == before.track.uri,
                now.is_paused == before.is_paused,
                now.options == before.options,
                queued(now) == queued(&before),
                first(now) == first(&before),
                now.position_as_of_timestamp - before.position_as_of_timestamp
            );
            Ok(there)
        }
    }

    #[tokio::test]
    #[ignore = "it is for a real account"]
    async fn check() -> Result<(), String> {
        run().await.map_err(|e| e.to_string())
    }

    async fn run() -> Result<(), Fail> {
        let mut look = Look::begin().await?;
        look.print();
        if std::env::var_os("SANGUINE_CHECK_QUEUE").is_some() {
            return look.queue().await;
        }
        let Ok(number) = std::env::var("SANGUINE_CHECK_MOVE") else {
            println!("Nothing was changed.");
            return Ok(());
        };
        let list = look.list();
        let from = look.last.active_device_id.clone();
        if from.is_empty() {
            return Err("no device has the music, so there would be no way back: start a song, pause it, and try again".into());
        }
        let (to, _, why) = list.get(number.parse::<usize>().map_err(|_| "that isn't a number")?).ok_or("there is no such number")?.clone();
        if to == from || to.is_empty() || !why.is_empty() {
            return Err("the music can't go to that one, or is there already".into());
        }
        println!("moving it there");
        let there = look.go(&to).await?;
        if !there && look.last.active_device_id == from {
            return Err("it stayed where it was".into());
        }
        println!("moving it back");
        if look.go(&from).await? { Ok(()) } else { Err("IT IS NOT BACK. Press play on the device you want it on".into()) }
    }
}
