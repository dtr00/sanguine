//! Asks the home network which speakers and TVs are there, the way they are made to be asked (mDNS, RFC 6762 and 6763).
//! Only as much of that as is needed: two kinds of service, IPv4, and never an answer to anyone else.
//!
//! Nothing that is heard is trusted. A device is only ever spoken to at the address its answer came from, whatever address
//! it names, so that no one can have this computer call on another one.

use std::collections::{BTreeMap, HashMap};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::task::Poll;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::time::Instant;

use crate::platform::Card;

pub const GROUP: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);

/// How many devices are kept at most, how many records of a message are read, and how many messages in ten seconds.
const MOST: usize = 40;
const RECORDS: usize = 64;
const MESSAGES: u32 = 400;

/// When it asks, in seconds since it began, and how often after that.
const ROUNDS: [u64; 4] = [0, 1, 3, 7];
const EVERY: u64 = 15;

/// How long one that says nothing more is still taken to be there: it is asked twice in that time.
const STAYS: Duration = Duration::from_secs(40);

const PTR: u16 = 12;
const TXT: u16 = 16;
const SRV: u16 = 33;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Service {
    Cast,
    Connect,
}

impl Service {
    const ALL: [Service; 2] = [Service::Cast, Service::Connect];

    fn labels(self) -> [&'static str; 3] {
        [if self == Service::Cast { "_googlecast" } else { "_spotify-connect" }, "_tcp", "local"]
    }
}

/// One that answered: where from, and what it says of itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub service: Service,
    pub at: SocketAddrV4,
    pub says: BTreeMap<String, String>,
}

#[derive(Debug)]
pub enum News {
    /// `name` is there, or somewhere else than before, or says something else.
    Here {
        name: String,
        answer: Answer,
    },
    Gone {
        name: String,
    },
}

/// The parts of a name, as they are compared.
type Name = Vec<String>;

#[derive(Debug, PartialEq)]
enum Data {
    Points(Name),
    Port(u16),
    Says(BTreeMap<String, String>),
}

#[derive(Debug, PartialEq)]
struct Record {
    name: Name,
    /// Whether it is taken back.
    over: bool,
    data: Data,
}

fn number(packet: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*packet.get(at)?, *packet.get(at + 1)?]))
}

/// The name at `at`, and where what follows it begins. It may point back into the message, a few times and never for ever.
fn name_at(packet: &[u8], mut at: usize) -> Option<(Name, usize)> {
    let (mut name, mut after, mut length) = (Name::new(), None, 0);
    for _ in 0..64 {
        let n = *packet.get(at)? as usize;
        match n {
            0 => return Some((name, after.unwrap_or(at + 1))),
            1..=63 => {
                length += n + 1;
                if length > 255 {
                    return None;
                }
                name.push(String::from_utf8_lossy(packet.get(at + 1..at + 1 + n)?).to_ascii_lowercase());
                at += n + 1;
            }
            192..=255 => {
                after.get_or_insert(at + 2);
                let to = usize::from(number(packet, at)? & 0x3fff);
                // Only ever backwards.
                if to >= at {
                    return None;
                }
                at = to;
            }
            _ => return None,
        }
    }
    None
}

/// What an answer holds of names, ports and descriptions. Nothing when it isn't an answer, or is broken.
fn records(packet: &[u8]) -> Option<Vec<Record>> {
    if number(packet, 2)? & 0xf800 != 0x8000 {
        return None;
    }
    let count = |i: usize| number(packet, 4 + 2 * i).map(usize::from);
    let (questions, answers) = (count(0)?, count(1)? + count(2)? + count(3)?);
    let mut at = 12;
    for _ in 0..questions.min(RECORDS) {
        at = name_at(packet, at)?.1 + 4;
    }
    let mut out = Vec::new();
    for _ in 0..answers.min(RECORDS) {
        let (name, next) = name_at(packet, at)?;
        let (kind, class) = (number(packet, next)?, number(packet, next + 2)?);
        let over = packet.get(next + 4..next + 8)? == [0; 4];
        let (from, long) = (next + 10, usize::from(number(packet, next + 8)?));
        let body = packet.get(from..from + long)?;
        at = from + long;
        if class & 0x7fff != 1 {
            continue;
        }
        let data = match kind {
            PTR => Data::Points(name_at(packet, from)?.0),
            SRV => Data::Port(number(body, 4)?),
            TXT => Data::Says(described(body)),
            _ => continue,
        };
        out.push(Record { name, over, data });
    }
    Some(out)
}

