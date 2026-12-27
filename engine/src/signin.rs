//! Logging in. Spotify is asked once, in the browser, through the same door its own apps use. The
//! answer becomes a login that lasts, kept in the engine's private folder, and everything else
//! follows from it: the library, the sound, and telling the player what to play.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64;
use librespot_core::{Session, SessionConfig, authentication::Credentials};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::library::percent;
use crate::protocol::Tell;
use crate::{OFFLINE, Shared, account, data_dir, lock, net, platform, tell};

/// The id Spotify's own desktop app logs in with, as every program built on librespot does. It
/// is Spotify's, not ours, and there is no secret to go with it.
pub const DESKTOP_ID: &str = "65b708073fc0480ea92a077233ca87bd";
const PORT: u16 = 8898;
const BACK: &str = "http://127.0.0.1:8898/login";

const REFUSED: &str = "Sanguine didn’t get access. Log in again and allow it on Spotify’s page.";
const BUSY: &str = "Another login is still open. Close other copies of Sanguine, then try again.";
const UNFINISHED: &str = "The login didn’t finish. Try again.";

pub fn forget() {
    let _ = std::fs::remove_file(data_dir().join("credentials.json"));
}

/// Gets the yes if there isn't one saved. `None` means it didn't come, and the window has been told.
pub async fn connect(shared: &Arc<Shared>) -> Option<Credentials> {
    if let Some(saved) = shared.cache.credentials() {
        return Some(saved);
    }
    match ask(shared).await {
        Ok(token) => Some(Credentials::with_access_token(token)),
        Err(why) => {
            log::error!("login: {why}");
            account("failed", why);
            None
        }
    }
}

/// Opens Spotify's page and waits for the yes, for as long as it takes. Stopping this task lets go of the port.
async fn ask(shared: &Arc<Shared>) -> Result<String, &'static str> {
    let door = open_door().await.ok_or(BUSY)?;
    let (proof, state) = (secret().ok_or(UNFINISHED)?, secret().ok_or(UNFINISHED)?);
    let link = link(&proof, &state);
    *lock(&shared.login) = Some(link.clone());
    open(shared, link);
    let code = wait(&door, &state).await;
    *lock(&shared.login) = None;
    let code = code.ok_or(REFUSED)?;
    account("connecting", "");
    exchange(&code, &proof).await
}

/// Listens for the browser. The last login's port can stay taken for a moment after it is cancelled.
async fn open_door() -> Option<TcpListener> {
    for _ in 0..10 {
        if let Ok(door) = TcpListener::bind(("127.0.0.1", PORT)).await {
            return Some(door);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

/// Opens the page of the login under way, and tells the window when there is no browser to open it.
pub fn open(shared: &Arc<Shared>, link: String) {
    tell(Tell::Account { state: "asking", why: String::new(), link: link.clone() });
    let waited = shared.clone();
    shared.spawn(async move {
        // It can take a while to fail, and the login may be over by then.
        if !platform::open_in_browser(&link).await && lock(&waited.login).as_ref() == Some(&link) {
            tell(Tell::Account { state: "asking", why: "Your browser didn’t open".into(), link });
        }
    });
}

/// Something nobody can guess: 43 letters, as Spotify asks.
fn secret() -> Option<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(BASE64.encode(bytes))
}

fn link(proof: &str, state: &str) -> String {
    let challenge = BASE64.encode(Sha256::digest(proof));
    format!(
        "https://accounts.spotify.com/authorize?response_type=code&client_id={DESKTOP_ID}&scope=streaming&redirect_uri={}&state={state}&code_challenge={challenge}&code_challenge_method=S256",
        percent(BACK)
    )
}

/// What the browser brought back.
#[derive(Debug, PartialEq)]
enum Back {
    /// The code, still written as it is in an address.
    Yes(String),
    No,
    /// Not from the page of this login.
    Stray,
}

fn read(request: &str, state: &str) -> Back {
    let Some(query) = request.strip_prefix("GET /login?").and_then(|r| r.split(' ').next()) else { return Back::Stray };
    let field = |name: &str| query.split('&').find_map(|p| p.strip_prefix(name)?.strip_prefix('='));
    if field("state") != Some(state) {
        return Back::Stray;
    }
    field("code").filter(|c| !c.is_empty()).map_or(Back::No, |c| Back::Yes(c.into()))
}

/// Waits for the browser to come back. A browser also opens connections it never uses, so each is heard
/// on its own. Nothing when the answer was no.
async fn wait(door: &TcpListener, state: &str) -> Option<String> {
    let mut callers = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            Ok((caller, _)) = door.accept() => {
                let state = state.to_string();
                callers.spawn(async move { tokio::time::timeout(Duration::from_secs(10), hear(caller, &state)).await });
            }
            Some(heard) = callers.join_next() => match heard {
                Ok(Ok(Some(Back::Yes(code)))) => return Some(code),
                Ok(Ok(Some(Back::No))) => return None,
                _ => {}
            }
        }
    }
}

