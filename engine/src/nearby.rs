//! Speakers and TVs of the home network that aren't in the account yet. The network is searched only when the person presses for
//! it, once and for a few seconds, and then everything that was opened for it closes. What was found is kept as it was last seen.
//!
//! One that is picked is logged in (`connect.rs`, `cast.rs`), comes into the account by that, and is then played on like any
//! other device of it (`others.rs`). The click on it is the yes: none is logged in, and none is given anything, that wasn't picked.

mod cast;
mod connect;
mod mdns;

use std::collections::BTreeMap;
use std::net::SocketAddrV4;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use librespot_core::Session;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::library::{Fail, in_time};
use crate::platform::{self, Card};
use crate::protocol::{Looking, Near, NearOne, Other};
use crate::{Shared, lock, net, now_ms, others, pair};
use connect::Takes;
use mdns::{Answer, News, Service};

/// How long a search takes.
const LOOKS: Duration = Duration::from_secs(6);

/// How long what was found counts. By then a device may have another address.
const KEEPS_MS: u64 = 12 * 3_600_000;

/// How many network cards are used, and how many speakers are asked at once.
const CARDS: usize = 8;
const AT_ONCE: usize = 4;

/// What the address of a device begins with, for the window.
const NEAR: &str = "near:";

#[derive(Default)]
pub struct Nearby {
    state: Mutex<State>,
    /// Goes up with each search, and when one is given up.
    turn: watch::Sender<u64>,
}

#[derive(Default)]
struct State {
    open: bool,
    /// How the last search went, or nothing before the first, and what this was before the one that runs.
    looking: Option<Looking>,
    before: Option<Looking>,
    /// When that was, and the network cards it went through.
    searched_at: u64,
    cards: Vec<Card>,
    /// By the name each has on the network.
    found: BTreeMap<(Service, String), Found>,
}

#[derive(Debug, Clone, PartialEq)]
struct Found {
    /// What Spotify calls it once it is in the account.
    device: String,
    name: String,
    kind: &'static str,
    at: SocketAddrV4,
    how: How,
    /// Whether it answered the last search.
    fresh: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum How {
    /// `called` is its whole name, by which Spotify knows it.
    Cast {
        called: String,
        model: String,
        group: bool,
    },
    Connect {
        path: String,
        takes: Takes,
    },
}

impl Found {
    /// Its address is in it: two Cast devices of one name have the same id at Spotify, and only the one that is clicked gets a login.
    fn id(&self) -> String {
        format!("{NEAR}{}:{}@{}", self.via(), self.device, self.at.ip())
    }

    fn via(&self) -> &'static str {
        if let How::Cast { .. } = self.how { "cast" } else { "connect" }
    }

    fn takes(&self) -> Takes {
        if let How::Connect { takes, .. } = self.how { takes } else { Takes::Token }
    }

    /// How much it would be given: what is made for it comes before the login itself.
    fn rank(&self) -> u8 {
        match (&self.how, self.takes()) {
            (How::Connect { .. }, Takes::Token | Takes::Code | Takes::Soloist) => 0,
            (How::Cast { .. }, _) => 1,
            (_, Takes::Login) => 2,
            _ => 3,
        }
    }
}

/// An id that can go into an address as it is.
fn safe_id(id: &str) -> Option<String> {
    (!id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))).then(|| id.to_string())
}

/// A name as plain words of one line, and not for ever.
fn plain(name: &str) -> String {
    let hidden = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    let words: String = name.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !hidden(*c)).take(200).collect();
    let words: String = words.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
    if words.is_empty() { "Unnamed device".into() } else { words.trim_end().to_string() }
}

/// Whether `id` is one of these rather than a device of the account.
pub fn is_near(id: &str) -> bool {
    id.starts_with(NEAR)
}

/// The list of devices was opened or shut. Neither sends anything: opened, it shows what was found last, and shut, a search
/// that still runs ends.
pub fn opened(shared: &Arc<Shared>, open: bool) {
    let known = {
        let mut state = lock(&shared.nearby.state);
        state.open = open;
        if !open {
            shared.nearby.turn.send_modify(|t| *t += 1);
            if state.looking == Some(Looking::Now) {
                state.looking = state.before;
            }
        }
        state.looking.is_some() || !state.found.is_empty()
    };
    others::show(shared);
    if open && known {
        let owner = shared.clone();
        shared.spawn(async move {
            let here = cards().await;
            lock(&owner.nearby.state).leave_behind(&here, now_ms());
            others::show(&owner);
        });
    }
}

/// Searches the network once. Only a press asks for this, and only while the list is open.
pub fn find(shared: &Arc<Shared>) {
    if lock(&shared.work).is_none() {
        return;
    }
    let turn = {
        let mut state = lock(&shared.nearby.state);
        if !state.open || state.looking == Some(Looking::Now) {
            return;
        }
        state.before = state.looking.replace(Looking::Now);
        state.found.values_mut().for_each(|f| f.fresh = false);
        shared.nearby.turn.send_modify(|t| *t += 1);
        *shared.nearby.turn.borrow()
    };
    others::show(shared);
    shared.spawn(run(shared.clone(), turn));
}