/// The `name=value` pairs of a description. The first of a name counts.
fn described(mut body: &[u8]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    while let Some((&n, rest)) = body.split_first() {
        let Some(one) = rest.get(..usize::from(n)) else { break };
        body = &rest[usize::from(n)..];
        if let Some((name, value)) = String::from_utf8_lossy(one).split_once('=') {
            out.entry(name.to_ascii_lowercase()).or_insert_with(|| value.to_string());
        }
    }
    out
}

/// A question for all of `asked`. With `alone` the answer is wanted for this computer only.
fn question(asked: &[(Vec<&str>, u16)], alone: bool) -> Vec<u8> {
    let mut out = vec![0; 12];
    out[4..6].copy_from_slice(&(asked.len() as u16).to_be_bytes());
    for (name, kind) in asked {
        for part in name.iter().filter(|p| p.len() < 64) {
            out.push(part.len() as u8);
            out.extend_from_slice(part.as_bytes());
        }
        out.push(0);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&(if alone { 0x8001u16 } else { 1 }).to_be_bytes());
    }
    out
}

/// What is known of one that is on its way.
struct Partly {
    from: Ipv4Addr,
    port: Option<u16>,
    says: Option<BTreeMap<String, String>>,
    heard: Instant,
    told: Option<Answer>,
}

#[derive(Default)]
struct Heard(HashMap<Name, Partly>);

impl Heard {
    fn take_in(&mut self, from: Ipv4Addr, packet: &[u8], now: Instant, tell: &mut impl FnMut(News)) {
        for record in records(packet).unwrap_or_default() {
            let name = if let Data::Points(to) = &record.data { to } else { &record.name };
            let Some(service) = Service::ALL.into_iter().find(|s| name.len() == 4 && name[1..] == s.labels()) else { continue };
            if matches!(record.data, Data::Points(_)) && record.name != service.labels() {
                continue;
            }
            let name = name.clone();
            // The first to have a name keeps it, until it is gone.
            if self.0.get(&name).is_some_and(|p| p.from != from) {
                continue;
            }
            if record.over {
                if self.0.remove(&name).is_some_and(|p| p.told.is_some()) {
                    tell(News::Gone { name: name[0].clone() });
                }
                continue;
            }
            if self.0.len() >= MOST && !self.0.contains_key(&name) {
                continue;
            }
            let one = self.0.entry(name.clone()).or_insert(Partly { from, port: None, says: None, heard: now, told: None });
            one.heard = now;
            match record.data {
                Data::Points(_) => {}
                Data::Port(port) => one.port = Some(port).filter(|p| *p > 0),
                Data::Says(says) => one.says = Some(says),
            }
            if let (Some(port), Some(says)) = (one.port, &one.says) {
                let answer = Answer { service, at: SocketAddrV4::new(from, port), says: says.clone() };
                if one.told.as_ref() != Some(&answer) {
                    one.told = Some(answer.clone());
                    tell(News::Here { name: name[0].clone(), answer });
                }
            }
        }
    }

    fn let_go(&mut self, now: Instant, tell: &mut impl FnMut(News)) {
        self.0.retain(|name, one| {
            let stays = now.duration_since(one.heard) < STAYS;
            if !stays && one.told.is_some() {
                tell(News::Gone { name: name[0].clone() });
            }
            stays
        });
    }

    /// Those that didn't say all of themselves at once.
    fn unfinished(&self) -> Vec<(Vec<&str>, u16)> {
        self.0
            .iter()
            .filter(|(_, one)| one.told.is_none())
            .take(8)
            .flat_map(|(name, _)| [SRV, TXT].map(|kind| (name.iter().map(String::as_str).collect(), kind)))
            .collect()
    }
}

/// Asks through one network card. The answer comes straight back to it, without anyone else having to hear it.
fn mouth(card: &Card, group: SocketAddrV4) -> std::io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_nonblocking(true)?;
    if group.ip().is_multicast() {
        socket.set_multicast_if_v4(&card.address)?;
        socket.set_multicast_ttl_v4(255)?;
    }
    socket.bind(&SocketAddrV4::new(card.address, 0).into())?;
    UdpSocket::from_std(socket.into())
}

/// Hears what is said to everyone, which many firewalls let through where they stop an answer meant for one. It takes only
/// that, so whatever else answers such questions on this computer goes on hearing its own.
fn ear(cards: &[Card], group: SocketAddrV4) -> std::io::Result<Socket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_nonblocking(true)?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    // Windows doesn't take the address of a group here.
    let at = if cfg!(windows) { Ipv4Addr::UNSPECIFIED } else { *group.ip() };
    socket.bind(&SocketAddrV4::new(at, group.port()).into())?;
    socket.set_multicast_ttl_v4(255)?;
    let mut joined = Err(std::io::ErrorKind::NotFound.into());
    for card in cards {
        joined = joined.or(socket.join_multicast_v4(group.ip(), &card.address));
    }
    joined.map(|()| socket)
}

