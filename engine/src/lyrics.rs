//! A song's lyrics, asked for the way Spotify's web player does. Its answer is read for the lines and their times
//! only, and the words are shown and never kept on disk or put in the log.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use librespot_core::Session;
use serde::{Deserialize, Deserializer};

use crate::find::or_none;
use crate::library::{self, Fail, in_time};
use crate::protocol::{Lyrics, Tell};
use crate::{Shared, ahead, ids, net, tell};

/// What a line without words shows: a pause in the singing.
const PAUSE: &str = "♪";

/// Shows the lyrics of the song `uri`. One that has none is answered with no lines.
pub async fn send(shared: Arc<Shared>, uri: String) {
    if let Some(lyrics) = ahead::known_lyrics(&shared, &uri) {
        return tell(Tell::Lyrics { uri, lyrics });
    }
    let got = match uri.strip_prefix("spotify:track:").filter(|id| ids::id(id).is_some()) {
        Some(id) => get(&shared, id).await,
        // Podcasts and the person's own files have none.
        None => Some(Lyrics::default()),
    };
    tell(match got {
        Some(lyrics) => Tell::Lyrics { uri, lyrics },
        None => Tell::LyricsFailed { uri },
    });
}

/// The same, asked for ahead of time and not shown. Nothing when Spotify's answer can't be read.
pub async fn ahead(session: &Session, uri: &str) -> Result<Option<Lyrics>, Fail> {
    let Some(id) = uri.strip_prefix("spotify:track:").filter(|id| ids::id(id).is_some()) else { return Ok(Some(Lyrics::default())) };
    let (status, body) = ask(session, id).await?;
    Ok(read(status, &body).map_err(retired).ok())
}

async fn get(shared: &Shared, id: &str) -> Option<Lyrics> {
    let session = shared.session_soon().await?;
    match library::read(&session, || ask(&session, id)).await {
        Ok((status, body)) => read(status, &body).map_err(retired).ok(),
        Err(e) => {
            log::warn!("lyrics: {e}");
            None
        }
    }
}

/// Answers with an error only what is worth asking again.
async fn ask(session: &Session, id: &str) -> Result<(u16, bytes::Bytes), Fail> {
    let headers = [("accept", "application/json"), ("app-platform", "WebPlayer")];
    let base = in_time(session.spclient().base_url()).await?;
    let url = format!("{base}/color-lyrics/v2/track/{id}?format=json&vocalRemoval=false&market=from_token");
    let (status, body) = net::signed(session, "GET", &url, &headers, Vec::new()).await?;
    if status == 429 || status >= 500 { Err(format!("status {status}").into()) } else { Ok((status, body)) }
}

/// Says once that Spotify no longer answers as it did, and with what.
fn retired(answer: String) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        log::error!("lyrics: Spotify may have retired their address, it answered with {answer}");
    }
}

/// The lyrics in an answer, or what is odd about it. What the reader itself says of an answer stays out of that, as
/// it can hold words of the song.
fn read(status: u16, body: &[u8]) -> Result<Lyrics, String> {
    match status {
        200 => serde_json::from_slice::<Reply>(body).ok().and_then(|r| r.lyrics).map(sorted).ok_or_else(|| "another shape".into()),
        404 if body.is_empty() => Ok(Lyrics::default()),
        _ => Err(format!("status {status}")),
    }
}

fn sorted(all: Words) -> Lyrics {
    let mut lines: Vec<(u32, String)> = Vec::with_capacity(all.lines.len());
    let mut last = 0;
    for line in all.lines {
        // One without a time of its own comes with the one before it.
        last = line.start_time_ms.unwrap_or(0).max(last);
        let words = line.words.trim();
        let words = if words.is_empty() { PAUSE } else { words };
        if words != PAUSE || lines.last().is_none_or(|(_, before)| before != PAUSE) {
            lines.push((last, words.into()));
        }
    }
    if lines.iter().all(|(_, words)| words == PAUSE) {
        lines.clear();
    }
    let by = if all.provider_display_name.is_empty() { all.provider } else { all.provider_display_name };
    Lyrics { timed: all.sync_type != "UNSYNCED" && last > 0, rtl: all.is_rtl_language, by, lines }
}

#[derive(Deserialize)]
struct Reply {
    lyrics: Option<Words>,
}

/// The parts of the answer that are read, each of which can be missing or `null`.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Words {
    #[serde(deserialize_with = "or_none")]
    sync_type: String,
    #[serde(deserialize_with = "or_none")]
    lines: Vec<Line>,
    #[serde(deserialize_with = "or_none")]
    provider: String,
    #[serde(deserialize_with = "or_none")]
    provider_display_name: String,
    #[serde(deserialize_with = "or_none")]
    is_rtl_language: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Line {
    #[serde(deserialize_with = "in_ms")]
    start_time_ms: Option<u32>,
    #[serde(deserialize_with = "or_none")]
    words: String,
}