/// The next account is another person's.
pub fn forget(shared: &Shared) {
    let mut state = lock(&shared.nearby.state);
    shared.nearby.turn.send_modify(|t| *t += 1);
    *state = State::default();
}

impl State {
    /// Forgets what was found long ago or on a network the computer has left, going by its own cards, which are `here`.
    fn leave_behind(&mut self, here: &[Card], now: u64) {
        if self.looking == Some(Looking::Now) {
            return;
        }
        let still: Vec<&Card> = here.iter().filter(|c| self.cards.contains(c)).collect();
        let old = now.saturating_sub(self.searched_at) > KEEPS_MS;
        self.found.retain(|_, f| !old && still.iter().any(|c| c.reaches(*f.at.ip())));
        if self.found.is_empty() && (old || still.is_empty() || self.looking == Some(Looking::Failed)) {
            self.looking = None;
        }
    }
}

/// One search, the `turn`-th. When it is over, all it had open is closed.
async fn run(shared: Arc<Shared>, turn: u64) {
    let mut turns = shared.nearby.turn.subscribe();
    let ended = tokio::select! {
        biased;
        _ = turns.wait_for(|t| *t != turn) => return,
        ended = tokio::time::timeout(LOOKS, search(&shared, turn)) => ended,
    };
    shared.nearby.note(turn, |state| {
        state.searched_at = now_ms();
        // It ends before its time only when it can't be done.
        state.looking = Some(if ended.is_ok() { Looking::Failed } else { Looking::Done });
        state.found.retain(|_, f| ended.is_err() && f.fresh);
    });
    others::show(&shared);
}

impl Nearby {
    /// Changes what is known, unless search `turn` was given up meanwhile.
    fn note(&self, turn: u64, change: impl FnOnce(&mut State)) {
        let mut state = lock(&self.state);
        if *self.turn.borrow() == turn {
            change(&mut state);
        }
    }
}

/// The network cards that lead to a home network. The others, such as a VPN's, are left alone.
async fn cards() -> Vec<Card> {
    let all = tokio::task::spawn_blocking(platform::cards).await.unwrap_or_default();
    all.into_iter().filter(|c| c.address.is_private() || c.address.is_link_local()).take(CARDS).collect()
}

async fn search(shared: &Arc<Shared>, turn: u64) {
    let cards = cards().await;
    shared.nearby.note(turn, |state| state.cards = cards.clone());
    if !cards.is_empty() {
        search_on(shared, turn, &cards, mdns::GROUP).await;
    }
}

/// Searches through `cards`, and returns only when that can't be done.
async fn search_on(shared: &Arc<Shared>, turn: u64, cards: &[Card], group: SocketAddrV4) {
    let (say, mut news) = mpsc::unbounded_channel();
    let mut asked: JoinSet<(String, Option<Found>)> = JoinSet::new();
    let turns = Arc::new(tokio::sync::Semaphore::new(AT_ONCE));
    let searching = mdns::search(cards, group, move |one| drop(say.send(one)));
    tokio::pin!(searching);
    loop {
        let (of, found) = tokio::select! {
            _ = &mut searching => return,
            Some(one) = news.recv() => match one {
                News::Gone { name } => {
                    shared.nearby.note(turn, |state| state.found.retain(|(_, n), _| *n != name));
                    others::show(shared);
                    continue;
                }
                News::Here { name, answer } => match answer.service {
                    Service::Cast => match cast_of(&answer) {
                        Some(found) => ((Service::Cast, name), Some(found)),
                        None => continue,
                    },
                    // It says who it is only when it is asked.
                    Service::Connect => {
                        let turns = turns.clone();
                        asked.spawn(async move {
                            let _turn = turns.acquire_owned().await;
                            let found = speaker_of(&answer).await;
                            (name, found)
                        });
                        continue;
                    }
                },
            },
            Some(Ok((name, found))) = asked.join_next() => ((Service::Connect, name), found),
        };
        shared.nearby.note(turn, |state| match found {
            Some(found) => drop(state.found.insert(of, found)),
            None => drop(state.found.remove(&of)),
        });
        others::show(shared);
    }
}

fn cast_of(answer: &Answer) -> Option<Found> {
    let says = |name: &str| answer.says.get(name).map(String::as_str).unwrap_or_default();
    // Its whole name counts for what Spotify calls it, whatever of it is shown.
    let name = says("fn");
    let can: u64 = says("ca").parse().unwrap_or(4);
    let model = plain(says("md"));
    let group = model == "Google Cast Group" || can & 32 != 0;
    // One that makes no sound plays nothing.
    if name.is_empty() || can & 4 == 0 && !group {
        return None;
    }
    let kind = if can & 1 != 0 { "tv" } else { "speaker" };
    Some(Found {
        device: cast::device_id(name),
        name: plain(name),
        kind,
        at: answer.at,
        how: How::Cast { called: name.to_string(), model, group },
        fresh: true,
    })
}

