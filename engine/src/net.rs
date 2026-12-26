//! Plain web requests over the session's own client.

use std::time::Duration;

use bytes::Bytes;
use http::Request;
use http_body_util::{BodyExt, Limited};
use librespot_core::Session;
use librespot_core::http_client::HttpClient;

use crate::budget;
use crate::library::{Fail, in_time};

/// Nothing asked for here, pictures included, is anywhere near this big.
pub const BIGGEST: usize = 4 * 1024 * 1024;

/// One request. Answers the status and the body whatever the status is.
pub async fn send(session: &Session, method: &str, url: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Result<(u16, Bytes), Fail> {
    send_by(session.http_client(), method, url, headers, body).await
}

async fn send_by(client: &HttpClient, method: &str, url: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Result<(u16, Bytes), Fail> {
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
    budget::watch(picture, tokio::time::timeout(Duration::from_secs(20), answer)).await.ok_or("no time for guesses")??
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn how_long_to_wait_is_read_in_seconds() {
        let said = |v: &'static str| retry_after(&http::HeaderMap::from_iter([(http::header::RETRY_AFTER, http::HeaderValue::from_static(v))]));
        assert_eq!((said("79892"), said("Wed, 21 Oct 2026 07:28:00 GMT")), (Some(79_892_000), None));
        assert_eq!(retry_after(&http::HeaderMap::new()), None);
    }
}
