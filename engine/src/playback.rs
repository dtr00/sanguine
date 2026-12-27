//! Telling the player what to play: starting a list at a chosen song, carrying on after the player
//! was put to sleep, and queueing songs while it sleeps.

use std::collections::HashMap;
use std::time::Duration;

use librespot_core::Session;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::protocol::{self, Ask, Tell};
use crate::rules::Jump;
use crate::sync::known_songs;
use crate::{Shared, blocked, library, lock, now_ms, queue, saved_volume, sound, tell};

/// Notes what is about to be played, so carrying on later goes on from there. A sleeping player
/// then wakes with this song rather than the one it stopped in.
pub fn intend(shared: &Shared, plan: &Value, song: &str) {
    *lock(&shared.last_play) = Some(plan.clone());
    lock(&shared.queue).chosen();
    let known = lock(&shared.songs).get(song).map(|s| s.song());
    let track = known.unwrap_or_else(|| protocol::Song { uri: song.into(), ..Default::default() });
    if let Some(nap) = lock(&shared.nap).as_mut() {
        (nap.track, nap.position_ms, nap.seek) = (track.clone(), 0, None);
        nap.skips.clear();
        shared.change(|p| (p.track, p.position_ms, p.at_ms) = (track, 0, now_ms()));
    }
}

/// Plays `plan` for request `number`, waking the player if it slept.
pub async fn begin(shared: &Shared, session: &Session, number: u64, plan: Value) {
    let mut turn = shared.starting.lock().await;
    match wake(shared, number).await {
        Some(true) => {}
        Some(false) => return stopped(shared, number, "The sound isn’t ready yet. Try again in a moment."),
        None => return,
    }
    let song = song_of(&plan).to_string();
    let heard = make_sound_of(shared, session, number, &song, 0, &[plan], &mut turn).await;
    drop(turn);
    match heard {
        Ok(Some(nap)) => catch_up(shared, nap).await,
        Ok(None) => {}
        Err(Silent) => stopped(shared, number, why_silent(shared, &song, "Couldn’t play that. Try again.")),
    }
}

/// Wakes the player and has it carry on with the song it stopped in, at the same place.
pub async fn carry_on(shared: &Shared, number: u64) {
    let mut turn = shared.starting.lock().await;
    let Some(ready) = wake(shared, number).await else { return };
    let session = tokio::select! {
        session = shared.session_soon(), if ready => session,
        _ = shared.superseded(number), if ready => return,
        else => None,
    };
    let Some(session) = session else {
        return stopped(shared, number, "The sound didn’t start. Try again in a moment.");
    };
    // Read now, since the place in the song can still be changed while the player wakes.
    let sleeping = lock(&shared.nap).as_mut().map(|n| {
        n.seek = None;
        (n.track.uri.clone(), n.position_ms)
    });
    let Some((track, at)) = sleeping else {
        // The request before this one has it playing already.
        let wanted = shared.wanted.borrow();
        if let (Some(line), true) = (lock(&shared.line).clone(), wanted.number == number) {
            go_on(shared, &line);
            shared.change(|p| p.status = protocol::Status::Playing);
        }
        return;
    };
    let mut plans = vec![resume(lock(&shared.last_play).as_ref(), &track, at)];
    // The song may have come from the queue or a suggestion rather than from the list itself: then
    // it plays on its own.
    let alone = resume(None, &track, at);
    if plans[0] != alone {
        plans.push(alone);
    }
    let heard = make_sound_of(shared, &session, number, &track, at, &plans, &mut turn).await;
    drop(turn);
    match heard {
        Ok(Some(nap)) => catch_up(shared, nap).await,
        Ok(None) => {}
        Err(Silent) => stopped(shared, number, why_silent(shared, &track, "Couldn’t resume the music. Pick a song to play.")),
    }
}

/// Wakes the player if it sleeps and waits for it. Answers whether it is ready, or nothing when
/// something newer than request `number` was asked for.
async fn wake(shared: &Shared, number: u64) -> Option<bool> {
    if !shared.is_latest_play(number) {
        return None;
    }
    shared.asleep.send_replace(false);
    tokio::select! {
        ready = sound_ready(shared) => shared.is_latest_play(number).then_some(ready),
        _ = shared.superseded(number) => None,
    }
}