async fn speaker_of(answer: &Answer) -> Option<Found> {
    let path = connect::path(answer.says.get("cpath"))?;
    for wait in [0, 2] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        if let Ok(info) = connect::info(answer.at, &path).await {
            return Some(Found {
                device: info.device,
                name: info.name,
                kind: info.kind,
                at: answer.at,
                how: How::Connect { path, takes: info.takes },
                fresh: true,
            });
        }
    }
    None
}

/// What the window is told, beside `account`, the devices it has already. `ours` is our own player.
pub fn told(shared: &Shared, account: &[Other], ours: &str) -> Near {
    let state = lock(&shared.nearby.state);
    Near { looking: state.looking, list: listed(state.found.values(), account, ours) }
}

fn listed<'a>(found: impl Iterator<Item = &'a Found>, account: &[Other], ours: &str) -> Vec<NearOne> {
    let there = |f: &Found| f.device == ours || account.iter().any(|o| o.id == f.device || o.cast && f.via() == "cast" && o.name == f.name);
    let mut all: Vec<&Found> = found.filter(|f| !there(f)).collect();
    // A speaker that can be reached in two ways, or through two network cards, is one speaker.
    all.sort_by_key(|f| (f.rank(), f.at));
    let mut seen: Vec<&Found> = Vec::new();
    for f in all {
        if !seen.iter().any(|s| s.device == f.device || s.at.ip() == f.at.ip() && s.name == f.name) {
            seen.push(f);
        }
    }
    seen.sort_by_cached_key(|f| (f.name.to_lowercase(), f.id()));
    seen.into_iter()
        .map(|f| NearOne { id: f.id(), name: f.name.clone(), kind: f.kind, via: f.via(), why: if f.takes() == Takes::Unknown { "closed" } else { "" } })
        .collect()
}

/// Why a device can't be logged in: it isn't where it was found.
#[derive(Debug)]
pub struct Gone(String);

impl std::fmt::Display for Gone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Gone {}

/// Logs the device `id` in. Answers what Spotify calls it from now on. One that is `Gone` is no longer listed.
pub async fn join(shared: &Arc<Shared>, id: &str) -> Result<String, Fail> {
    let done = log_in(shared, id).await;
    if done.as_ref().is_err_and(|e| e.is::<Gone>()) {
        lock(&shared.nearby.state).found.retain(|_, f| f.id() != id);
    }
    done
}

async fn log_in(shared: &Arc<Shared>, id: &str) -> Result<String, Fail> {
    let found = lock(&shared.nearby.state).found.values().find(|f| f.id() == id).cloned().ok_or_else(|| Gone("it isn't listed any more".into()))?;
    let spotify = Spotify::of(shared).await?;
    match &found.how {
        How::Cast { called, model, group } => {
            let target = cast::Target { name: called, model, group: *group };
            let (id, line) = cast::log_in(found.at, target, &spotify.user, |client, device| spotify.for_cast(client, device)).await?;
            let (owner, device) = (shared, id.clone());
            let shared = shared.clone();
            // Without it Spotify there ends when nothing plays, and the music would go on here.
            owner.spawn(async move {
                if let Some(e) = line.keep(others::needs(&shared, &device)).await {
                    log::warn!("the line to a Cast device ended: {e}");
                }
            });
            Ok(id)
        }
        How::Connect { path, .. } => {
            // Asked again, as another one may have its address by now.
            let info = connect::info(found.at, path).await.map_err(|e| Gone(format!("asking a speaker who it is: {e}")))?;
            if info.device != found.device || info.takes != found.takes() {
                return Err(Gone("another device answers there now".into()).into());
            }
            let made = match info.takes {
                Takes::Login => {
                    let login = spotify.login(shared)?;
                    connect::hand_login(found.at, path, info, &login, &spotify.us).await.map_err(at("handing a speaker the login"))?;
                    return Ok(found.device);
                }
                Takes::Token => spotify.exchanged(&info.client, pair::TOKEN).await,
                Takes::Code => spotify.exchanged(&info.client, pair::CODE).await,
                Takes::Soloist => spotify.for_soloist(&info.challenge).await,
                Takes::Unknown => return Err("it takes no login this app knows".into()),
            };
            let made = made.map_err(at("having Spotify make something for a speaker"))?;
            connect::hand_over(found.at, path, &info, &spotify.user, &spotify.us, &made).await.map_err(at("handing a speaker what was made for it"))?;
            Ok(found.device)
        }
    }
}

/// Says in the log at which step it ended.
fn at(step: &'static str) -> impl Fn(Fail) -> Fail {
    move |e| format!("{step}: {e}").into()
}

/// The code word `said` for why a device refused, and nothing else it may have put there.
fn code_word(said: &Value) -> String {
    let word: String = said.as_str().unwrap_or_default().chars().filter(|c| c.is_ascii_uppercase() || "_-".contains(*c)).take(40).collect();
    if word.is_empty() { "no reason given".into() } else { word }
}

/// Where what a device gets is made.
struct Spotify {
    user: String,
    us: String,
    /// Nothing in tests, where all of it is made up.
    session: Option<Session>,
}

