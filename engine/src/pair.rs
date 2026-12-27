//! Signs Soloist in with the account Sanguine is already signed in with, all on this computer.
//!
//! Soloist offers a challenge on a local port, the way it does to Spotify's phone app. Spotify
//! swaps our sign-in for a one-time code tied to that challenge, and Soloist takes the code. The
//! steps were worked out by the SpotifyPlus project (github.com/thlucas1/SpotifyWebApiPython).

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use librespot_core::Session;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::library::{Fail, percent};
use crate::net;
use crate::signin::DESKTOP_ID;

const AGENT: &str = "Spotify/131302972 Win32_x86_64/0 (PC desktop)";

/// What Soloist's challenge holds.
#[derive(Debug, PartialEq)]
struct Challenge {
    id: String,
    client: String,
    key_print: String,
    code_challenge: String,
}

fn varint(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for i in 0..10 {
        let byte = *b.first()?;
        *b = &b[1..];
        v |= u64::from(byte & 0x7f) << (7 * i);
        if byte < 0x80 {
            return Some(v);
        }
    }
    None
}

/// The text and message fields of a protobuf message, by number.
fn fields(mut b: &[u8]) -> Option<HashMap<u64, &[u8]>> {
    let mut out = HashMap::new();
    while !b.is_empty() {
        let tag = varint(&mut b)?;
        match tag & 7 {
            0 => drop(varint(&mut b)?),
            2 => {
                let n = usize::try_from(varint(&mut b)?).ok().filter(|n| *n <= b.len())?;
                out.insert(tag >> 3, &b[..n]);
                b = &b[n..];
            }
            _ => return None,
        }
    }
    Some(out)
}

fn field(number: u64, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for mut v in [(number << 3) | 2, bytes.len() as u64] {
        while v >= 0x80 {
            out.push((v as u8 & 0x7f) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }
    out.extend_from_slice(bytes);
    out
}

impl Challenge {
    fn read(auth_info: &str) -> Option<Self> {
        let bytes = BASE64.decode(auth_info).ok()?;
        let top = fields(&bytes)?;
        let granted = fields(top.get(&3)?)?;
        let inner = fields(granted.get(&1)?)?;
        let text = |m: &HashMap<u64, &[u8]>, n: u64| String::from_utf8(m.get(&n)?.to_vec()).ok();
        Some(Self { id: text(&top, 1)?, client: text(&top, 2)?, key_print: text(&inner, 1)?, code_challenge: text(&inner, 2)? })
    }

    /// What Soloist takes back: the challenge's id and the code Spotify gave for it.
    fn answer(&self, code: &str) -> String {
        let mut bytes = field(1, self.id.as_bytes());
        bytes.extend(field(10, &field(1, code.as_bytes())));
        BASE64.encode(bytes)
    }
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k}={}", percent(v))).collect::<Vec<_>>().join("&")
}

/// Talks to Soloist's pairing port, which is on this computer.
async fn local(port: u16, head: &str, body: &str) -> Result<Value, Fail> {
    let talk = async {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        let length = body.len();
        s.write_all(format!("{head} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUser-Agent: {AGENT}\r\nConnection: close\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {length}\r\n\r\n{body}").as_bytes()).await?;
        let mut reply = Vec::new();
        s.read_to_end(&mut reply).await?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&reply).into_owned())
    };
    let text = tokio::time::timeout(std::time::Duration::from_secs(8), talk).await??;
    let (from, to) = (text.find('{').ok_or("Soloist sent no answer")?, text.rfind('}').ok_or("Soloist sent no answer")?);
    Ok(serde_json::from_str(&text[from..=to])?)
}

/// What can be asked of Spotify for another program: a token, or a code it makes its own token from.
pub const TOKEN: &str = "urn:ietf:params:oauth:token-type:access_token";
pub const CODE: &str = "urn:spotify:params:oauth:authorization_code";