/// Says why there is no sound, unless something newer was asked for since.
pub fn stopped(shared: &Shared, number: u64, why: &str) {
    // Held through the change, so a newer request can't come in between.
    let wanted = shared.wanted.borrow();
    if wanted.number == number {
        if let Some(nap) = lock(&shared.nap).as_mut() {
            nap.skips.clear();
        }
        shared.change(|p| (p.status, p.error) = (protocol::Status::Paused, why.into()));
    }
}

/// Has a paused player go on, at the volume set here.
pub fn go_on(shared: &Shared, line: &sound::Line) {
    hold_volume(shared);
    line.command("play", json!({}));
}

/// When a player starts to play, Spotify puts it back at the volume it last had anywhere. For a moment, ours wins.
pub fn hold_volume(shared: &Shared) {
    *lock(&shared.hold_volume) = (saved_volume(), now_ms() + 6_000);
}

/// Goes to the `n`-th song coming up, as the window counts them. The player still has those that were removed.
pub fn skip_to(shared: &Shared, line: &sound::Line, n: u32) {
    if not_there_yet(shared, n) {
        return;
    }
    let mut queue = lock(&shared.queue);
    let way = queue.way_to(n);
    *lock(&shared.jump) = way.and_then(|(all, far)| Jump::to(all, far, now_ms()));
    let far = way.map_or(n, |(_, far)| far);
    // More may be asked for before the player lists what is left.
    queue.send(far as usize);
    line.skip(far);
}

/// Refuses to go to a song that was just put back, until the player has it: another would play in its place.
fn not_there_yet(shared: &Shared, n: u32) -> bool {
    let awaited = lock(&shared.queue).awaits(n);
    if awaited {
        queue::refused(shared);
    }
    awaited
}

/// Goes to the next song, past those that were removed and are still in the player.
pub fn next(shared: &Shared, line: &sound::Line) {
    if not_there_yet(shared, 1) {
        return;
    }
    let far = lock(&shared.queue).way_to(1).map_or(1, |(_, far)| far);
    if far > 1 {
        skip_to(shared, line, 1)
    } else {
        lock(&shared.queue).send(1);
        line.skip(1)
    }
}

struct Silent;

/// Has `plans` make sound, which begin with `song` at `at` ms. Its artist may have been unblocked just now. Answers what the player
/// was doing before it slept, if it did, for `catch_up`.
async fn make_sound_of(
    shared: &Shared,
    session: &Session,
    number: u64,
    song: &str,
    at: u32,
    plans: &[Value],
    songs: &mut Asked,
) -> Result<Option<sound::Nap>, Silent> {
    if sound::rehearsing() {
        let nap = lock(&shared.nap).take();
        log::info!("would play: {}", plans[0].to_string().chars().take(160).collect::<String>());
        if let Some(nap) = nap {
            log::info!("would give back: shuffle {}, repeat {}, {} queued", nap.shuffle, nap.repeat, by_hand(&nap.upcoming).len());
        }
        return Ok(None);
    }
    let freed = artist_of(shared, song).is_some_and(|artist| shared.blocked.just_freed(&artist));
    // The nap stays where newer requests reach it until the last stage is heard.
    for plans in stages(freed, song, at, plans) {
        match make_sound(shared, session, number, &plans, songs).await {
            Ok(true) => {}
            Ok(false) => return Ok(None),
            Err(Silent) => {
                // An earlier stage may be heard, and so may what played before: that goes on when the player passes over all that
                // it was asked for.
                if shared.is_latest_play(number)
                    && let Some(line) = lock(&shared.line).clone()
                {
                    line.command("pause", json!({}));
                }
                return Err(Silent);
            }
        }
    }
    Ok(settle(shared, number))
}

/// What is tried one after the other, each once the one before was heard. Until the player hears that the artist of `song` was
/// unblocked, it plays another song of the list in its place. On its own the song is silent until then, so that goes first.
fn stages(freed: bool, song: &str, at: u32, plans: &[Value]) -> Vec<Vec<Value>> {
    let alone = resume(None, song, at);
    let mut all = Vec::new();
    if freed {
        all.push(vec![alone.clone(), alone.clone()]);
    }
    if !freed || plans != [alone] {
        all.push(plans.to_vec());
    }
    all
}