/// Searches through `cards` until it is dropped, which closes all it had open. Only what comes from the network of one of
/// them counts. It ends only when none of them can be used.
pub async fn search(cards: &[Card], group: SocketAddrV4, mut tell: impl FnMut(News)) -> std::io::Result<()> {
    let mut sockets: Vec<UdpSocket> = cards.iter().filter_map(|card| mouth(card, group).ok()).collect();
    if sockets.is_empty() {
        return Err(std::io::ErrorKind::AddrNotAvailable.into());
    }
    let shared =
        if group.ip().is_multicast() { ear(cards, group).ok().and_then(|s| Some((s.try_clone().ok()?, UdpSocket::from_std(s.into()).ok()?))) } else { None };
    let knob = shared.map(|(knob, socket)| {
        sockets.push(socket);
        knob
    });
    let alone = sockets.len() - usize::from(knob.is_some());
    let (began, mut round) = (Instant::now(), 0usize);
    let mut heard = Heard::default();
    let (mut counted_from, mut messages) = (began, 0);
    let mut buffer = vec![0u8; 9_000];
    let services: Vec<(Vec<&str>, u16)> = Service::ALL.map(|s| (s.labels().to_vec(), PTR)).to_vec();
    loop {
        let after = ROUNDS.get(round).copied().unwrap_or(ROUNDS[3] + EVERY * (round.saturating_sub(3)) as u64);
        tokio::select! {
            _ = tokio::time::sleep_until(began + Duration::from_secs(after)) => {
                round += 1;
                heard.let_go(Instant::now(), &mut tell);
                let asked = [services.clone(), heard.unfinished()].concat();
                for socket in &sockets[..alone] {
                    let _ = socket.send_to(&question(&asked, true), group).await;
                }
                if let (Some(knob), Some(socket)) = (&knob, sockets.get(alone)) {
                    for card in cards {
                        if knob.set_multicast_if_v4(&card.address).is_ok() {
                            let _ = socket.send_to(&question(&asked, false), group).await;
                        }
                    }
                }
            }
            (length, from) = next(&sockets, &mut buffer) => {
                let now = Instant::now();
                if now.duration_since(counted_from) > Duration::from_secs(10) {
                    (counted_from, messages) = (now, 0);
                }
                messages += 1;
                let SocketAddr::V4(from) = from else { continue };
                if messages <= MESSAGES && cards.iter().any(|card| card.reaches(*from.ip())) {
                    let before = heard.0.len();
                    heard.take_in(*from.ip(), &buffer[..length], now, &mut tell);
                    // One that only gave its name is asked for the rest at once.
                    let rest = heard.unfinished();
                    if heard.0.len() > before && !rest.is_empty() {
                        for socket in &sockets[..alone] {
                            let _ = socket.send_to(&question(&rest, true), group).await;
                        }
                    }
                }
            }
        }
    }
}

