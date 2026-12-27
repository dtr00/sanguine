//! Logging a speaker with Spotify Connect in, over its own small web page. Spotify describes the way for those who make such
//! speakers ("ZeroConf API"), and librespot's `discovery` is the other side of it.
//!
//! Most take a token or a code that Spotify makes for them alone. Older ones only take the login itself, the one that is
//! kept on this computer, locked so that only that speaker can read it. The password is in neither: this app never has it.

use std::net::SocketAddrV4;
use std::time::Duration;

use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use hmac::{Hmac, Mac};
use librespot_core::authentication::Credentials;
use librespot_core::diffie_hellman::DhLocalKeys;
use protobuf::Enum;
use serde_json::Value;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::{plain, safe_id};
use crate::library::{Fail, percent};

/// The most a speaker may answer.
const BIGGEST: usize = 64 << 10;

/// The version of these questions that Spotify's own app had when they were worked out.
const VERSION: &str = "2.10.0";

/// What a speaker takes for a login.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Takes {
    /// The login itself, locked for it.
    Login,
    /// A token, or a code, that Spotify makes for it.
    Token,
    Code,
    /// A code for another copy of Soloist.
    Soloist,
    /// Something this app doesn't know.
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub device: String,
    pub name: String,
    pub kind: &'static str,
    pub takes: Takes,
    pub client: String,
    key: String,
    /// Whether it has yet to make a key, which it does when it is first asked to log someone in.
    asleep: bool,
    pub challenge: String,
}

/// Where a speaker's page is, as it says in its answer to everyone. Only a plain path counts.
pub fn path(says: Option<&String>) -> Option<String> {
    let path = says.map_or("/", String::as_str);
    let fine = path.starts_with('/') && path.len() <= 128 && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_-.~".contains(&b)) && !path.contains("..");
    fine.then(|| path.to_string())
}

/// Asks a speaker for one page. Nothing but an answer from it itself counts: another address it may name isn't followed.
async fn ask(at: SocketAddrV4, head: &str, body: &str, seconds: u64) -> Result<Value, Fail> {
    let talk = async {
        let mut stream = tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(at)).await.map_err(|_| "it didn't answer")??;
        let ask = format!(
            "{head} HTTP/1.1\r\nHost: {at}\r\nUser-Agent: Sanguine\r\nAccept: application/json\r\nConnection: close\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(ask.as_bytes()).await?;
        let mut held = Vec::new();
        loop {
            let over = stream.read_buf(&mut held).await? == 0;
            if let Some(page) = page(&held, over)? {
                return Ok::<_, Fail>(page);
            }
            if over || held.len() > BIGGEST {
                return Err("its answer was cut off or too long".into());
            }
        }
    };
    let page = tokio::time::timeout(Duration::from_secs(seconds), talk).await.map_err(|_| "it took too long")??;
    serde_json::from_slice(&page).map_err(|_| "its answer couldn't be read".into())
}

/// The page in what was `held` so far, once it is whole. `over` when no more comes.
fn page(held: &[u8], over: bool) -> Result<Option<Vec<u8>>, Fail> {
    let Some(end) = held.windows(4).position(|w| w == b"\r\n\r\n") else { return Ok(None) };
    let head = String::from_utf8_lossy(&held[..end]).to_ascii_lowercase();
    let status = head.split_whitespace().nth(1).unwrap_or_default();
    if !status.starts_with('2') {
        return Err(format!("it answered {}", status.chars().filter(char::is_ascii_digit).take(3).collect::<String>()).into());
    }
    let says = |name: &str| head.lines().filter_map(|l| l.split_once(':')).find(|(n, _)| n.trim() == name).map(|(_, v)| v.trim().to_string());
    let body = &held[end + 4..];
    if says("transfer-encoding").is_some_and(|how| how.contains("chunked")) {
        return Ok(joined(body));
    }
    match says("content-length").and_then(|n| n.parse::<usize>().ok()) {
        Some(n) => Ok(body.get(..n).map(<[u8]>::to_vec)),
        None => Ok(over.then(|| body.to_vec())),
    }
}