/// Tries each plan until one is heard, and answers whether one was. Gives way, without counting as a failure, when something
/// newer is asked for.
async fn make_sound(shared: &Shared, session: &Session, number: u64, plans: &[Value], songs: &mut Asked) -> Result<bool, Silent> {
    for (i, plan) in plans.iter().enumerate() {
        hold_volume(shared);
        expect_sound(shared, number);
        let song = song_of(plan);
        songs.add(&lock(&shared.player).track.uri);
        songs.add(song);
        let older = songs.besides(song);
        let asked = now_ms();
        match start(shared, session, number, plan).await {
            Ok(true) => {}
            Ok(false) => return Ok(false),
            Err(e) => {
                log::error!("play: {e}");
                continue;
            }
        }
        if std::env::var_os("SANGUINE_REMOTE_DEVICE").is_some() {
            return Ok(false);
        }
        // Spotify takes the request whether or not the player can do it, so listen for sound.
        let until = Instant::now() + Duration::from_secs(if i + 1 < plans.len() { 6 } else { 10 });
        let heard = async || {
            tokio::select! {
                heard = playing_by(shared, number, asked, until, &older) => heard,
                () = found_blocked(shared, session, song) => false,
            }
        };
        while heard().await {
            if shared.is_latest_play(number) {
                songs.0 = vec![song.into()];
                return Ok(true);
            }
            settle(shared, number);
            pause_taken(shared).await;
            if Instant::now() >= until {
                break;
            }
        }
        if !shared.is_latest_play(number) {
            return Ok(false);
        }
        log::error!("play: the player took the request and stayed silent");
    }
    Err(Silent)
}

/// How long a song may take to be heard before it is looked up whether its artist was blocked elsewhere.
const HEARD_BY: Duration = Duration::from_millis(1_500);

/// Returns once `song` turns out to be by a blocked artist, for which the player stays silent. Otherwise never.
async fn found_blocked(shared: &Shared, session: &Session, song: &str) {
    if let Some(artist) = artist_of(shared, song).filter(|a| !shared.blocked.just_freed(a)) {
        tokio::time::sleep(HEARD_BY).await;
        if !shared.blocked.has(&artist)
            && let Err(e) = blocked::read(shared, session).await
        {
            log::warn!("who is blocked: {e}");
        }
        if shared.blocked.has(&artist) {
            return;
        }
    }
    std::future::pending().await
}

fn artist_of(shared: &Shared, song: &str) -> Option<String> {
    lock(&shared.songs).get(song).map(|s| s.song().artist_uri).filter(|a| !a.is_empty())
}

