//! What only Spotify's desktop app is told: its questions, asked the way it asks them. Each has a name and a
//! number that an update can retire; then no answer comes, and the window does without.

use std::io::Read;

use librespot_core::Session;
use librespot_core::http_client::HttpClient;
use serde_json::{Value, json};

use crate::library::Fail;
use crate::net;

pub const HOST: &str = "https://api-partner.spotify.com/";
const ADDRESS: &str = "https://api-partner.spotify.com/pathfinder/v2/query";
const ARTIST: (&str, &str) = ("queryArtistOverview", "1ac33ddab5d39a3a9c27802774e6d78b9405cc188c6f75aed007df2a32737c72");

/// Asks and reads the answer as a `T`, which is a `Value` or only the parts of it that are wanted.
pub async fn ask<T: serde::de::DeserializeOwned>(session: &Session, question: (&str, &str), about: Value) -> Result<T, Fail> {
    ask_by(session, session.http_client(), question, about).await
}

/// The same over `client`'s connections.
pub async fn ask_by<T: serde::de::DeserializeOwned>(session: &Session, client: &HttpClient, question: (&str, &str), about: Value) -> Result<T, Fail> {
    Ok(serde_json::from_slice(&answer(session, client, question, about).await?)?)
}

async fn answer(session: &Session, client: &HttpClient, (name, number): (&str, &str), about: Value) -> Result<bytes::Bytes, Fail> {
    let question = json!({ "variables": about, "operationName": name, "extensions": { "persistedQuery": { "version": 1, "sha256Hash": number } } });
    // A search's answer is a tenth of its size this way.
    let headers = [("accept", "application/json"), ("accept-encoding", "gzip"), ("content-type", "application/json;charset=UTF-8")];
    let (status, body) = net::signed_by(session, client, "POST", ADDRESS, &headers, question.to_string().into_bytes()).await?;
    if status != 200 {
        return Err(format!("status {status}").into());
    }
    unpacked(body)
}

/// The body as it was before it was packed, if it was. JSON never starts with these two bytes.
fn unpacked(body: bytes::Bytes) -> Result<bytes::Bytes, Fail> {
    if !body.starts_with(&[0x1f, 0x8b]) {
        return Ok(body);
    }
    let mut whole = Vec::with_capacity(body.len() * 8);
    flate2::read::GzDecoder::new(&body[..]).take(net::BIGGEST as u64).read_to_end(&mut whole)?;
    Ok(whole.into())
}

/// How many people listened to an artist in the last month.
pub async fn listeners(session: &Session, artist: &str) -> Result<u64, Fail> {
    let reply: Value = ask(session, ARTIST, json!({ "uri": artist, "locale": null })).await?;
    read_listeners(&reply).ok_or_else(|| "nothing in the answer".into())
}

fn read_listeners(reply: &Value) -> Option<u64> {
    reply["data"]["artistUnion"]["stats"]["monthlyListeners"].as_u64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_read_packed_or_not() {
        use std::io::Write;
        let words = br#"{"data":1}"#;
        let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        packed.write_all(words).unwrap();
        let packed = packed.finish().unwrap();
        assert_eq!(&unpacked(packed.clone().into()).unwrap()[..], words);
        assert_eq!(&unpacked(bytes::Bytes::from_static(words)).unwrap()[..], words);
        assert!(unpacked(bytes::Bytes::copy_from_slice(&packed[..packed.len() / 2])).is_err());
        assert!(unpacked(bytes::Bytes::new()).unwrap().is_empty());
    }

    #[test]
    fn listeners_are_read_where_there_are_any() {
        assert_eq!(read_listeners(&json!({ "data": { "artistUnion": { "stats": { "followers": 5, "monthlyListeners": 1234 } } } })), Some(1234));
        assert_eq!(read_listeners(&json!({ "data": { "artistUnion": { "stats": { "monthlyListeners": null } } } })), None);
        assert_eq!(read_listeners(&json!({ "errors": [{ "message": "PersistedQueryNotFound" }] })), None);
    }
}