/// Spotify writes the time as a text. A number is taken too.
fn in_ms<'de, D: Deserializer<'de>>(from: D) -> Result<Option<u32>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Time {
        Text(String),
        Number(u32),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Option::deserialize(from)? {
        Some(Time::Text(text)) => text.parse().ok(),
        Some(Time::Number(ms)) => Some(ms),
        Some(Time::Other(_)) | None => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn whole() -> Value {
        json!({
            "lyrics": {
                "syncType": "LINE_SYNCED", "provider": "MusixMatch", "providerDisplayName": "Musixmatch", "language": "en", "isRtlLanguage": false, "isDenseTypeface": false,
                "lines": [
                    { "startTimeMs": "1200", "words": "A boat of paper", "syllables": [], "endTimeMs": "0" },
                    { "startTimeMs": "4000", "words": "", "syllables": [], "endTimeMs": "0" },
                    { "startTimeMs": "5500", "words": "♪", "syllables": [], "endTimeMs": "0" },
                    { "startTimeMs": "9000", "words": " sails the sink ", "syllables": [], "endTimeMs": "0" },
                ],
            },
            "colors": { "background": -1, "text": -2, "highlightText": -3 }, "hasVocalRemoval": false,
        })
    }

    fn of(answer: &Value) -> Result<Lyrics, String> {
        read(200, answer.to_string().as_bytes())
    }

    fn lines(of: &[(u32, &str)]) -> Vec<(u32, String)> {
        of.iter().map(|(at, words)| (*at, (*words).into())).collect()
    }

    #[test]
    fn timed_lines_come_with_their_times_and_one_pause_for_several() {
        let all =
            Lyrics { timed: true, rtl: false, by: "Musixmatch".into(), lines: lines(&[(1200, "A boat of paper"), (4000, "♪"), (9000, "sails the sink")]) };
        assert_eq!(of(&whole()).unwrap(), all);
    }

    #[test]
    fn untimed_lines_have_no_times_to_go_by() {
        let mut answer = whole();
        answer["lyrics"]["syncType"] = "UNSYNCED".into();
        assert!(!of(&answer).unwrap().timed);
        // Nor do those that all start with the song.
        let mut answer = whole();
        for line in answer["lyrics"]["lines"].as_array_mut().unwrap() {
            line["startTimeMs"] = "0".into();
        }
        assert!(!of(&answer).unwrap().timed);
    }

    #[test]
    fn whatever_is_missing_is_left_out() {
        for key in ["syncType", "provider", "providerDisplayName", "language", "isRtlLanguage", "lines"] {
            let (mut less, mut null) = (whole(), whole());
            less["lyrics"].as_object_mut().unwrap().remove(key);
            null["lyrics"][key] = Value::Null;
            let got = of(&less).unwrap();
            assert_eq!(got, of(&null).unwrap(), "{key}");
            assert_eq!(got.lines.len(), if key == "lines" { 0 } else { 3 }, "{key}");
            assert_eq!(got.timed, key != "lines", "{key}");
        }
        let mut answer = whole();
        answer["lyrics"]["providerDisplayName"] = Value::Null;
        assert_eq!(of(&answer).unwrap().by, "MusixMatch");
        // A line without its time, or with one that can't be read or goes back, stays after the one before it.
        for time in [Value::Null, "soon".into(), json!([1]), "3".into(), 3.into()] {
            answer["lyrics"]["lines"][3]["startTimeMs"] = time;
            assert_eq!(of(&answer).unwrap().lines[2], (5500, "sails the sink".into()));
        }
        answer["lyrics"]["lines"] = json!([{}, { "words": null }, { "startTimeMs": 7000 }]);
        assert!(of(&answer).unwrap().lines.is_empty());
    }

    #[test]
    fn a_song_without_lyrics_has_no_lines() {
        assert_eq!(read(404, b""), Ok(Lyrics::default()));
    }

    #[test]
    fn an_odd_answer_is_a_failure_that_tells_no_words() {
        for (status, body) in [
            (404, "<html>gone</html>"),
            (410, ""),
            (403, ""),
            (204, ""),
            (200, ""),
            (200, "[1]"),
            (200, "{}"),
            (200, r#"{"lyrics":null}"#),
            (200, r#"{"lyrics":"secret words"}"#),
            (200, r#"{"lyrics":{"lines":"secret words"}}"#),
        ] {
            let why = read(status, body.as_bytes()).unwrap_err();
            assert_eq!(why, if status == 200 { "another shape".to_string() } else { format!("status {status}") }, "{body}");
        }
    }
}