/// Why `song` stayed silent: its artist is blocked, or else `other`.
fn why_silent(shared: &Shared, song: &str, other: &'static str) -> &'static str {
    if artist_of(shared, song).is_some_and(|a| shared.blocked.has(&a)) { "This artist is blocked." } else { other }
}

/// The song a plan starts with.
fn song_of(plan: &Value) -> &str {
    let listed = plan["uris"].get(plan["index"].as_u64().unwrap_or(0) as usize);
    let named = plan["offset"]["uri"].as_str().or(plan["context_uri"].as_str());
    listed.and_then(|uri| uri.as_str()).or(named).unwrap_or_default()
}

/// Has the player count as silent until it reports again, so that a song started before request
/// `number` isn't taken for its own.
pub fn expect_sound(shared: &Shared, number: u64) {
    let wanted = shared.wanted.borrow();
    if wanted.number == number {
        shared.change(|p| {
            if p.status == protocol::Status::Playing {
                p.status = protocol::Status::Loading;
            }
        });
    }
}

/// Deals with a song that request `number` started and that can be heard. Answers the nap it ended,
/// for `catch_up`.
pub fn settle(shared: &Shared, number: u64) -> Option<sound::Nap> {
    // Held throughout, so a newer request can't come in between.
    let wanted = shared.wanted.borrow();
    if wanted.number == number {
        return give_back(shared);
    }
    // What is in the nap belongs to the newer request. When that was a pause, it may have reached
    // the player before the song did.
    if wanted.quiet
        && let Some(line) = lock(&shared.line).clone()
    {
        line.command("pause", json!({}));
    }
    None
}

/// Tells the player to start `plan`, through Spotify, the way its own apps tell one another.
/// Answers whether it was sent; it isn't once something newer than request `number` is asked for.
async fn start(shared: &Shared, session: &Session, number: u64, plan: &Value) -> Result<bool, library::Fail> {
    let to = sound::device_id().ok_or("the player has no name yet")?;
    let command = command(plan, &session.username());
    // Just after the player signs in, Spotify may take a moment to know it. Asking twice does no
    // harm: the same song starts.
    let mut tries = 0;
    while shared.is_latest_play(number) {
        tries += 1;
        // Newer songs wait for this answer, so it can't be waited on for ever.
        let answer = tokio::time::timeout(Duration::from_secs(10), send(session, &to, &command)).await;
        let problem: library::Fail = match answer {
            Ok(Ok(())) => return Ok(true),
            Ok(Err(e)) => e,
            Err(e) => e.into(),
        };
        if tries >= 8 {
            return Err(problem);
        }
        log::debug!("play, try {tries}: {problem}");
        session.spclient().flush_accesspoint().await;
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
    Ok(false)
}

/// Sends the player `to` a command through Spotify, the way its own apps tell one another.
async fn send(session: &Session, to: &str, command: &Value) -> Result<(), library::Fail> {
    let path = format!("/connect-state/v1/player/command/from/{}/to/{to}", session.device_id());
    let body = json!({ "command": command }).to_string();
    session.spclient().request(&"POST".parse()?, &path, None, Some(body.as_bytes())).await?;
    Ok(())
}

/// Gives our own player a command through Spotify, once. In tests it goes to the stand-in, which knows it too.
pub async fn order(shared: &Shared, command: &Value) -> Result<(), library::Fail> {
    #[cfg(test)]
    if let Some(line) = lock(&shared.line).clone() {
        line.command("set_queue", command.clone());
        return Ok(());
    }
    let to = sound::device_id().ok_or("the player has no name yet")?;
    let session = shared.session().filter(|s| !s.is_invalid()).ok_or("no connection to Spotify")?;
    send(&session, &to, command).await
}

/// Waits up to 2 seconds for the player to do as it was told by a pause. Until then it still reports
/// sound, which would look like something else playing and end the nap.
async fn pause_taken(shared: &Shared) {
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until && shared.wanted.borrow().quiet && lock(&shared.player).status == protocol::Status::Playing {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The songs that were playing or asked for lately. Any of them may still be reported late, and its
/// sound isn't that of the song wanted now.
#[derive(Default)]
pub struct Asked(Vec<String>);

impl Asked {
    fn add(&mut self, song: &str) {
        if !self.0.iter().any(|s| s == song) {
            self.0.push(song.into());
        }
    }

    fn besides(&self, song: &str) -> Vec<String> {
        self.0.iter().filter(|s| *s != song).cloned().collect()
    }
}

/// Whether the player started making sound after `since`, looked for until time is up or another
/// song is wanted. A pause isn't the end of it: any song may still start, and has to be caught.
/// Otherwise one in `older` is taken for a late one until time is up. The song's own address isn't
/// looked for, since Spotify may play another version of it.
pub async fn playing_by(shared: &Shared, number: u64, since: u64, until: Instant, older: &[String]) -> bool {
    // Both are heard at once: the player's news, and a newer request, which this one gives way to.
    let (mut news, mut asked) = (shared.news.subscribe(), shared.wanted.subscribe());
    loop {
        let late = Instant::now() >= until;
        let wanted = *asked.borrow_and_update();
        news.borrow_and_update();
        if wanted.number != number && !wanted.quiet {
            return false;
        }
        {
            let p = lock(&shared.player);
            let playing = p.status == protocol::Status::Playing && p.at_ms + 1_000 >= since;
            if playing && (wanted.quiet || late || !older.contains(&p.track.uri)) {
                return true;
            }
        }
        if late {
            return false;
        }
        // Looked at again after a moment in any case, as the time may be up by then.
        tokio::select! {
            _ = news.changed() => {}
            _ = asked.changed() => {}
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }
}

/// Waits up to 20 seconds for the player to start and sign in.
pub async fn sound_ready(shared: &Shared) -> bool {
    if std::env::var_os("SANGUINE_REMOTE_DEVICE").is_some() {
        return true;
    }
    let mut ready = shared.sound.subscribe();
    tokio::time::timeout(Duration::from_secs(20), ready.wait_for(|ready| *ready)).await.is_ok_and(|r| r.is_ok())
}

/// The name ad-hoc lists of songs go under, such as search results. Soloist stops dead when a list
/// has no name at all, and takes any name of Spotify's "internal" kind. Found by trying.
pub const LIST_NAME: &str = "spotify:internal:sanguine";

/// The command for a plan made by `play` or `resume`, in the words Spotify's own apps use with one
/// another. It goes through Spotify to the player over the connection the library already has. A
/// list Spotify knows goes by its name, so Spotify carries on through all of it; other songs go as
/// the list they are.
pub fn command(plan: &Value, user: &str) -> Value {
    let (context, skip_to) = match plan["context_uri"].as_str() {
        Some(uri) => {
            let uri = if uri == "liked" { format!("spotify:user:{user}:collection") } else { uri.to_string() };
            let skip_to = match (plan["offset"]["row"].as_u64(), plan["offset"]["uri"].as_str()) {
                (Some(row), _) => json!({ "track_index": row }),
                (None, Some(track)) => json!({ "track_uri": track }),
                (None, None) => json!({}),
            };
            (json!({ "uri": uri, "url": format!("context://{uri}"), "metadata": {} }), skip_to)
        }
        None => {
            let none = Vec::new();
            let tracks: Vec<Value> = plan["uris"].as_array().unwrap_or(&none).iter().map(|uri| json!({ "uri": uri })).collect();
            (
                json!({ "uri": LIST_NAME, "url": "", "pages": [{ "tracks": tracks }], "metadata": {} }),
                json!({ "track_index": plan["index"].as_u64().unwrap_or(0) }),
            )
        }
    };
    let mut options = json!({ "license": "on-demand", "skip_to": skip_to, "player_options_override": {} });
    if let Some(ms) = plan["position_ms"].as_u64().filter(|ms| *ms > 0) {
        options["seek_to"] = json!(ms);
    }
    json!({ "endpoint": "play", "context": context, "play_origin": { "feature_identifier": "sanguine" }, "options": options })
}

/// Forgets what the player was doing before it slept once something else has it playing, such as a
/// phone. While a song is being started here, that is what `give_back` is for.
pub fn drop_stale_nap(shared: &Shared) {
    let playing = lock(&shared.player).status == protocol::Status::Playing;
    if playing && !sound::rehearsing() && shared.starting.try_lock().is_ok() {
        let dropped = lock(&shared.nap).take().is_some();
        if dropped {
            lock(&shared.queue).restored();
        }
    }
}

/// Gives a woken player that is playing its settings back. Answers the nap, for `catch_up`.
fn give_back(shared: &Shared) -> Option<sound::Nap> {
    let line = lock(&shared.line).clone()?;
    // Held until the settings are sent, so one changed right now goes after them.
    let mut nap = lock(&shared.nap);
    if let Some(nap) = nap.as_ref() {
        line.shuffle(nap.shuffle);
        line.repeat(&nap.repeat);
        if let Some(ms) = nap.seek {
            line.command("seek", json!({ "position_ms": ms }));
        }
    }
    nap.take()
}

/// Queues again what a woken player lost, then makes the skips asked for while it woke, so they go
/// through those songs. A pause or another song chosen meanwhile leaves nothing to skip.
pub async fn catch_up(shared: &Shared, nap: sound::Nap) {
    let before = shared.wanted.borrow().choice;
    {
        // What is sent to it meanwhile would lack the songs being queued.
        let _turn = shared.requeueing.lock().await;
        queue_again(shared, &nap).await;
        lock(&shared.queue).restored();
    }
    // A song that was put first has to be there before a skip goes to it.
    let ordered = !lock(&shared.queue).reorders() || queue::settle(shared).await;
    let wanted = *shared.wanted.borrow();
    let Some(line) = lock(&shared.line).clone() else { return };
    let skips = if wanted.quiet || wanted.choice != before { Vec::new() } else { nap.skips };
    if !ordered && !skips.is_empty() {
        return queue::refused(shared);
    }
    for skip in skips {
        match skip {
            Ask::Next => next(shared, &line),
            Ask::Previous => line.command("skip_prev", json!({})),
            Ask::SkipTo { n } => skip_to(shared, &line, n),
            _ => {}
        }
    }
    queue::settle(shared).await;
}

/// Queues again the songs a player lost while it slept. Spotify usually brings the queue back by
/// itself, so only what is missing is added.
async fn queue_again(shared: &Shared, nap: &sound::Nap) {
    let wanted = by_hand(&nap.upcoming);
    let Some(line) = lock(&shared.line).clone().filter(|_| !wanted.is_empty()) else { return };
    let Some(there) = queue_now(shared, &line).await else {
        return log::warn!("the player didn't list its queue after waking; nothing was queued again");
    };
    let lost = missing(&wanted, &by_hand(&there));
    for uri in &lost {
        line.command("add_to_queue", json!({ "uri": uri }));
    }
    // The player takes a moment to add a song. A skip made before that would go past it, and it couldn't be moved.
    if !lost.is_empty() && (!nap.skips.is_empty() || lock(&shared.queue).reorders()) {
        for _ in 0..10 {
            let there = queue_now(shared, &line).await.unwrap_or_default();
            if missing(&wanted, &by_hand(&there)).is_empty() {
                break;
            }
        }
    }
}

/// The songs coming up as the player lists them now, waited for up to 5 seconds.
async fn queue_now(shared: &Shared, line: &sound::Line) -> Option<Vec<protocol::Queued>> {
    *lock(&shared.upcoming) = None;
    line.queue();
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let there = lock(&shared.upcoming).clone();
        if there.is_some() {
            return there;
        }
    }
    None
}

/// The songs someone queued by hand, in order.
pub fn by_hand(upcoming: &[protocol::Queued]) -> Vec<String> {
    upcoming.iter().filter(|q| q.from == "queue").map(|q| q.song.uri.clone()).collect()
}

/// The songs of `wanted` that `there` lacks, in order. A song wanted twice and there once is
/// missing once.
pub fn missing(wanted: &[String], there: &[String]) -> Vec<String> {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for uri in there {
        *left.entry(uri).or_default() += 1;
    }
    wanted
        .iter()
        .filter(|uri| match left.get_mut(uri.as_str()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                false
            }
            _ => true,
        })
        .cloned()
        .collect()
}

/// Where a song that is queued goes: after what is already, before the rest of the list.
pub fn after_queued(upcoming: &[protocol::Queued]) -> usize {
    upcoming.iter().rposition(|q| q.from == "queue").map_or(0, |i| i + 1)
}

/// Adds a song to what a sleeping player has coming up.
pub async fn queue_for_later(shared: &Shared, uri: String) {
    let sorry = || tell(Tell::Notice { why: "Couldn’t add the song", fix: "Try again", of: Some(protocol::Ask::Queue { uri: uri.clone() }) });
    let Some(session) = shared.session_soon().await else { return sorry() };
    let found = known_songs(shared, &session, std::slice::from_ref(&uri)).await;
    let Some(song) = found.ok().and_then(|(mut songs, _)| songs.pop()) else { return sorry() };
    let songs = {
        let mut nap = lock(&shared.nap);
        let Some(nap) = nap.as_mut() else {
            // It woke up meanwhile.
            return match lock(&shared.line).clone() {
                Some(line) => line.command("add_to_queue", json!({ "uri": uri })),
                None => sorry(),
            };
        };
        let at = after_queued(&nap.upcoming);
        nap.upcoming.insert(at, protocol::Queued { song, from: "queue".into(), uid: String::new() });
        nap.upcoming.clone()
    };
    queue::show(shared, songs);
}

/// How to ask for `track` again at `position_ms`, inside what was last asked to play when it is
/// part of that, so the songs after it follow as before.
pub fn resume(last: Option<&Value>, track: &str, position_ms: u32) -> Value {
    if let Some(context) = last.and_then(|l| l["context_uri"].as_str()) {
        return json!({ "context_uri": context, "offset": { "uri": track }, "position_ms": position_ms });
    }
    let songs = last.and_then(|l| l["uris"].as_array());
    match songs.and_then(|songs| songs.iter().position(|s| s == track)) {
        Some(at) => json!({ "uris": songs, "index": at, "position_ms": position_ms }),
        // On its own: a song is a list of one that Spotify knows by name.
        None => json!({ "context_uri": track, "position_ms": position_ms }),
    }
}

/// How to ask for a song of a list. Playlists, albums, an artist's songs and Liked Songs are lists
/// Spotify knows by name, so it carries on through all of them, shuffles them whole, and shows
/// their name on other devices. Anything else, such as search results, goes as the songs themselves.
/// `row` says which one is meant when a playlist holds the song more than once.
pub fn play(context: &str, uri: &str, row: Option<usize>, uris: Vec<String>, at: u32) -> Value {
    if !context.is_empty() {
        return json!({ "context_uri": context, "offset": { "uri": uri, "row": row } });
    }
    let mut songs = uris;
    let mut start = (at as usize).min(songs.len().saturating_sub(1));
    // A very long list is cut to the songs around the chosen one, with a few before it for Previous.
    if songs.len() > MOST_SONGS {
        let from = start.saturating_sub(MOST_SONGS / 5).min(songs.len() - MOST_SONGS);
        songs = songs[from..from + MOST_SONGS].to_vec();
        start -= from;
    }
    json!({ "uris": songs, "index": start })
}

/// Songs sent in one play request.
pub const MOST_SONGS: usize = 500;

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether `waiting` is over by now, without waiting for it any longer. For what must not sleep.
    async fn look<F: Future>(mut waiting: std::pin::Pin<&mut F>) -> std::task::Poll<F::Output> {
        std::future::poll_fn(|cx| std::task::Poll::Ready(waiting.as_mut().poll(cx))).await
    }

    #[tokio::test]
    async fn waiting_for_sound_ends_the_moment_it_is_heard_or_another_song_is_wanted() {
        use std::task::Poll;
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let until = Instant::now() + Duration::from_secs(10);
        // The next song's request to Spotify waits for this, so not after the rest of a sleep.
        let number = shared.next_play(false);
        let mut older = std::pin::pin!(playing_by(&shared, number, now_ms(), until, &[]));
        assert!(look(older.as_mut()).await.is_pending());
        let number = shared.next_play(false);
        assert_eq!(look(older.as_mut()).await, Poll::Ready(false));
        let mut newer = std::pin::pin!(playing_by(&shared, number, now_ms(), until, &[]));
        assert!(look(newer.as_mut()).await.is_pending());
        shared.change(|p| (p.status, p.at_ms) = (protocol::Status::Playing, now_ms()));
        assert_eq!(look(newer.as_mut()).await, Poll::Ready(true));
    }

    #[tokio::test]
    async fn a_request_waiting_for_the_connection_goes_on_the_moment_it_is_there() {
        let shared = Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50);
        let mut waiting = std::pin::pin!(shared.session_soon());
        assert!(look(waiting.as_mut()).await.is_pending());
        // Never connected: only that it is there counts.
        shared.connected(Session::new(librespot_core::SessionConfig::default(), None));
        // Not after the rest of a half second's sleep, which a song played right after the start would feel.
        assert!(matches!(look(waiting.as_mut()).await, std::task::Poll::Ready(Some(_))));
    }

    #[test]
    fn a_plan_becomes_the_command_spotifys_apps_send() {
        let list = command(&json!({ "context_uri": "spotify:playlist:p", "offset": { "uri": "c" }, "position_ms": 61_000 }), "me");
        assert_eq!(list["endpoint"], "play");
        assert_eq!(list["context"], json!({ "uri": "spotify:playlist:p", "url": "context://spotify:playlist:p", "metadata": {} }));
        assert_eq!(list["options"]["skip_to"], json!({ "track_uri": "c" }));
        assert_eq!(list["options"]["seek_to"], 61_000);
        let songs = command(&json!({ "uris": ["b", "c", "a"], "index": 2 }), "me");
        assert_eq!(songs["context"]["uri"], LIST_NAME);
        assert_eq!(songs["context"]["pages"][0]["tracks"], json!([{ "uri": "b" }, { "uri": "c" }, { "uri": "a" }]));
        assert_eq!(songs["options"]["skip_to"], json!({ "track_index": 2 }));
        assert!(songs["options"].get("seek_to").is_none());
        // A song on its own names no place to start.
        let alone = command(&json!({ "context_uri": "spotify:track:t", "position_ms": 5 }), "me");
        assert_eq!((&alone["context"]["uri"], &alone["options"]["skip_to"], &alone["options"]["seek_to"]), (&json!("spotify:track:t"), &json!({}), &json!(5)));
    }

    #[test]
    fn a_plan_knows_the_song_it_starts_with() {
        assert_eq!(song_of(&play("liked", "x", None, vec![], 0)), "x");
        assert_eq!(song_of(&play("", "", None, vec!["a".into(), "b".into()], 1)), "b");
        assert_eq!(song_of(&resume(None, "q", 5)), "q");
    }

    #[test]
    fn a_song_whose_artist_was_just_unblocked_is_tried_alone_before_its_list() {
        let (list, alone) = (json!({ "context_uri": "spotify:playlist:p", "offset": { "uri": "a" }, "position_ms": 5 }), resume(None, "a", 5));
        let both = [list.clone(), alone.clone()];
        assert_eq!(stages(false, "a", 5, &both), [both.to_vec()]);
        assert_eq!(stages(true, "a", 5, &both), [vec![alone.clone(), alone.clone()], both.to_vec()]);
        assert_eq!(stages(true, "a", 5, std::slice::from_ref(&alone)), [vec![alone.clone(), alone.clone()]]);
        assert_eq!(stages(false, "a", 5, std::slice::from_ref(&alone)), [vec![alone]]);
    }

    #[test]
    fn songs_asked_for_before_stay_known_when_one_is_asked_for_again() {
        let mut songs = Asked::default();
        for song in ["a", "b", "b"] {
            songs.add(song);
        }
        assert_eq!(songs.besides("b"), ["a"]);
    }

    #[test]
    fn only_songs_the_queue_lost_are_queued_again() {
        let list = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        assert_eq!(missing(&list("a b a c"), &list("a c")), list("b a"));
        assert_eq!(missing(&list("a b"), &list("b a x")), list(""));
        assert_eq!(missing(&list("a b"), &list("")), list("a b"));
        let queued = |uri: &str, from: &str| protocol::Queued {
            song: protocol::Song { uri: uri.into(), ..Default::default() },
            from: from.into(),
            ..Default::default()
        };
        assert_eq!(by_hand(&[queued("a", "queue"), queued("b", "context"), queued("c", "queue")]), list("a c"));
    }

    #[test]
    fn carrying_on_keeps_the_song_its_place_and_what_follows() {
        let list = json!({ "context_uri": "spotify:playlist:p", "offset": { "uri": "a" } });
        assert_eq!(resume(Some(&list), "c", 61_000), json!({ "context_uri": "spotify:playlist:p", "offset": { "uri": "c" }, "position_ms": 61_000 }));
        let songs = json!({ "uris": ["a", "b", "c"], "index": 0 });
        assert_eq!(resume(Some(&songs), "b", 5), json!({ "uris": ["a", "b", "c"], "index": 1, "position_ms": 5 }));
        // A song from the queue isn't in the list that was playing; nor is anything after a restart.
        assert_eq!(resume(Some(&songs), "q", 5), json!({ "context_uri": "q", "position_ms": 5 }));
        assert_eq!(resume(None, "q", 0), json!({ "context_uri": "q", "position_ms": 0 }));
    }

    #[test]
    fn play_names_the_list_or_carries_the_songs() {
        let named = |context: &str| play(context, "x", None, vec![], 0);
        assert_eq!(named("spotify:playlist:p"), json!({ "context_uri": "spotify:playlist:p", "offset": { "uri": "x", "row": null } }));
        // The second copy of a song is found by its row.
        let second = command(&play("spotify:playlist:p", "x", Some(3), vec![], 0), "me");
        assert_eq!(second["options"]["skip_to"], json!({ "track_index": 3 }));
        assert_eq!(named("spotify:artist:a")["context_uri"], "spotify:artist:a");
        assert_eq!(command(&named("liked"), "me")["context"]["uri"], "spotify:user:me:collection");
        // The songs stay in their order, so Previous goes to the song before.
        assert_eq!(play("", "", None, vec!["a".into(), "b".into(), "c".into()], 1), json!({ "uris": ["a", "b", "c"], "index": 1 }));
        assert_eq!(play("", "", None, vec!["d".into(), "e".into()], 1), json!({ "uris": ["d", "e"], "index": 1 }));
        assert_eq!(play("", "", None, vec!["d".into()], 9), json!({ "uris": ["d"], "index": 0 }));
        assert_eq!(play("", "", None, vec![], 0), json!({ "uris": [], "index": 0 }));
        let long: Vec<String> = (0..1200).map(|i| format!("s{i}")).collect();
        let cut = play("", "", None, long.clone(), 700);
        assert_eq!((cut["uris"].as_array().unwrap().len(), &cut["uris"][cut["index"].as_u64().unwrap() as usize]), (MOST_SONGS, &json!("s700")));
        let end = play("", "", None, long, 1199);
        assert_eq!((end["uris"].as_array().unwrap().len(), &end["uris"][end["index"].as_u64().unwrap() as usize]), (MOST_SONGS, &json!("s1199")));
    }
}
