//! Plain web requests over the session's own client, and the line on which Spotify tells of changes.

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use bytes::Bytes;
use http::Request;
use http_body_util::{BodyExt, Limited};
use librespot_core::Session;
use librespot_core::http_client::HttpClient;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

use crate::budget;
use crate::library::{Fail, in_time};
use crate::{lock, ws};

/// Nothing asked for here, pictures included, is anywhere near this big.
pub const BIGGEST: usize = 4 * 1024 * 1024;

/// One request. Answers the status and the body whatever the status is.
pub async fn send(session: &Session, method: &str, url: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Result<(u16, Bytes), Fail> {
    send_by(session.http_client(), method, url, headers, body).await
}

/// The slowest line that something is sent over in time, in bytes a second. The largest picture of a playlist takes two minutes there.
const SLOWEST: u64 = 100_000;

async fn send_by(client: &HttpClient, method: &str, url: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Result<(u16, Bytes), Fail> {
    let most = Duration::from_secs(20 + body.len() as u64 / SLOWEST);
    let mut req = Request::builder().method(method).uri(url);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let answer = async {
        let reply = client.request_fut(req.body(Bytes::from(body))?)?.await?;
        let status = reply.status().as_u16();
        if status == 429 {
            budget::refused(retry_after(reply.headers()));
        }
        Ok::<_, Fail>((status, Limited::new(reply.into_body(), BIGGEST).collect().await?.to_bytes()))
    };
    let picture = method == "GET" && !url.contains(".spotify.com");
    budget::watch(picture, tokio::time::timeout(most, answer)).await.ok_or("no time for guesses")??
}

/// The same, signed the way Spotify's own apps sign theirs.
pub async fn signed(session: &Session, method: &str, url: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Result<(u16, Bytes), Fail> {
    signed_by(session, session.http_client(), method, url, headers, body).await
}

/// The same over `client`'s connections.
pub async fn signed_by(session: &Session, client: &HttpClient, method: &str, url: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Result<(u16, Bytes), Fail> {
    let token = in_time(session.login5().auth_token()).await?;
    let app = in_time(session.spclient().client_token()).await?;
    let bearer = format!("{} {}", token.token_type, token.access_token);
    let headers = [&[("authorization", bearer.as_str()), ("client-token", app.as_str())], headers].concat();
    send_by(client, method, url, &headers, body).await
}

/// How long an answer says to wait, in ms. It is in seconds; a date, which is allowed too, is taken as not said.
fn retry_after(headers: &http::HeaderMap) -> Option<u64> {
    Some(headers.get("retry-after")?.to_str().ok()?.trim().parse::<u64>().ok()?.saturating_mul(1000))
}

/// A line on which Spotify says by itself what changed: the way to hear it, and the way to talk on it.
pub type Dealer = (ws::Heard, ws::Talk);

/// Opens a line to Spotify's dealer, where it tells of changes and of the devices.
pub async fn dealer(session: &Session) -> Result<Dealer, Fail> {
    let (host, port) = in_time(session.apresolver().resolve("dealer")).await.map_err(|_| "no address to listen at")?;
    let token = in_time(session.login5().auth_token()).await.map_err(|e| format!("no token: {:?}", e.kind))?.access_token;
    let name = ServerName::try_from(host.clone()).map_err(|_| "no address to listen at")?;
    let tls = TlsConnector::from(trusted()?);
    let opened = async {
        let stream = tls.connect(name, tokio::net::TcpStream::connect((host.as_str(), port)).await?).await?;
        let (read, write) = tokio::io::split(stream);
        ws::over(Box::new(read), Box::new(write), &format!("{host}:{port}"), &format!("/?access_token={token}")).await
    };
    // Nothing of an error's own words: the address has the token in it.
    Ok(tokio::time::timeout(Duration::from_secs(20), opened).await.map_err(|_| "listening took too long to begin")?.map_err(|_| "listening was refused")?)
}

/// The computer's own root certificates, read once for all the lines open at a time. Each line keeps those it was opened
/// with: read anew for each, they were kept once for every line.
fn trusted() -> Result<Arc<ClientConfig>, Fail> {
    static KEPT: Mutex<Weak<ClientConfig>> = Mutex::new(Weak::new());
    let mut kept = lock(&KEPT);
    if let Some(config) = kept.upgrade() {
        return Ok(config);
    }
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return Err("no root certificates".into());
    }
    // As the rest of the program has it, whose libraries all go by that too.
    #[allow(deprecated)]
    let config = Arc::new(ClientConfig::builder().with_root_certificates(roots).with_no_client_auth());
    *kept = Arc::downgrade(&config);
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_long_to_wait_is_read_in_seconds() {
        let said = |v: &'static str| retry_after(&http::HeaderMap::from_iter([(http::header::RETRY_AFTER, http::HeaderValue::from_static(v))]));
        assert_eq!((said("79892"), said("Wed, 21 Oct 2026 07:28:00 GMT")), (Some(79_892_000), None));
        assert_eq!(retry_after(&http::HeaderMap::new()), None);
    }

    /// Lines open at once share the root certificates, which are let go with the last of them.
    #[test]
    fn root_certificates_are_read_once_for_lines_open_at_once() {
        let (Ok(first), kept, most) = crate::counted::cost(trusted) else { return };
        println!("the root certificates keep {kept} bytes; reading them takes {most}");
        let (second, again, _) = crate::counted::cost(|| trusted().unwrap());
        assert!(Arc::ptr_eq(&first, &second) && again == 0, "{again}");
        let weak = Arc::downgrade(&first);
        drop((first, second));
        assert!(weak.upgrade().is_none());
    }
}