/// Has Spotify swap our sign-in for `what`, made for the program `client` and good for nothing but playing. `more` ties it to
/// a challenge.
pub async fn exchange(session: &Session, client: &str, what: &str, more: &[(&str, &str)]) -> Result<String, Fail> {
    let ours = crate::library::in_time(session.login5().auth_token()).await?.access_token;
    let asked = [
        ("audience", client),
        ("client_id", DESKTOP_ID),
        ("grant_type", "urn:ietf:params:oauth:grant-type:token-exchange"),
        ("requested_token_type", what),
        ("resource", "urn:spotify:resources:connect"),
        ("scope", "streaming"),
        ("subject_token_type", TOKEN),
        ("subject_token", &ours),
    ];
    let ask = form(&[&asked[..], more].concat());
    let (status, body) = net::send(
        session,
        "POST",
        "https://accounts.spotify.com/api/token",
        &[("Content-Type", "application/x-www-form-urlencoded"), ("User-Agent", AGENT)],
        ask.into_bytes(),
    )
    .await?;
    let reply: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    reply["access_token"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("Spotify wouldn't give a pairing code ({status}): {} {}", reply["error"], reply["error_description"]).into())
}

/// What a Soloist takes back for the challenge it offers.
pub async fn answered(session: &Session, auth_info: &str) -> Result<String, Fail> {
    let challenge = Challenge::read(auth_info).ok_or("Soloist's challenge couldn't be read")?;
    let more = [("dpop_jkt", challenge.key_print.as_str()), ("code_challenge", &challenge.code_challenge), ("code_challenge_method", "S256")];
    Ok(challenge.answer(&exchange(session, &challenge.client, CODE, &more).await?))
}

/// Signs in the Soloist running as `pid`.
pub async fn pair(session: &Session, pid: u32) -> Result<(), Fail> {
    let port = crate::platform::pairing_port(pid).await.ok_or("Soloist isn't offering to pair")?;
    let info = local(port, "GET /zc?action=getInfo", "").await?;
    let blob = answered(session, info["authInfo"].as_str().unwrap_or_default()).await?;
    let name = session.username();
    let added = local(
        port,
        "POST /zc",
        &form(&[
            ("action", "addUser"),
            ("version", "2.13.0"),
            ("tokenType", "auth_token"),
            ("clientKey", ""),
            ("loginId", &name),
            ("userName", &name),
            ("blob", &blob),
            ("deviceName", "Sanguine"),
            ("deviceId", session.device_id()),
        ]),
    )
    .await?;
    // 101 is this handshake's "OK".
    if added["status"].as_i64() == Some(101) { Ok(()) } else { Err(format!("Soloist refused the code: {} {}", added["status"], added["statusString"]).into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A challenge in the shape Soloist gives, with made-up values.
    const SEEN: &str = "CiQxMTExMTExMS0yMjIyLTQzMzMtODQ0NC01NTU1NTU1NTU1NTUSIDMzNGQwMGZlZDI0ZjRlN2I5YWJiZTAyZWUyOGUwYjVmGlwKWgorbWFkZVVwS2V5UHJpbnRfMDEyMzQ1Njc4OWFiY2RlZmdoaWprbG1ub3BxchIrbWFkZVVwQ29kZUNoYWxsZW5nZS0wMTIzNDU2Nzg5YWJjZGVmZ2hpamtsbQ==";

    #[test]
    fn a_challenge_is_read() {
        let c = Challenge::read(SEEN).unwrap();
        assert_eq!(c.id, "11111111-2222-4333-8444-555555555555");
        assert_eq!(c.client, "334d00fed24f4e7b9abbe02ee28e0b5f");
        assert_eq!(c.key_print, "madeUpKeyPrint_0123456789abcdefghijklmnopqr");
        assert_eq!(c.code_challenge, "madeUpCodeChallenge-0123456789abcdefghijklm");
        assert!(Challenge::read("").is_none() && Challenge::read("AAAA////").is_none());
    }

    #[test]
    fn the_answer_wraps_the_id_and_the_code() {
        let c = Challenge::read(SEEN).unwrap();
        let bytes = BASE64.decode(c.answer(&"x".repeat(300))).unwrap();
        let top = fields(&bytes).unwrap();
        assert_eq!(top[&1], c.id.as_bytes());
        assert_eq!(fields(top[&10]).unwrap()[&1], "x".repeat(300).as_bytes());
    }
}