/// A page that comes in pieces, each after its length. Nothing until the last one is there.
fn joined(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line = body.windows(2).position(|w| w == b"\r\n")?;
        let size = std::str::from_utf8(&body[..line]).ok()?.split(';').next()?.trim();
        let size = usize::from_str_radix(size, 16).ok().filter(|n| *n <= BIGGEST)?;
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(body.get(line + 2..line + 2 + size)?);
        body = body.get(line + 4 + size..)?;
    }
}

/// What a speaker says of itself. Reading it changes nothing there.
pub async fn info(at: SocketAddrV4, path: &str) -> Result<Info, Fail> {
    read(&ask(at, &format!("GET {path}?action=getInfo&version={VERSION}"), "", 6).await?).ok_or_else(|| "it didn't say what it is".into())
}

fn read(said: &Value) -> Option<Info> {
    let text = |name: &str| said[name].as_str().unwrap_or_default();
    let device = safe_id(text("deviceID"))?;
    // One that stands for several rooms has their names instead of its own.
    let name = [text("remoteName"), said["aliases"][0]["name"].as_str().unwrap_or_default(), text("modelDisplayName"), text("brandDisplayName")]
        .into_iter()
        .find(|n| !n.trim().is_empty())
        .unwrap_or_default();
    let kind = match text("deviceType").to_ascii_uppercase().as_str() {
        "COMPUTER" => "computer",
        "SMARTPHONE" => "phone",
        "TABLET" => "tablet",
        "TV" | "STB" | "CAST_VIDEO" => "tv",
        "GAME_CONSOLE" => "console",
        "AUTOMOBILE" => "car",
        _ => "speaker",
    };
    let client = text("clientID").to_string();
    let named = !client.is_empty() && client.len() <= 64 && client.bytes().all(|b| b.is_ascii_alphanumeric());
    let challenge = text("authInfo").to_string();
    let takes = match text("tokenType") {
        _ if !challenge.is_empty() => Takes::Soloist,
        "" | "default" => Takes::Login,
        "accesstoken" if named => Takes::Token,
        "authorization_code" if named => Takes::Code,
        _ => Takes::Unknown,
    };
    let key = text("publicKey").to_string();
    let asleep = text("availability") == "NOT-LOADED" && BASE64.decode(&key).is_ok_and(|k| k == b"INVALID");
    Some(Info { device, name: plain(name), kind, takes, client, key, asleep, challenge })
}

/// Has the speaker take `blob`, which is what it `takes`, for the account `user`. `key` is ours, or empty where nothing is locked.
async fn add(at: SocketAddrV4, path: &str, user: &str, us: &str, takes: Takes, key: &str, blob: &str) -> Result<(), Fail> {
    let (kind, version) = match takes {
        Takes::Token => ("accesstoken", VERSION),
        Takes::Code => ("authorization_code", VERSION),
        Takes::Soloist => ("auth_token", "2.13.0"),
        _ => ("default", VERSION),
    };
    let fields = [
        ("action", "addUser"),
        ("version", version),
        ("tokenType", kind),
        ("clientKey", key),
        ("loginId", user),
        ("userName", user),
        ("blob", blob),
        ("deviceName", "Sanguine"),
        ("deviceId", us),
    ];
    let body = fields.map(|(name, value)| format!("{name}={}", percent(value))).join("&");
    // Its answer comes once it has logged in, which takes it a while.
    let said = ask(at, &format!("POST {path}"), &body, 30).await?;
    match said["status"].as_i64() {
        Some(101) => Ok(()),
        other => Err(format!("it refused the login ({})", other.unwrap_or(0)).into()),
    }
}

/// Logs the speaker in with what Spotify made for it.
pub async fn hand_over(at: SocketAddrV4, path: &str, info: &Info, user: &str, us: &str, made: &str) -> Result<(), Fail> {
    let key = if info.takes == Takes::Token { info.client.as_str() } else { "" };
    add(at, path, user, us, info.takes, key, made).await
}