impl Spotify {
    async fn of(shared: &Shared) -> Result<Spotify, Fail> {
        #[cfg(test)]
        if others::has_stand_in(shared) {
            return Ok(Spotify { user: "ann".into(), us: "us".into(), session: None });
        }
        let session = shared.session_soon().await.ok_or("no connection to Spotify")?;
        Ok(Spotify { user: session.username(), us: session.device_id().to_string(), session: Some(session) })
    }

    /// The login that is kept on this computer. It can be used for as long as the account lets it.
    fn login(&self, shared: &Shared) -> Result<librespot_core::authentication::Credentials, Fail> {
        #[cfg(test)]
        if self.session.is_none() {
            return Ok(connect::tests::login());
        }
        shared.cache.credentials().ok_or_else(|| "there is no login".into())
    }

    /// Something made for the program `client` alone.
    async fn exchanged(&self, client: &str, what: &str) -> Result<String, Fail> {
        match &self.session {
            Some(session) => pair::exchange(session, client, what, &[]).await,
            None => Ok(format!("made for {client}")),
        }
    }

    async fn for_soloist(&self, challenge: &str) -> Result<String, Fail> {
        match &self.session {
            Some(session) => pair::answered(session, challenge).await,
            None => Ok("answered".into()),
        }
    }

    /// A token for Spotify's program on a Cast device, made where Spotify's web page has it made.
    async fn for_cast(&self, client: String, device: String) -> Result<String, Fail> {
        let Some(session) = &self.session else { return Ok(format!("made for {client}")) };
        let url = format!("{}/device-auth/v1/refresh", in_time(session.spclient().base_url()).await?);
        let body = json!({ "clientId": client, "deviceId": device }).to_string();
        let (status, reply) = net::signed(session, "POST", &url, &[("content-type", "text/plain;charset=UTF-8")], body.into_bytes()).await?;
        let made = serde_json::from_slice::<Value>(&reply).ok().and_then(|r| r["accessToken"].as_str().map(str::to_string));
        match made.filter(|_| status == 200) {
            Some(made) => Ok(made),
            None => {
                log::warn!("a token for a Cast device: Spotify's own way answered {status}, trying the other one");
                self.exchanged(&client, pair::TOKEN).await.map_err(at("the other way"))
            }
        }
    }
}

