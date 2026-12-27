//! Starting Spotify on a Google Cast device: a TV, a Chromecast or a speaker. The way is the one that open clients such as
//! pychromecast and SpotifyPlus worked out. Google's own part starts Spotify's program there, and Spotify then makes a token
//! for that program alone, good for a short while. Nothing else is handed over.
//!
//! Cast devices make their own certificates, so the line to one is locked but doesn't prove who is at its end. It gets
//! no more than such a token, and only when it is picked.

use std::net::SocketAddrV4;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_rustls::rustls::{self, client::danger, pki_types};

use super::{Gone, code_word, safe_id};
use crate::library::{Fail, hex};
use crate::lock;

/// Spotify's program for Cast devices, and what it is spoken to under.
const SPOTIFY: &str = "CC32E753";
const TALK: &str = "urn:x-cast:com.spotify.chromecast.secure.v1";

const CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
const HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
const RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
const DEVICE: &str = "receiver-0";
const US: &str = "sender-sanguine";

/// The most one message may be, as Google says, and how many are listened to.
const BIGGEST: usize = 64 << 10;
const MESSAGES: usize = 200;

/// How often a kept line gives a sign of life, and how long the device may be quiet.
const SIGN: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_secs(30);

/// What Spotify calls the Cast device `name`: its apps work it out like this, so all of them say the same.
pub fn device_id(name: &str) -> String {
    hex(&super::md5(name.as_bytes()))
}

struct Line<S> {
    stream: S,
    left: usize,
}

/// A line to Spotify's program on a device. While nothing plays there, the program ends once nobody holds one.
pub struct Held {
    stream: Box<dyn Both>,
    program: String,
}

pub trait Both: AsyncRead + AsyncWrite + Unpin + Send {}
impl<S: AsyncRead + AsyncWrite + Unpin + Send> Both for S {}

impl Held {
    /// Holds the line for as long as it is `needed`. Answers why it ended before that, if it did.
    pub async fn keep(self, needed: impl Fn() -> bool) -> Option<Fail> {
        let (hears, says) = tokio::io::split(self.stream);
        let (tell, mut told) = tokio::sync::mpsc::unbounded_channel();
        let program = &self.program;
        // A message is read to its end, so this isn't dropped between two turns.
        let hearing = async move {
            let mut line = Line { stream: hears, left: usize::MAX };
            loop {
                let heard = tokio::time::timeout(QUIET, line.next()).await.map_err(|_| "it went quiet")??;
                if heard.about == HEARTBEAT && heard.said["type"] == "PING" {
                    let _ = tell.send(heard.from);
                } else if heard.about == CONNECTION && heard.said["type"] == "CLOSE" {
                    return Err::<(), Fail>("it closed the line".into());
                } else if heard.about == RECEIVER && heard.said["type"] == "RECEIVER_STATUS" {
                    let apps = heard.said["status"]["applications"].as_array();
                    if !apps.is_some_and(|all| all.iter().any(|app| app["transportId"] == program.as_str())) {
                        return Err("Spotify there ended".into());
                    }
                }
            }
        };
        tokio::pin!(hearing);
        let mut line = Line { stream: says, left: 0 };
        let mut sign = tokio::time::interval(SIGN);
        loop {
            let said = tokio::select! {
                ended = &mut hearing => return ended.err(),
                Some(to) = told.recv() => line.say(&to, HEARTBEAT, json!({ "type": "PONG" })).await,
                _ = sign.tick() => {
                    if !needed() {
                        return None;
                    }
                    line.say(DEVICE, HEARTBEAT, json!({ "type": "PING" })).await
                }
            };
            if let Err(e) = said {
                return Some(e);
            }
        }
    }
}

/// How far it got, for the log.
type Step = Mutex<&'static str>;
const REACHING: &str = "reaching it";
const LOCKING: &str = "locking the line to it";

struct Heard {
    from: String,
    about: String,
    said: Value,
}

impl<S: AsyncWrite + Unpin> Line<S> {
    async fn say(&mut self, to: &str, about: &str, what: Value) -> Result<(), Fail> {
        self.say_as(US, to, about, what).await
    }

    async fn say_as(&mut self, from: &str, to: &str, about: &str, what: Value) -> Result<(), Fail> {
        let mut out = vec![0, 0, 0, 0, 0x08, 0];
        for (field, text) in [(2u8, from), (3, to), (4, about)] {
            put(&mut out, field, text);
        }
        out.extend([0x28, 0]);
        put(&mut out, 6, &what.to_string());
        let length = u32::try_from(out.len() - 4)?;
        out[..4].copy_from_slice(&length.to_be_bytes());
        self.stream.write_all(&out).await?;
        Ok(self.stream.flush().await?)
    }
}