/// Logs the speaker in with the login itself, locked for it.
pub async fn hand_login(at: SocketAddrV4, path: &str, mut info: Info, login: &Credentials, us: &str) -> Result<(), Fail> {
    let user = login.username.clone().ok_or("the login has no name")?;
    if info.asleep {
        // Asked with nothing in it, it wakes up and makes its key.
        let _ = add(at, path, &user, us, Takes::Login, "", "").await;
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let now = self::info(at, path).await?;
            if now.device != info.device {
                return Err("another device answers there now".into());
            }
            info = now;
            if !info.asleep {
                break;
            }
        }
    }
    let theirs = BASE64.decode(&info.key).ok().filter(|k| (32..=96).contains(&k.len())).ok_or("it has no key to lock the login with")?;
    let ours = DhLocalKeys::random(&mut rand::rng());
    let mut start = [0u8; 16];
    getrandom::fill(&mut start).map_err(|_| "no random numbers")?;
    let blob = locked(&kept_for(login, &user, &info.device), &ours.shared_secret(&theirs), &start);
    add(at, path, &user, us, Takes::Login, &BASE64.encode(ours.public_key()), &blob).await
}

/// The login as Spotify's players keep it: readable only for one that has this device's id.
fn kept_for(login: &Credentials, user: &str, device: &str) -> String {
    let mut out = Vec::new();
    let number = |out: &mut Vec<u8>, n: usize| if n < 0x80 { out.push(n as u8) } else { out.extend([(n & 0x7f) as u8 | 0x80, (n >> 7) as u8]) };
    out.push(b'I');
    number(&mut out, user.len());
    out.extend_from_slice(user.as_bytes());
    out.push(b'P');
    number(&mut out, login.auth_type.value() as usize);
    out.push(b'Q');
    number(&mut out, login.auth_data.len());
    out.extend_from_slice(&login.auth_data);
    let short = 16 - out.len() % 16;
    out.resize(out.len() + short, 0);
    if let Some(last) = out.last_mut() {
        *last = short as u8;
    }
    for i in 16..out.len() {
        out[i] ^= out[i - 16];
    }
    let mut key = [0u8; 24];
    pbkdf2::pbkdf2_hmac::<Sha1>(&Sha1::digest(device), user.as_bytes(), 0x100, &mut key[..20]);
    let hashed = Sha1::digest(&key[..20]);
    key[..20].copy_from_slice(&hashed);
    key[23] = 20;
    let lock = aes::Aes192::new(GenericArray::from_slice(&key));
    out.as_chunks_mut::<16>().0.iter_mut().for_each(|block| lock.encrypt_block(GenericArray::from_mut_slice(block)));
    BASE64.encode(out)
}

fn signed(key: &[u8], what: &[u8]) -> [u8; 20] {
    // It takes a key of any length.
    let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    mac.update(what);
    mac.finalize().into_bytes().into()
}