async fn hear(mut caller: TcpStream, state: &str) -> Option<Back> {
    let mut request = String::new();
    BufReader::new((&mut caller).take(8192)).read_line(&mut request).await.ok()?;
    let back = read(&request, state);
    let (status, words) = match back {
        Back::Yes(_) => ("200 OK", "Spotify gave Sanguine access. Close this tab and go back to Sanguine."),
        Back::No => ("200 OK", "Sanguine didn’t get access. Close this tab and go back to Sanguine to try again."),
        Back::Stray => ("404 Not Found", "This login is no longer open. Go back to Sanguine to start again."),
    };
    let page = format!(
        "<!doctype html><meta charset=utf-8><title>Sanguine</title><body style='background:#0e0e0f;color:#f5f5f5;font:18px system-ui;display:grid;place-items:center;height:90vh'><p>{words}"
    );
    let length = page.len();
    // The answer counts even when the browser doesn't stay to read this.
    let _ = caller
        .write_all(
            format!("HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{page}").as_bytes(),
        )
        .await;
    let _ = caller.shutdown().await;
    Some(back)
}

/// Swaps the browser's code for a token that logs in once.
async fn exchange(code: &str, proof: &str) -> Result<String, &'static str> {
    let body = format!("grant_type=authorization_code&code={code}&redirect_uri={}&client_id={DESKTOP_ID}&code_verifier={proof}", percent(BACK));
    // Never connected: only its web client is used.
    let session = Session::new(SessionConfig::default(), None);
    let headers = [("Content-Type", "application/x-www-form-urlencoded")];
    let (status, reply) = net::send(&session, "POST", "https://accounts.spotify.com/api/token", &headers, body.into_bytes()).await.map_err(|e| {
        log::error!("login: {e}");
        OFFLINE
    })?;
    let reply: Value = serde_json::from_slice(&reply).unwrap_or_default();
    reply["access_token"].as_str().map(String::from).ok_or_else(|| {
        log::error!("Spotify refused the login ({status}): {}", reply["error"]);
        UNFINISHED
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_browsers_answer_is_read() {
        assert_eq!(read("GET /login?code=a%2Fb&state=s HTTP/1.1", "s"), Back::Yes("a%2Fb".into()));
        assert_eq!(read("GET /login?error=access_denied&state=s HTTP/1.1", "s"), Back::No);
        // An older tab, a page of someone else's, and what browsers ask for by themselves.
        for stray in ["GET /login?code=a&state=old HTTP/1.1", "GET /login?code=a HTTP/1.1", "GET /favicon.ico HTTP/1.1", ""] {
            assert_eq!(read(stray, "s"), Back::Stray);
        }
    }

    #[test]
    fn the_link_carries_the_challenge_and_not_the_proof() {
        // The example of RFC 7636.
        let link = link("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "st");
        assert!(link.contains("&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&") && link.contains("&state=st&"));
        assert!(!link.contains("dBjftJeZ") && link.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8898%2Flogin"));
        assert!(secret().unwrap().len() == 43 && secret() != secret());
    }

    #[tokio::test]
    async fn a_silent_caller_and_a_stray_one_hold_nothing_up() {
        let door = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let at = door.local_addr().unwrap();
        let visit = async |line: &str| {
            let mut s = TcpStream::connect(at).await.unwrap();
            s.write_all(format!("{line} HTTP/1.1\r\n\r\n").as_bytes()).await.unwrap();
            let mut page = String::new();
            let _ = s.read_to_string(&mut page).await;
            page
        };
        let browser = async {
            let silent = TcpStream::connect(at).await.unwrap();
            let stray = visit("GET /login?code=x&state=old").await;
            let page = visit("GET /login?code=good&state=s").await;
            drop(silent);
            (stray, page)
        };
        let (code, (stray, page)) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(wait(&door, "s"), browser) }).await.unwrap();
        assert_eq!(code.as_deref(), Some("good"));
        assert!(stray.contains("no longer open") && page.contains("Spotify gave Sanguine access"));
    }
}