/// RFC 1321. Nothing is kept safe with it: Spotify names Cast devices by it.
fn md5(data: &[u8]) -> [u8; 16] {
    const TURNS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let mut sum = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut all = data.to_vec();
    all.push(0x80);
    all.resize((all.len() + 8).next_multiple_of(64) - 8, 0);
    all.extend((data.len() as u64 * 8).to_le_bytes());
    for block in all.as_chunks::<64>().0 {
        let word = |i: usize| u32::from_le_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        let [mut a, mut b, mut c, mut d] = sum;
        for i in 0..64 {
            let (mix, at) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), 7 * i % 16),
            };
            let step = (((i + 1) as f64).sin().abs() * 4_294_967_296.0) as u32;
            let turned = a.wrapping_add(mix).wrapping_add(step).wrapping_add(word(at)).rotate_left(TURNS[i / 16][i % 4]);
            (a, d, c, b) = (d, c, b, b.wrapping_add(turned));
        }
        for (s, n) in sum.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(n);
        }
    }
    let mut out = [0; 16];
    out.as_chunks_mut::<4>().0.iter_mut().zip(sum).for_each(|(o, s)| o.copy_from_slice(&s.to_le_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(device: &str, name: &str, how: How, host: u8) -> Found {
        Found { device: device.into(), name: name.into(), kind: "speaker", at: SocketAddrV4::new([192, 168, 7, host].into(), 80), how, fresh: true }
    }

    fn cast() -> How {
        How::Cast { called: "TV".into(), model: "Chromecast".into(), group: false }
    }

    fn speaker(takes: Takes) -> How {
        How::Connect { path: "/zc".into(), takes }
    }

    #[test]
    fn names_are_cut_to_plain_words() {
        assert_eq!(plain(" Living\n\troom \u{202e}TV\u{0} "), "Living room TV");
        assert_eq!(plain("\u{200b}\u{7}"), "Unnamed device");
        assert_eq!(plain(&"a".repeat(5_000)).chars().count(), 60);
        assert_eq!((safe_id("a/../b"), safe_id(""), safe_id("0007F537-F5_ED").is_some()), (None, None, true));
    }

    #[test]
    fn a_sum_is_the_one_everyone_works_out() {
        let hex = |text: &str| crate::library::hex(&md5(text.as_bytes()));
        assert_eq!(hex(""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex("message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(hex("12345678901234567890123456789012345678901234567890123456789012345678901234567890"), "57edf4a22be3c955ac49da2e2107b67a");
        // Around where the length no longer fits into the last block.
        for (n, sum) in [
            (55, "ef1772b6dff9a122358552954ad0df65"),
            (56, "3b0c8ac703f828b04c6c197006d17218"),
            (63, "b06521f39153d618550606be297466d5"),
            (64, "014842d480b571495a4a0363793f7367"),
            (119, "8a7bd0732ed6a28ce75f6dabc90e1613"),
            (127, "020406e1d05cdc2aa287641f7ae2cc39"),
        ] {
            assert_eq!(hex(&"a".repeat(n)), sum, "{n}");
        }
    }

    #[test]
    fn each_device_is_listed_once_and_not_when_the_account_has_it() {
        let all = [
            found("ours", "Sanguine", speaker(Takes::Soloist), 1),
            found("k", "Kitchen", speaker(Takes::Login), 2),
            found("k-cast", "Kitchen", cast(), 2),
            found("b", "bath", speaker(Takes::Token), 3),
            found("b", "bath", speaker(Takes::Token), 4),
            found("tv-here", "TV", cast(), 5),
            found("new-id", "Hall", cast(), 6),
            found("odd", "Attic", speaker(Takes::Unknown), 7),
        ];
        let other = |id: &str, name: &str, cast| Other { id: id.into(), name: name.into(), kind: "tv", why: "", cast };
        let account = [other("tv-here", "TV", true), other("x", "Hall", true), other("y", "bath", false)];
        let list = listed(all.iter(), &account, "ours");
        // Of two ways to the kitchen it is the one that hands over less.
        assert_eq!(
            list.iter().map(|n| (n.id.as_str(), n.why)).collect::<Vec<_>>(),
            [("near:connect:odd@192.168.7.7", "closed"), ("near:connect:b@192.168.7.3", ""), ("near:cast:k-cast@192.168.7.2", "")]
        );
    }

    #[test]
    fn of_two_cast_devices_with_one_name_the_listed_one_is_meant() {
        let id = cast::device_id("Living room");
        let all = [found(&id, "Living room", cast(), 9), Found { kind: "tv", ..found(&id, "Living room", cast(), 4) }];
        let list = listed(all.iter(), &[], "ours");
        assert_eq!(list.len(), 1);
        let meant: Vec<&Found> = all.iter().filter(|f| f.id() == list[0].id).collect();
        assert_eq!(meant.iter().map(|f| (f.kind, f.at.ip().octets()[3])).collect::<Vec<_>>(), [(list[0].kind, 4)]);
    }

    #[test]
    fn a_cast_device_is_known_by_what_it_says() {
        let of = |says: &[(&str, &str)]| {
            cast_of(&Answer {
                service: Service::Cast,
                at: SocketAddrV4::new([10, 0, 0, 2].into(), 8009),
                says: says.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            })
        };
        let tv = of(&[("fn", "Living room"), ("md", "Chromecast"), ("ca", "4101"), ("id", "x")]).unwrap();
        assert_eq!((tv.kind, tv.device.as_str()), ("tv", cast::device_id("Living room").as_str()));
        let group = of(&[("fn", "Everywhere"), ("md", "Google Cast Group"), ("ca", "199172")]).unwrap();
        assert_eq!((group.kind, group.how), ("speaker", How::Cast { called: "Everywhere".into(), model: "Google Cast Group".into(), group: true }));
        // One without sound, and one without a name.
        assert!(of(&[("fn", "Frame"), ("ca", "1")]).is_none() && of(&[("md", "x")]).is_none());
    }

    #[test]
    fn a_refusal_is_told_by_its_code_word_alone() {
        assert_eq!(code_word(&json!("ERROR-SPOTIFY-ERROR")), "ERROR-SPOTIFY-ERROR");
        assert_eq!(code_word(&json!("ann at 10.0.0.2: NOT_FOUND")), "NOT_FOUND");
        assert_eq!((code_word(&Value::Null), code_word(&json!("A".repeat(900))).len()), ("no reason given".into(), 40));
    }

    #[test]
    fn what_was_found_is_forgotten_after_long_or_on_another_network() {
        let card = |a: [u8; 4]| Card { address: a.into(), mask: [255, 255, 255, 0].into() };
        let (home, other, away) = (card([192, 168, 7, 1]), card([172, 17, 0, 1]), card([10, 1, 1, 9]));
        let left = |here: &[Card], looking, any: bool, now| {
            let mut state = State { looking: Some(looking), searched_at: 1_000, cards: vec![home, other], ..Default::default() };
            if any {
                state.found.insert((Service::Cast, "k".into()), found("k", "Kitchen", cast(), 2));
            }
            state.leave_behind(here, now);
            (state.looking, state.found.len())
        };
        let (done, failed) = (Looking::Done, Looking::Failed);
        assert_eq!(left(&[home], done, true, 2_000), (Some(done), 1));
        assert_eq!(left(&[home], done, false, 2_000), (Some(done), 0));
        // Another card that came or went says nothing of the home network's.
        assert_eq!(left(&[away, home], done, true, 2_000), (Some(done), 1));
        for (here, now) in [(&[away][..], 2_000), (&[], 2_000), (&[home], 1_001 + KEEPS_MS)] {
            assert_eq!(left(here, done, true, now), (None, 0));
        }
        assert_eq!(left(&[home], failed, false, 2_000), (None, 0));
    }

    #[tokio::test]
    async fn one_that_is_gone_leaves_the_list() {
        use crate::others::tests::{Stage, cluster};
        let s = Stage::set();
        others::take_in(&s.shared, &cluster("ours"));
        let says = json!({ "deviceID": "other", "remoteName": "Other", "tokenType": "default", "deviceType": "SPEAKER" });
        let (another, given) = connect::tests::speaker("127.0.0.1:0", says).await;
        let nobody = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap();
        let std::net::SocketAddr::V4(nobody) = nobody else { unreachable!() };
        for (name, at) in [("hall", nobody), ("attic", another)] {
            let id = puts(&s.shared, name, at);
            s.ask(crate::protocol::Ask::MoveTo { id });
            s.done().await;
            assert_eq!((s.on().1, told(&s.shared, &[], "ours").list.len()), (None, 0), "{name}");
        }
        let tv = Found { at: nobody, ..found("tv", "TV", cast(), 1) };
        let id = tv.id();
        lock(&s.shared.nearby.state).found.insert((Service::Cast, "tv".into()), tv);
        assert!(join(&s.shared, &id).await.is_err_and(|e| e.is::<Gone>()) && told(&s.shared, &[], "ours").list.is_empty());
        assert!(s.nothing_asked() && given.lock().unwrap().is_empty());
    }

    /// Has `at` be found as the speaker `device`.
    fn puts(shared: &Shared, device: &str, at: SocketAddrV4) -> String {
        let one = Found { at, ..found(device, device, speaker(Takes::Login), 1) };
        let id = one.id();
        lock(&shared.nearby.state).found.insert((Service::Connect, device.into()), one);
        id
    }

    #[tokio::test]
    async fn another_pick_gives_the_first_up_at_once() {
        use crate::others::tests::{Stage, cluster};
        use crate::protocol::Ask;
        let s = Stage::set();
        others::take_in(&s.shared, &cluster("ours"));
        // One that takes the call and never says a word, and one that is as it should be.
        let mute = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let std::net::SocketAddr::V4(at) = mute.local_addr().unwrap() else { unreachable!() };
        let slow = puts(&s.shared, "slow", at);
        let says = json!({ "deviceID": "hall1", "remoteName": "Hall", "tokenType": "default", "deviceType": "SPEAKER" });
        let (at, given) = connect::tests::speaker("127.0.0.1:0", says).await;
        let hall = puts(&s.shared, "hall1", at);
        // Back to this computer, where the music never left.
        s.ask(Ask::MoveTo { id: slow.clone() });
        let (mut line, _) = mute.accept().await.unwrap();
        s.ask(Ask::MoveTo { id: slow.clone() });
        s.ask(Ask::MoveTo { id: String::new() });
        // The line to it is shut at once, and it was called once.
        let mut heard = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), tokio::io::AsyncReadExt::read_to_end(&mut line, &mut heard)).await.unwrap().unwrap();
        s.done().await;
        assert!(s.on().1.is_none() && s.nothing_asked());
        assert!(tokio::time::timeout(Duration::from_millis(50), mute.accept()).await.is_err());
        // On to another speaker: only that one is given something.
        s.ask(Ask::MoveTo { id: slow });
        let _line = mute.accept().await.unwrap();
        s.ask(Ask::MoveTo { id: hall.clone() });
        for _ in 0..200 {
            if given.lock().unwrap().len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!((given.lock().unwrap().len(), s.on().1), (1, Some(hall)));
        s.ask(Ask::MoveTo { id: String::new() });
        s.done().await;
    }
}

/// The whole way over a network that isn't one: `scripts/tests/nearby` makes it, apart from the computer's own, and has these
/// run there. It has two cards, a tunnel and no IPv6.
#[cfg(all(test, target_os = "linux"))]
mod on_a_network {
    use super::*;
    use crate::others::{
        self,
        tests::{Stage, cluster},
    };
    use crate::protocol::Ask;
    use librespot_protocol::connect::{Capabilities, DeviceInfo};
    use protobuf::MessageField;
    use std::collections::BTreeSet;
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    /// A device that answers for `called` from `host`. Answers how often it was asked.
    fn answers(service: Service, called: &'static str, host: [u8; 4], port: u16, says: Vec<String>) -> (Arc<AtomicUsize>, impl Fn()) {
        use socket2::{Domain, Protocol, Socket, Type};
        let host = Ipv4Addr::from(host);
        let open = |at: Ipv4Addr| {
            let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
            s.set_reuse_address(true).unwrap();
            s.set_reuse_port(true).unwrap();
            s.set_nonblocking(true).unwrap();
            s.bind(&SocketAddrV4::new(at, 5353).into()).unwrap();
            s
        };
        let (ear, mouth) = (open(*mdns::GROUP.ip()), open(host));
        ear.join_multicast_v4(mdns::GROUP.ip(), &host).unwrap();
        mouth.set_multicast_if_v4(&host).unwrap();
        let (ear, mouth) = (tokio::net::UdpSocket::from_std(ear.into()).unwrap(), Arc::new(tokio::net::UdpSocket::from_std(mouth.into()).unwrap()));
        let asked = Arc::new(AtomicUsize::new(0));
        let (count, voice) = (asked.clone(), mouth.clone());
        let words = says.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            while let Ok((n, from)) = ear.recv_from(&mut buf).await {
                // Questions only.
                if buf[2] & 0x80 != 0 || n < 12 {
                    continue;
                }
                count.fetch_add(1, SeqCst);
                let words: Vec<&str> = words.iter().map(String::as_str).collect();
                let all = mdns::tests::answer(service, called, port, &words, 120, "pst");
                // Straight back to one who doesn't listen to everyone.
                let to = if from.port() == 5353 { std::net::SocketAddr::V4(mdns::GROUP) } else { from };
                let _ = mouth.send_to(&all, to).await;
            }
        });
        let bye = move || {
            let _ = voice.try_send_to(&mdns::tests::answer(service, called, port, &[], 0, "p"), mdns::GROUP.into());
        };
        (asked, bye)
    }

    fn sockets() -> usize {
        std::fs::read_to_string("/proc/self/net/udp").unwrap().lines().count()
    }

    fn list(s: &Stage) -> Near {
        told(&s.shared, &[], "ours")
    }

    async fn until(what: &str, is: impl Fn() -> bool) {
        for _ in 0..700 {
            if is() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never came: {what}");
    }

    fn joined(id: &str, active: &str) -> librespot_protocol::connect::Cluster {
        let mut all = cluster(active);
        let capabilities = Capabilities { can_be_player: true, is_controllable: true, ..Default::default() };
        all.device.insert(id.into(), DeviceInfo { name: id.into(), capabilities: MessageField::some(capabilities), ..Default::default() });
        all
    }

    #[tokio::test]
    #[ignore = "scripts/tests/nearby runs it, in a network of its own"]
    async fn devices_are_found_logged_in_and_played_on() {
        assert!(std::env::var_os("SANGUINE_TEST_NETWORK").is_some(), "not on the network of this computer");
        let all = cards().await;
        assert_eq!(
            all.iter().map(|c| c.address.to_string()).collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "10.9.0.1".into(),
                "192.168.77.1".into(),
                "192.168.77.10".into(),
                "192.168.77.11".into(),
                "192.168.77.12".into(),
                "192.168.77.13".into()
            ]),
            "no tunnel, no loopback"
        );
        let says =
            |id: &str, name: &str, takes: &str| json!({ "deviceID": id, "remoteName": name, "tokenType": takes, "clientID": "c1", "deviceType": "SPEAKER" });
        let (kitchen, login) = connect::tests::speaker("192.168.77.10:4070", says("kitchen1", "Kitchen", "default")).await;
        let (hall, pass) = connect::tests::speaker("192.168.77.11:4070", says("hall1", "Hall", "accesstoken")).await;
        let (tv, token) = cast::tests::device("192.168.77.12:8009", "").await;
        let path = || vec!["CPath=/zc".to_string()];
        let (asked, _) = answers(Service::Connect, "speaker-1", [192, 168, 77, 10], kitchen.port(), path());
        let _hall = answers(Service::Connect, "speaker-2", [192, 168, 77, 11], hall.port(), path());
        let _tv =
            answers(Service::Cast, "cast-1", [192, 168, 77, 12], tv.port(), ["fn=Living room", "md=Chromecast", "ca=4101", "id=x"].map(String::from).to_vec());
        let (_, bye) = answers(Service::Cast, "cast-2", [192, 168, 77, 13], 8009, ["fn=Bedroom", "md=Nest Mini", "ca=4"].map(String::from).to_vec());
        let _far = answers(Service::Cast, "cast-3", [10, 9, 0, 1], 8009, ["fn=Office", "md=Nest Audio", "ca=4"].map(String::from).to_vec());

        let s = Stage::set();
        let quiet = sockets();
        // Opening the list sends nothing, however often and long, and shut it takes no search.
        s.ask(Ask::FindNearby);
        for on in [true, false, true] {
            s.ask(Ask::WatchOthers { on });
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!((asked.load(SeqCst), sockets(), list(&s)), (0, quiet, Near::default()));
        }

        s.ask(Ask::FindNearby);
        until("all of them", || list(&s).list.len() == 5).await;
        let there = list(&s);
        assert_eq!(
            there.list.iter().map(|n| (n.name.as_str(), n.via, n.kind)).collect::<Vec<_>>(),
            [
                ("Bedroom", "cast", "speaker"),
                ("Hall", "connect", "speaker"),
                ("Kitchen", "connect", "speaker"),
                ("Living room", "cast", "tv"),
                ("Office", "cast", "speaker")
            ]
        );
        assert_eq!(there.looking, Some(Looking::Now));
        bye();
        until("one leaving", || list(&s).list.len() == 4).await;
        // It ends by itself while the list is still open, and stays over: nothing is open and nothing is sent. Shutting the
        // list and opening it again changes neither that nor what it shows.
        until("the end of it", || list(&s).looking == Some(Looking::Done)).await;
        until("its sockets shut", || sockets() == quiet).await;
        let (before, known) = (asked.load(SeqCst), list(&s));
        for on in [true, false, true] {
            s.ask(Ask::WatchOthers { on });
            tokio::time::sleep(Duration::from_millis(1_000)).await;
            assert_eq!((asked.load(SeqCst), sockets(), list(&s)), (before, quiet, known.clone()));
        }

        // Being found, none of them was given anything. That takes a click on that very device.
        others::take_in(&s.shared, &cluster("ours"));
        let id = |name: &str| there.list.iter().find(|n| n.name == name).unwrap().id.clone();
        let given = || (login.lock().unwrap().len(), pass.lock().unwrap().len(), token.lock().unwrap().len());
        assert_eq!(given(), (0, 0, 0));
        let mut wanted = [(1, 0, 0), (1, 1, 0), (1, 1, 1)].into_iter();

        for (name, device) in [("Kitchen", "kitchen1".to_string()), ("Hall", "hall1".to_string()), ("Living room", cast::device_id("Living room"))] {
            s.ask(Ask::MoveTo { id: id(name) });
            let wanted = wanted.next().unwrap();
            until("its login, and no other's", || given() == wanted).await;
            // A second click starts nothing twice, and it goes by the name in the list until the account has it.
            s.ask(Ask::MoveTo { id: id(name) });
            assert_eq!(s.on().1, Some(id(name)));
            assert!(s.asked().is_empty(), "nothing moves before it is in the account");
            others::take_in(&s.shared, &joined(&device, "ours"));
            until("the move", || !s.nothing_asked()).await;
            others::take_in(&s.shared, &joined(&device, &device));
            s.done().await;
            assert_eq!(s.asked().len(), 1);
            assert_eq!(s.on(), (device, None));
        }
        assert_eq!(*login.lock().unwrap(), [("default".to_string(), String::from_utf8(connect::tests::login().auth_data).unwrap())]);
        assert_eq!(*pass.lock().unwrap(), [("accesstoken".to_string(), "made for c1".to_string())]);
        assert_eq!(*token.lock().unwrap(), ["made for d7df0"]);

        // One that no longer answers leaves the list, and nothing is searched for it.
        s.ask(Ask::MoveTo { id: id("Office") });
        s.done().await;
        assert!(list(&s).list.iter().all(|n| n.name != "Office"));
        assert_eq!((asked.load(SeqCst), sockets()), (before, quiet));

        // Pressed again it searches once more, and shutting the list ends that at once. What is known stays.
        s.ask(Ask::FindNearby);
        until("another question", || asked.load(SeqCst) > before).await;
        s.ask(Ask::WatchOthers { on: false });
        until("the end", || sockets() == quiet).await;
        let before = asked.load(SeqCst);
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!((asked.load(SeqCst), list(&s).looking), (before, Some(Looking::Done)));
        assert!(!list(&s).list.is_empty());
        forget(&s.shared);
    }

    #[tokio::test]
    #[ignore = "scripts/tests/nearby runs it, in a network of its own"]
    async fn behind_a_firewall_they_are_still_heard() {
        assert!(std::env::var_os("SANGUINE_TEST_NETWORK").is_some(), "not on the network of this computer");
        let _tv = answers(Service::Cast, "cast-1", [192, 168, 77, 12], 8009, ["fn=Living room", "ca=5"].map(String::from).to_vec());
        let s = Stage::set();
        opened(&s.shared, true);
        find(&s.shared);
        until("the TV", || list(&s).list.len() == 1).await;
        opened(&s.shared, false);
    }
}