/// The same again, locked with the secret the two of us share, and signed.
fn locked(kept: &str, secret: &[u8], start: &[u8; 16]) -> String {
    let base = &Sha1::digest(secret)[..16];
    let mut out = kept.as_bytes().to_vec();
    let mut cipher = ctr::Ctr128BE::<aes::Aes128>::new(GenericArray::from_slice(&signed(base, b"encryption")[..16]), GenericArray::from_slice(start));
    cipher.apply_keystream(&mut out);
    let sum = signed(&signed(base, b"checksum"), &out);
    BASE64.encode([&start[..], &out, &sum].concat())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    /// Opens a login the way librespot's `discovery` does.
    fn opened(user: &str, blob: &str, client_key: &str, keys: &DhLocalKeys, device: &str) -> Option<Credentials> {
        let all = BASE64.decode(blob).ok()?;
        let (start, rest) = all.split_at_checked(16)?;
        let (inside, sum) = rest.split_at_checked(rest.len().checked_sub(20)?)?;
        let base = Sha1::digest(keys.shared_secret(&BASE64.decode(client_key).ok()?));
        if signed(&signed(&base[..16], b"checksum"), inside) != sum {
            return None;
        }
        let mut data = inside.to_vec();
        ctr::Ctr128BE::<aes::Aes128>::new_from_slices(&signed(&base[..16], b"encryption")[..16], start).ok()?.apply_keystream(&mut data);
        Credentials::with_blob(user, data, device).ok()
    }

    /// A speaker that isn't one. `log` has what it was given: how, and what it could read of it.
    pub async fn speaker(at: &str, says: Value) -> (SocketAddrV4, Arc<Mutex<Vec<(String, String)>>>) {
        let door = TcpListener::bind(at).await.unwrap();
        let std::net::SocketAddr::V4(at) = door.local_addr().unwrap() else { unreachable!() };
        let log = Arc::new(Mutex::new(Vec::new()));
        let kept = log.clone();
        tokio::spawn(async move {
            let keys = DhLocalKeys::random(&mut rand::rng());
            let device = says["deviceID"].as_str().unwrap().to_string();
            while let Ok((mut c, _)) = door.accept().await {
                let mut held = Vec::new();
                let whole = |held: &[u8]| {
                    let text = String::from_utf8_lossy(held).into_owned();
                    let (head, body) = text.split_once("\r\n\r\n")?;
                    let n: usize = head.lines().find_map(|l| l.strip_prefix("Content-Length: "))?.parse().ok()?;
                    (body.len() >= n).then(|| (head.to_string(), body.to_string()))
                };
                let (head, body) = loop {
                    if let Some(all) = whole(&held) {
                        break all;
                    }
                    if c.read_buf(&mut held).await.unwrap_or(0) == 0 {
                        break Default::default();
                    }
                };
                let answer = if head.starts_with("GET /zc?action=getInfo") {
                    let mut all = says.clone();
                    all["publicKey"] = json!(BASE64.encode(keys.public_key()));
                    all.to_string()
                } else if head.starts_with("POST /zc ") {
                    let field = |name: &str| {
                        body.split('&')
                            .find_map(|p| p.strip_prefix(&format!("{name}=")))
                            .map(|v| {
                                let mut out = Vec::new();
                                let mut b = v.bytes();
                                while let Some(c) = b.next() {
                                    out.push(if c == b'%' {
                                        u8::from_str_radix(&[b.next().unwrap() as char, b.next().unwrap() as char].iter().collect::<String>(), 16).unwrap()
                                    } else {
                                        c
                                    });
                                }
                                String::from_utf8(out).unwrap()
                            })
                            .unwrap_or_default()
                    };
                    let (kind, blob) = (field("tokenType"), field("blob"));
                    let read = if kind == "default" {
                        opened(&field("userName"), &blob, &field("clientKey"), &keys, &device)
                            .map(|l| String::from_utf8_lossy(&l.auth_data).into_owned())
                            .unwrap_or_default()
                    } else {
                        blob
                    };
                    kept.lock().unwrap().push((kind, read.clone()));
                    json!({ "status": if read.is_empty() { 102 } else { 101 } }).to_string()
                } else {
                    String::new()
                };
                // In pieces, as some do.
                let (a, b) = answer.split_at(answer.len() / 2);
                let _ = c
                    .write_all(
                        format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{a}\r\n{:x}\r\n{b}\r\n0\r\n\r\n", a.len(), b.len()).as_bytes(),
                    )
                    .await;
            }
        });
        (at, log)
    }

    pub fn login() -> Credentials {
        Credentials {
            username: Some("ann".into()),
            auth_type: librespot_protocol::authentication::AuthenticationType::AUTHENTICATION_STORED_SPOTIFY_CREDENTIALS,
            auth_data: b"the-kept-login-".repeat(12),
        }
    }

    #[tokio::test]
    async fn an_older_speaker_can_read_the_login_and_nobody_else() {
        let (at, log) = speaker("127.0.0.1:0", json!({ "deviceID": "abc123", "remoteName": "Kitchen", "tokenType": "default" })).await;
        let info = info(at, "/zc").await.unwrap();
        assert_eq!((info.name.as_str(), info.takes, info.kind), ("Kitchen", Takes::Login, "speaker"));
        hand_login(at, "/zc", info, &login(), "us").await.unwrap();
        assert_eq!(*log.lock().unwrap(), [("default".to_string(), String::from_utf8(login().auth_data).unwrap())]);
        // Every length comes out whole, and only with the right id.
        for n in 1..70 {
            let one = Credentials { auth_data: vec![7; n], ..login() };
            assert_eq!(Credentials::with_blob("ann", kept_for(&one, "ann", "abc123"), "abc123").unwrap().auth_data, vec![7; n]);
        }
        let blob = kept_for(&login(), "ann", "abc123");
        assert!(
            std::panic::catch_unwind(|| Credentials::with_blob("ann", blob, "another").ok().map(|l| l.auth_data)).ok().flatten() != Some(login().auth_data)
        );
    }

    #[tokio::test]
    async fn a_newer_speaker_gets_only_what_was_made_for_it() {
        let (at, log) = speaker(
            "127.0.0.1:0",
            json!({ "deviceID": "abc", "remoteName": "", "aliases": [{ "name": "Hall" }], "tokenType": "accesstoken", "clientID": "c1", "deviceType": "AVR" }),
        )
        .await;
        let info = info(at, "/zc").await.unwrap();
        assert_eq!((info.name.as_str(), info.takes, info.client.as_str()), ("Hall", Takes::Token, "c1"));
        hand_over(at, "/zc", &info, "ann", "us", "made for c1 & only+it").await.unwrap();
        assert_eq!(*log.lock().unwrap(), [("accesstoken".to_string(), "made for c1 & only+it".to_string())]);
    }

    #[test]
    fn what_a_speaker_says_is_not_trusted() {
        assert_eq!(read(&json!({ "deviceID": "../../x", "remoteName": "A" })), None);
        assert_eq!(read(&json!({ "remoteName": "A" })), None);
        assert_eq!(read(&json!({ "deviceID": "a", "tokenType": "accesstoken", "clientID": "a&scope=all" })).unwrap().takes, Takes::Unknown);
        assert_eq!(read(&json!({ "deviceID": "a", "tokenType": "password" })).unwrap().takes, Takes::Unknown);
        for bad in ["http://10.0.0.1/", "/a?b=c", "/a b", "/../x", "", "/a\r\nX: y"] {
            assert_eq!(path(Some(&bad.to_string())), None, "{bad}");
        }
        assert_eq!((path(None).as_deref(), path(Some(&"/zc/1".into())).as_deref()), (Some("/"), Some("/zc/1")));
    }

    #[test]
    fn a_page_is_read_whole_and_never_from_elsewhere() {
        let read = |text: &str, over| page(text.as_bytes(), over);
        assert_eq!(read("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}x", false).unwrap(), Some(b"{}".to_vec()));
        assert_eq!(read("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n{}", false).unwrap(), None);
        assert_eq!(read("HTTP/1.0 200 OK\r\n\r\n{}", false).unwrap(), None);
        assert_eq!(read("HTTP/1.0 200 OK\r\n\r\n{}", true).unwrap(), Some(b"{}".to_vec()));
        assert_eq!(read("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{\r\n1;x\r\n}\r\n0\r\n\r\n", false).unwrap(), Some(b"{}".to_vec()));
        assert_eq!(read("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n", false).unwrap(), None);
        assert!(read("HTTP/1.1 302 Found\r\nLocation: http://10.0.0.1/\r\n\r\n", true).is_err());
    }

    #[tokio::test]
    async fn an_endless_answer_is_given_up() {
        let door = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let std::net::SocketAddr::V4(at) = door.local_addr().unwrap() else { unreachable!() };
        tokio::spawn(async move {
            let (mut c, _) = door.accept().await.unwrap();
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await;
            while c.write_all(&[b' '; 4096]).await.is_ok() {}
        });
        assert!(info(at, "/zc").await.is_err());
    }
}