/// The next message on any of `sockets`. A broken one is only passed over.
async fn next(sockets: &[UdpSocket], buffer: &mut [u8]) -> (usize, SocketAddr) {
    std::future::poll_fn(|cx| {
        for socket in sockets {
            // A few errors in a row, such as a port nobody listens at, and then the next one has its turn.
            for _ in 0..4 {
                let mut room = tokio::io::ReadBuf::new(buffer);
                match socket.poll_recv_from(cx, &mut room) {
                    Poll::Ready(Ok(from)) => return Poll::Ready((room.filled().len(), from)),
                    Poll::Ready(Err(_)) => {}
                    Poll::Pending => break,
                }
            }
        }
        Poll::Pending
    })
    .await
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn name(out: &mut Vec<u8>, parts: &[&str]) {
        for part in parts {
            out.push(part.len() as u8);
            out.extend_from_slice(part.as_bytes());
        }
        out.push(0);
    }

    fn record(out: &mut Vec<u8>, of: &[&str], kind: u16, ttl: u32, body: &[u8]) {
        name(out, of);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&0x8001u16.to_be_bytes());
        out.extend_from_slice(&ttl.to_be_bytes());
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(body);
    }

    /// An answer as a device gives it: all of `parts`, of `p`ointer, `s`ervice and `t`ext.
    pub fn answer(service: Service, called: &str, port: u16, says: &[&str], ttl: u32, parts: &str) -> Vec<u8> {
        let kind = service.labels();
        let whole = [called, kind[0], kind[1], kind[2]];
        let mut out = vec![0, 0, 0x84, 0, 0, 0, 0, parts.len() as u8, 0, 0, 0, 0];
        for part in parts.chars() {
            let mut body = Vec::new();
            match part {
                'p' => {
                    name(&mut body, &whole);
                    record(&mut out, &kind, PTR, ttl, &body);
                }
                's' => {
                    body.extend_from_slice(&[0, 0, 0, 0]);
                    body.extend_from_slice(&port.to_be_bytes());
                    name(&mut body, &["elsewhere", "local"]);
                    record(&mut out, &whole, SRV, ttl, &body);
                }
                _ => {
                    says.iter().for_each(|one| {
                        body.push(one.len() as u8);
                        body.extend_from_slice(one.as_bytes());
                    });
                    record(&mut out, &whole, TXT, ttl, &body);
                }
            }
        }
        out
    }

    const HOST: Ipv4Addr = Ipv4Addr::new(192, 168, 7, 5);

    fn told(heard: &mut Heard, from: Ipv4Addr, packet: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        heard.take_in(from, packet, Instant::now(), &mut |news| {
            out.push(match news {
                News::Here { name, answer } => format!("{name} {} {}", answer.at, answer.says.get("fn").cloned().unwrap_or_default()),
                News::Gone { name } => format!("-{name}"),
            });
        });
        out
    }

    #[tokio::test]
    async fn a_device_is_told_of_once_where_its_answer_came_from() {
        let mut heard = Heard::default();
        let all = answer(Service::Cast, "TV-1", 8009, &["fn=Living room", "fn=Other", "id=ab"], 120, "pst");
        // It names another host, which counts for nothing.
        assert_eq!(told(&mut heard, HOST, &all), ["tv-1 192.168.7.5:8009 Living room"]);
        assert!(told(&mut heard, HOST, &all).is_empty());
        // Another one can't take its name, nor send it away.
        let other = Ipv4Addr::new(192, 168, 7, 6);
        assert!(told(&mut heard, other, &answer(Service::Cast, "TV-1", 1, &["fn=Me"], 120, "pst")).is_empty());
        assert!(told(&mut heard, other, &answer(Service::Cast, "TV-1", 1, &[], 0, "p")).is_empty());
        assert_eq!(told(&mut heard, HOST, &answer(Service::Cast, "TV-1", 1, &[], 0, "p")), ["-tv-1"]);
    }

    #[tokio::test]
    async fn one_that_answers_in_parts_is_asked_for_the_rest() {
        let mut heard = Heard::default();
        assert!(told(&mut heard, HOST, &answer(Service::Connect, "S", 80, &["cpath=/zc"], 120, "p")).is_empty());
        assert_eq!(heard.unfinished(), [(vec!["s", "_spotify-connect", "_tcp", "local"], SRV), (vec!["s", "_spotify-connect", "_tcp", "local"], TXT)]);
        assert!(told(&mut heard, HOST, &answer(Service::Connect, "S", 80, &["CPath=/zc"], 120, "t")).is_empty());
        assert_eq!(told(&mut heard, HOST, &answer(Service::Connect, "S", 80, &[], 120, "s")).len(), 1);
        assert!(heard.unfinished().is_empty());
    }

    #[tokio::test]
    async fn broken_and_endless_messages_do_no_harm() {
        let mut heard = Heard::default();
        let good = answer(Service::Cast, "TV", 8009, &["fn=A", "id=b"], 120, "pst");
        for cut in 0..good.len() {
            told(&mut heard, HOST, &good[..cut]);
        }
        let mut loops = good.clone();
        loops[12..14].copy_from_slice(&[0xc0, 12]);
        assert_eq!(records(&loops), None);
        for at in 0..good.len() {
            for with in [0, 0x3f, 0xc0, 0xff] {
                let mut bad = good.clone();
                bad[at] = with;
                let _ = records(&bad);
            }
        }
        // A question isn't an answer.
        assert_eq!(records(&question(&[(vec!["a", "local"], PTR)], true)), None);
        let mut heard = Heard::default();
        (0..200).for_each(|i| drop(told(&mut heard, HOST, &answer(Service::Cast, &format!("d{i}"), 1, &["a=b"], 120, "pst"))));
        assert_eq!(heard.0.len(), MOST);
    }

    #[tokio::test]
    async fn one_that_is_silent_for_long_is_let_go() {
        let mut heard = Heard::default();
        told(&mut heard, HOST, &answer(Service::Cast, "TV", 8009, &["fn=A"], 120, "pst"));
        let mut gone = 0;
        heard.let_go(Instant::now() + STAYS / 2, &mut |_| gone += 1);
        assert_eq!(gone, 0);
        heard.let_go(Instant::now() + STAYS * 2, &mut |_| gone += 1);
        assert_eq!((gone, heard.0.len()), (1, 0));
    }
}