/// Looks around the real home network, for `scripts/check-nearby`. It needs no login and changes nothing: it asks who is there
/// and each speaker what it is, and says only kinds and counts, never names or addresses.
#[cfg(test)]
mod on_the_real_network {
    use super::*;

    #[tokio::test]
    #[ignore = "it is for a real network"]
    async fn check() {
        let cards = cards().await;
        println!("network cards searched: {}", cards.len());
        if cards.is_empty() {
            return println!("There is no home network to search.");
        }
        let mut heard: BTreeMap<(Service, String), Answer> = BTreeMap::new();
        let searching = mdns::search(&cards, mdns::GROUP, |news| match news {
            News::Here { name, answer } => drop(heard.insert((answer.service, name), answer)),
            News::Gone { name } => heard.retain(|(_, n), _| *n != name),
        });
        let _ = tokio::time::timeout(LOOKS, searching).await;
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for answer in heard.values() {
            let words = match (answer.service, cast_of(answer)) {
                (Service::Cast, Some(found)) => {
                    format!("Google Cast, {}{}", found.kind, if let How::Cast { group: true, .. } = found.how { " group" } else { "" })
                }
                (Service::Cast, None) => "Google Cast, without sound".into(),
                (Service::Connect, _) => match speaker_of(answer).await {
                    Some(found) => format!("Spotify Connect, {}, takes: {:?}", found.kind, found.takes()),
                    None => "Spotify Connect, didn't say what it is".into(),
                },
            };
            *counts.entry(words).or_default() += 1;
        }
        counts.iter().for_each(|(what, n)| println!("{n} x {what}"));
        println!("{} in all. Nothing was logged in or changed.", heard.len());
    }
}