impl<S: AsyncRead + Unpin> Line<S> {
    /// The next message that can be read.
    async fn next(&mut self) -> Result<Heard, Fail> {
        loop {
            self.left = self.left.checked_sub(1).ok_or("it said too much")?;
            let length = self.stream.read_u32().await? as usize;
            if length > BIGGEST {
                return Err("its message was too long".into());
            }
            let mut body = vec![0; length];
            self.stream.read_exact(&mut body).await?;
            if let Some(heard) = read(&body) {
                return Ok(heard);
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Line<S> {
    /// The next message that isn't only a sign of life, which is answered.
    async fn hear(&mut self) -> Result<Heard, Fail> {
        loop {
            let heard = self.next().await?;
            if heard.about == HEARTBEAT && heard.said["type"] == "PING" {
                self.say(&heard.from, HEARTBEAT, json!({ "type": "PONG" })).await?;
            } else {
                return Ok(heard);
            }
        }
    }
}

fn put(out: &mut Vec<u8>, field: u8, text: &str) {
    out.push(field << 3 | 2);
    let mut n = text.len();
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
    out.extend_from_slice(text.as_bytes());
}

fn read(body: &[u8]) -> Option<Heard> {
    let mut input = protobuf::CodedInputStream::from_bytes(body);
    let (mut from, mut about, mut said) = Default::default();
    while let Some(tag) = input.read_raw_tag_or_eof().ok()? {
        match (tag >> 3, tag & 7) {
            (2, 2) => from = input.read_string().ok()?,
            (4, 2) => about = input.read_string().ok()?,
            (6, 2) => said = serde_json::from_str(&input.read_string().ok()?).ok()?,
            (_, 0) => drop(input.read_raw_varint64().ok()?),
            (_, 2) => drop(input.read_bytes().ok()?),
            _ => return None,
        }
    }
    Some(Heard { from, about, said })
}

/// What is known of the device beforehand.
pub struct Target<'a> {
    pub name: &'a str,
    pub model: &'a str,
    /// Whether it is a group of speakers.
    pub group: bool,
}

/// Starts Spotify at the other end of `stream` and logs it in with what `made_for` gives for a program and a device. Answers
/// what Spotify calls the device, and the line to it.
async fn start<S, F>(stream: S, target: &Target<'_>, user: &str, step: &Step, made_for: impl Fn(String, String) -> F) -> Result<(String, Held), Fail>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    F: Future<Output = Result<String, Fail>>,
{
    let mut line = Line { stream, left: MESSAGES };
    *lock(step) = "starting Spotify";
    line.say(DEVICE, CONNECTION, json!({ "type": "CONNECT" })).await?;
    line.say(DEVICE, RECEIVER, json!({ "type": "LAUNCH", "appId": SPOTIFY, "requestId": 1 })).await?;
    let program = loop {
        let heard = line.hear().await?;
        if heard.about != RECEIVER {
            continue;
        }
        if let Some("LAUNCH_ERROR" | "INVALID_REQUEST") = heard.said["type"].as_str() {
            return Err(format!("refused, {}", code_word(&heard.said["reason"])).into());
        }
        let apps = heard.said["status"]["applications"].as_array();
        // It is there before it can be spoken to.
        let ready = |app: &&Value| app["appId"] == SPOTIFY && app["namespaces"].as_array().is_some_and(|all| all.iter().any(|n| n["name"] == TALK));
        if let Some(at) = apps.and_then(|all| all.iter().find(ready)).and_then(|app| app["transportId"].as_str()) {
            break at.to_string();
        }
    };
    line.say(&program, CONNECTION, json!({ "type": "CONNECT" })).await?;
    if target.group {
        // Its speakers have to find each other first.
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    *lock(step) = "asking Spotify there who it is";
    let turn = crate::others::random_name()?;
    let who = json!({ "type": "getInfo", "payload": { "brandDisplayName": "Google", "modelDisplayName": target.model, "remoteName": target.name, "deviceID": device_id(target.name), "deviceAPI_isGroup": target.group, "interactionIDs": [turn] } });
    line.say(&program, TALK, who).await?;
    loop {
        let heard = line.hear().await?;
        if heard.from != program {
            continue;
        }
        if heard.about == CONNECTION && heard.said["type"] == "CLOSE" {
            return Err("Spotify there ended".into());
        }
        if heard.about != TALK {
            continue;
        }
        let said = &heard.said["payload"];
        match heard.said["type"].as_str() {
            Some("getInfoResponse") => {
                let (device, client) = (said["deviceID"].as_str().and_then(safe_id), said["clientID"].as_str().and_then(safe_id));
                let (Some(device), Some(client)) = (device, client) else { return Err("it didn't say who it is".into()) };
                if device != device_id(target.name) {
                    return Err(Gone("it says it is another device".into()).into());
                }
                *lock(step) = "having Spotify make a token for it";
                let made = made_for(client, device).await?;
                *lock(step) = "handing it the token";
                let hashed = hex(&Sha1::digest(user));
                line.say(
                    &program,
                    TALK,
                    json!({ "type": "addUser", "payload": { "interactionIDs": [turn], "hashedUserName": hashed, "tokenType": "accesstoken", "blob": made } }),
                )
                .await?;
            }
            Some("addUserResponse") => return Ok((device_id(target.name), Held { stream: Box::new(line.stream), program })),
            Some("getInfoError" | "addUserError") => {
                let number = |name: &str| said[name].as_i64().unwrap_or(0);
                return Err(format!("refused, {}, status {}, error {}", code_word(&said["statusString"]), number("status"), number("spotifyError")).into());
            }
            _ => {}
        }
    }
}

/// The same with the device at `at`. All of it takes no longer than 25 seconds.
pub async fn log_in<F: Future<Output = Result<String, Fail>>>(
    at: SocketAddrV4,
    target: Target<'_>,
    user: &str,
    made_for: impl Fn(String, String) -> F,
) -> Result<(String, Held), Fail> {
    let step = Step::new(REACHING);
    let all = async {
        let stream = tokio::time::timeout(Duration::from_secs(4), tokio::net::TcpStream::connect(at)).await.map_err(|_| "it didn't answer")??;
        *lock(&step) = LOCKING;
        // As the rest of the program has it, whose libraries all go by that too.
        #[allow(deprecated)]
        let config = rustls::ClientConfig::builder().dangerous().with_custom_certificate_verifier(Arc::new(AnyDevice)).with_no_client_auth();
        let name = pki_types::ServerName::IpAddress(std::net::IpAddr::V4(*at.ip()).into());
        let stream = tokio_rustls::TlsConnector::from(Arc::new(config)).connect(name, stream).await.map_err(|e| format!("{:?}", e.kind()))?;
        start(stream, &target, user, &step, made_for).await
    };
    let done = tokio::time::timeout(Duration::from_secs(25), all).await.unwrap_or_else(|_| Err("it took too long".into()));
    done.map_err(|e| {
        let step = *lock(&step);
        let said = format!("a Cast device, {step}: {e}");
        // Nobody is there, or not one of these.
        if e.is::<Gone>() || [REACHING, LOCKING].contains(&step) { Gone(said).into() } else { said.into() }
    })
}

/// Takes any certificate, for a line to a device of the home network and nothing else.
#[derive(Debug)]
struct AnyDevice;

impl danger::ServerCertVerifier for AnyDevice {
    fn verify_server_cert(
        &self,
        _: &pki_types::CertificateDer<'_>,
        _: &[pki_types::CertificateDer<'_>],
        _: &pki_types::ServerName<'_>,
        _: &[u8],
        _: pki_types::UnixTime,
    ) -> Result<danger::ServerCertVerified, rustls::Error> {
        Ok(danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<danger::HandshakeSignatureValid, rustls::Error> {
        Ok(danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<danger::HandshakeSignatureValid, rustls::Error> {
        Ok(danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        use rustls::SignatureScheme as Way;
        vec![
            Way::RSA_PSS_SHA256,
            Way::RSA_PSS_SHA384,
            Way::RSA_PSS_SHA512,
            Way::RSA_PKCS1_SHA256,
            Way::RSA_PKCS1_SHA384,
            Way::RSA_PKCS1_SHA512,
            Way::ECDSA_NISTP256_SHA256,
            Way::ECDSA_NISTP384_SHA384,
            Way::ED25519,
        ]
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A Cast device that isn't one: it does as a Chromecast does, over any line. `log` has the tokens it was given.
    async fn receiver<S: AsyncRead + AsyncWrite + Unpin>(stream: S, log: Arc<Mutex<Vec<String>>>, how: &'static str) -> Result<(), Fail> {
        let mut line = Line { stream, left: 100 };
        let status = |apps: Value| json!({ "type": "RECEIVER_STATUS", "requestId": 1, "status": { "applications": apps } });
        loop {
            let heard = line.hear().await?;
            match heard.said["type"].as_str().unwrap_or_default() {
                "LAUNCH" => {
                    if how == "no spotify" {
                        line.say(US, RECEIVER, json!({ "type": "LAUNCH_ERROR", "reason": "NOT_FOUND" })).await?;
                        continue;
                    }
                    line.say(US, HEARTBEAT, json!({ "type": "PING" })).await?;
                    line.say(US, RECEIVER, status(json!([{ "appId": "E8C28D3C", "transportId": "idle" }]))).await?;
                    line.say(US, RECEIVER, status(json!([{ "appId": SPOTIFY, "transportId": "t-1", "namespaces": [] }]))).await?;
                    line.say(US, RECEIVER, status(json!([{ "appId": SPOTIFY, "transportId": "t-1", "namespaces": [{ "name": TALK }] }]))).await?;
                }
                "getInfo" => {
                    let id = if how == "another" { json!("ffff") } else { heard.said["payload"]["deviceID"].clone() };
                    line.say_as(
                        "t-1",
                        US,
                        TALK,
                        json!({ "type": "getInfoResponse", "payload": { "deviceID": id, "clientID": "d7df0", "tokenType": "accesstoken", "status": 101 } }),
                    )
                    .await?;
                }
                "addUser" => {
                    log.lock().unwrap().push(heard.said["payload"]["blob"].as_str().unwrap().into());
                    let (kind, status) = if how == "refuses" { ("addUserError", 303) } else { ("addUserResponse", 101) };
                    line.say_as(
                        "t-1",
                        US,
                        TALK,
                        json!({ "type": kind, "payload": { "status": status, "statusString": "ERROR-SPOTIFY-ERROR", "spotifyError": 408 } }),
                    )
                    .await?;
                }
                _ => {}
            }
        }
    }

    /// The same at an address, behind a certificate it made itself.
    #[allow(deprecated)]
    pub async fn device(at: &str, how: &'static str) -> (SocketAddrV4, Arc<Mutex<Vec<String>>>) {
        let der = |text: &str| base64::Engine::decode(&base64::engine::general_purpose::STANDARD, text).unwrap();
        let key = pki_types::PrivateKeyDer::Pkcs8(der(KEY).into());
        let config = rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(vec![der(CERTIFICATE).into()], key).unwrap();
        let door = tokio::net::TcpListener::bind(at).await.unwrap();
        let std::net::SocketAddr::V4(at) = door.local_addr().unwrap() else { unreachable!() };
        let log = Arc::new(Mutex::new(Vec::new()));
        let kept = log.clone();
        tokio::spawn(async move {
            let locks = tokio_rustls::TlsAcceptor::from(Arc::new(config));
            while let Ok((stream, _)) = door.accept().await {
                let (locks, kept) = (locks.clone(), kept.clone());
                tokio::spawn(async move {
                    if let Ok(stream) = locks.accept(stream).await {
                        let _ = receiver(stream, kept, how).await;
                    }
                });
            }
        });
        (at, log)
    }

    /// Made for this test alone, and good for nothing else.
    const CERTIFICATE: &str = "MIIBWzCCAQKgAwIBAgIUY7DqETqvogzb2PuApK2/VipOwvMwCgYIKoZIzj0EAwIwEzERMA8GA1UEAwwIc3RhbmQtaW4wIBcNMjYxMjI2MTMyOTQ1WhgPMjEyNjEyMDIxMzI5NDVaMBMxETAPBgNVBAMMCHN0YW5kLWluMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE5RnlQdE4fHBIqAv3eg8QA1TPWm9+g01uOSluUI4fHUt6ai+bS9SSOoB+4KgHJDRt6WkwDuoQgHcJK9ga9dS4XqMyMDAwHQYDVR0OBBYEFPMrjoKoBaRG04J2KELTjSjAN+RoMA8GA1UdEwEB/wQFMAMBAf8wCgYIKoZIzj0EAwIDRwAwRAIgOiFGs7QDiinJxfu8hbDAT7RaGKwQeCEcCtCVZhpuju8CIAqY3t5qlswGt0e2vRYFmrGZzkwt97Rfvmy5mJPme9cn";
    const KEY: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg3b4CUkUGU0efJ9pzvuw+MJ7bRVnyq4UeAlJ1RUs1HSOhRANCAATlGeVB0Th8cEioC/d6DxADVM9ab36DTW45KW5Qjh8dS3pqL5tL1JI6gH7gqAckNG3paTAO6hCAdwkr2Br11Lhe";

    const TV: Target = Target { name: "Living room", model: "Chromecast", group: false };

    #[tokio::test]
    async fn spotify_starts_there_with_a_token_made_for_it() {
        let (at, log) = device("127.0.0.1:0", "").await;
        let (id, _line) = log_in(at, TV, "ann", |client, device| async move { Ok(format!("for {client} on {device}")) }).await.unwrap();
        assert_eq!(id, device_id("Living room"));
        assert_eq!(*log.lock().unwrap(), [format!("for d7df0 on {id}")]);
    }

    #[tokio::test]
    async fn one_that_does_not_play_along_gets_nothing_or_says_so() {
        for (how, given, said) in [
            ("no spotify", 0, "a Cast device, starting Spotify: refused, NOT_FOUND"),
            ("another", 0, "a Cast device, asking Spotify there who it is: it says it is another device"),
            ("refuses", 1, "a Cast device, handing it the token: refused, ERROR-SPOTIFY-ERROR, status 303, error 408"),
        ] {
            let (at, log) = device("127.0.0.1:0", how).await;
            let refused = log_in(at, TV, "ann", |_, _| async { Ok("t".into()) }).await.err().unwrap().to_string();
            assert_eq!(refused, said, "{how}");
            assert_eq!(log.lock().unwrap().len(), given, "{how}");
        }
        // Without a token nothing is sent.
        let (at, log) = device("127.0.0.1:0", "").await;
        assert!(log_in(at, TV, "ann", |_, _| async { Err("no".into()) }).await.is_err() && log.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn the_line_is_held_until_it_is_not_needed_or_spotify_ends_there() {
        for (last, why) in [
            (None, None),
            (Some(json!({ "type": "RECEIVER_STATUS", "status": { "applications": [{ "appId": "idle", "transportId": "x" }] } })), Some("Spotify there ended")),
        ] {
            let (mine, theirs) = tokio::io::duplex(1 << 16);
            let signs = Arc::new(Mutex::new(Vec::new()));
            let kept = signs.clone();
            tokio::spawn(async move {
                let mut line = Line { stream: theirs, left: 1000 };
                line.say(US, RECEIVER, json!({ "type": "RECEIVER_STATUS", "status": { "applications": [{ "appId": SPOTIFY, "transportId": "t-1" }] } }))
                    .await
                    .unwrap();
                line.say(US, HEARTBEAT, json!({ "type": "PING" })).await.unwrap();
                while let Ok(heard) = line.next().await {
                    kept.lock().unwrap().push(heard.said["type"].as_str().unwrap().to_string());
                    if heard.said["type"] == "PING" {
                        line.say(US, HEARTBEAT, json!({ "type": "PONG" })).await.unwrap();
                    }
                    if kept.lock().unwrap().len() == 5
                        && let Some(last) = &last
                    {
                        line.say(US, RECEIVER, last.clone()).await.unwrap();
                    }
                }
            });
            let began = tokio::time::Instant::now();
            let ended = Held { stream: Box::new(mine), program: "t-1".into() }.keep(|| began.elapsed() < Duration::from_secs(60)).await;
            assert_eq!(ended.map(|e| e.to_string()).as_deref(), why);
            let signs = signs.lock().unwrap();
            assert!(signs.contains(&"PONG".to_string()) && signs.iter().filter(|s| *s == "PING").count() >= 3);
            assert_eq!(began.elapsed() >= Duration::from_secs(60), why.is_none());
        }
    }

    #[tokio::test]
    async fn too_long_a_message_and_too_many_end_it() {
        for noise in [vec![0xff; 64], [0u8, 0, 0, 2, 0x08, 0].repeat(300)] {
            let (mine, mut theirs) = tokio::io::duplex(1 << 16);
            tokio::spawn(async move {
                let _ = theirs.write_all(&noise).await;
                std::future::pending::<()>().await;
            });
            let ended = tokio::time::timeout(Duration::from_secs(2), start(mine, &TV, "ann", &Step::default(), |_, _| async { Ok(String::new()) })).await;
            assert!(ended.is_ok_and(|r| r.is_err()));
        }
    }
}
