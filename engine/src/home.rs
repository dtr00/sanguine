//! Spotify's own home page: asked for the way its desktop app does, and sorted into the shelves the window shows.

use std::sync::Arc;

use librespot_core::Session;
use serde_json::{Value, json};

use crate::library::Fail;
use crate::protocol::{Shelf, Tell, Thing};
use crate::{Shared, cache, desktop, liked, now_ms, tell};

const QUESTION: (&str, &str) = ("home", "5fb7da7a03ee2776c0670856609cb85a189a3cecc36cc160b91cde79063b9cf1");

/// How long an answer is good for, and how long to leave Spotify alone after it gave none, in ms.
const FRESH: u64 = 30 * 60_000;
const PAUSE: u64 = 5 * 60_000;

/// Shows the page as it was last seen.
pub fn show_saved() {
    if let Some(shelves) = cache::home() {
        tell(Tell::Home { shelves });
    }
}

/// Where things were that were taken off the page: the shelf's key and the place on it.
pub type Dropped = Vec<(String, usize, Thing)>;

/// Takes a playlist that is gone off the saved page. Answers where it was.
pub fn drop_thing(id: &str) -> Dropped {
    let Some(mut shelves) = cache::home() else { return Vec::new() };
    let mut gone = Vec::new();
    for shelf in &mut shelves {
        while let Some(at) = shelf.things.iter().position(|t| t.id == id) {
            gone.push((shelf.key.clone(), at, shelf.things.remove(at)));
        }
    }
    if !gone.is_empty() {
        cache::save_home(&shelves);
    }
    gone
}

/// Puts back what `drop_thing` took, on the shelves that are still there.
pub fn bring_things(gone: Dropped) {
    let Some(mut shelves) = cache::home() else { return };
    for (key, at, thing) in gone.into_iter().rev() {
        if let Some(shelf) = shelves.iter_mut().find(|s| s.key == key && !s.things.iter().any(|t| t.id == thing.id)) {
            shelf.things.insert(at.min(shelf.things.len()), thing);
        }
    }
    cache::save_home(&shelves);
}

/// Shows the page afresh, unless it was asked for a short while ago.
pub async fn refresh(shared: Arc<Shared>) {
    // Held while asking, so that one who comes meanwhile leaves it at that.
    let Ok(mut next) = shared.home_due.try_lock() else { return };
    if now_ms() < *next {
        return;
    }
    let got = match shared.session_soon().await {
        Some(session) => ask(&shared, &session).await,
        None => Err("no connection to Spotify".into()),
    };
    match got {
        Ok(shelves) => {
            *next = now_ms() + FRESH;
            cache::save_home(&shelves);
            tell(Tell::Home { shelves });
        }
        Err(e) => {
            *next = now_ms() + PAUSE;
            log::warn!("home: {e}");
        }
    }
}

async fn ask(shared: &Shared, session: &Session) -> Result<Vec<Shelf>, Fail> {
    let zone = iana_time_zone::get_timezone().unwrap_or("UTC".into());
    let about = json!({
        "homeEndUserIntegration": "INTEGRATION_DESKTOP", "timeZone": zone, "sp_t": "", "facet": "", "sectionItemsLimit": 20,
        "includeHomeChapterVideoCards": false, "includeEpisodeContentRatingsV2": false,
    });
    let reply = desktop::ask(session, QUESTION, about).await?;
    if let Some(address) = address_of_liked(&reply) {
        liked::learn(shared, address);
    }
    let shelves = read(&reply);
    if shelves.is_empty() { Err("nothing in the answer".into()) } else { Ok(shelves) }
}

fn sections(reply: &Value) -> &[Value] {
    reply["data"]["home"]["sectionContainer"]["sections"]["items"].as_array().map_or(&[][..], Vec::as_slice)
}

fn address_of_liked(reply: &Value) -> Option<&str> {
    let mut things = sections(reply).iter().filter_map(|s| s["sectionItems"]["items"].as_array()).flatten().map(|i| &i["content"]["data"]);
    things.find(|data| data["format"] == liked::FORMAT)?["uri"].as_str()
}

/// The shelves with music on them, in Spotify's order and with its titles. Its first section has no title: those
/// are the shortcuts. Sections of episodes, and those with a single suggestion each, are left out.
fn read(reply: &Value) -> Vec<Shelf> {
    sections(reply).iter().filter_map(shelf).filter(|s| !s.things.is_empty()).collect()
}

fn shelf(section: &Value) -> Option<Shelf> {
    let title = &section["data"]["title"];
    // `translatedBaseText` stays English whatever language the account has.
    let key = match (text(&section["data"]["__typename"]), text(&title["translatedBaseText"])) {
        ("HomeShortsSectionData", _) => "shortcuts".into(),
        ("HomeGenericSectionData", "Recently played") => "recent".into(),
        ("HomeGenericSectionData", "Jump back in") => "again".into(),
        ("HomeGenericSectionData", "Albums featuring songs you like") => "albums".into(),
        ("HomeGenericSectionData", base) if base.starts_with("Made For") => "made".into(),
        ("HomeGenericSectionData", _) => text(&section["uri"]).rsplit(':').next()?.to_string(),
        _ => return None,
    };
    let things = section["sectionItems"]["items"].as_array()?.iter().filter_map(|i| thing(&i["content"]["data"])).collect();
    Some(Shelf { key, title: text(&title["transformedLabel"]).into(), things })
}

fn thing(data: &Value) -> Option<Thing> {
    let mut by_uri = "";
    let (name, by, pictures) = match text(&data["__typename"]) {
        "Playlist" if data["format"] == liked::FORMAT => {
            return Some(Thing { id: "liked".into(), name: "Liked Songs".into(), by: "Playlist".into(), cover: String::new(), ..Default::default() });
        }
        "Playlist" => {
            let about = without_links(text(&data["description"]));
            (text(&data["name"]), if about.is_empty() { "Playlist".into() } else { about }, &data["images"]["items"][0]["sources"])
        }
        "Album" => {
            let artists = data["artists"]["items"].as_array().map_or(&[][..], Vec::as_slice);
            by_uri = artists.first().map_or("", |a| text(&a["uri"]));
            (text(&data["name"]), artists.iter().map(|a| text(&a["profile"]["name"])).collect::<Vec<_>>().join(", "), &data["coverArt"]["sources"])
        }
        "Artist" => (text(&data["profile"]["name"]), "Artist".into(), &data["visuals"]["avatarImage"]["sources"]),
        _ => return None,
    };
    let id = text(&data["uri"]);
    (!id.is_empty() && !name.is_empty()).then(|| Thing { id: id.into(), name: name.into(), by, by_uri: by_uri.into(), cover: picture(pictures) })
}

/// The one nearest the size covers are shown at. Playlists have only one, and no size with it.
fn picture(sources: &Value) -> String {
    let sources = sources.as_array().map_or(&[][..], Vec::as_slice);
    let best = sources.iter().min_by_key(|s| s["height"].as_u64().map_or(0, |h| h.abs_diff(300)));
    best.map_or(String::new(), |s| text(&s["url"]).into())
}

/// The words of a description, of which only the first ones are seen: Spotify puts links in some.
fn without_links(about: &str) -> String {
    let mut inside = false;
    let words = about.chars().filter(|c| {
        let shown = !inside && *c != '<';
        inside = *c == '<' || inside && *c != '>';
        shown
    });
    words.take(80).collect::<String>().trim().into()
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(kind: &str, base: &str, title: &str, items: Vec<Value>) -> Value {
        let items: Vec<Value> = items.into_iter().map(|data| json!({ "content": { "data": data } })).collect();
        json!({ "uri": "spotify:section:abc", "data": { "__typename": kind, "title": { "translatedBaseText": base, "transformedLabel": title } }, "sectionItems": { "items": items } })
    }

    #[test]
    fn spotifys_sections_become_shelves_in_their_order() {
        let mix = json!({ "__typename": "Playlist", "uri": "spotify:playlist:m", "name": "Mix", "format": "daily-mix", "description": "<a href=spotify:artist:a>Ann</a>, Bob and more", "images": { "items": [{ "sources": [{ "height": null, "url": "https://p/m" }] }] } });
        let album = json!({ "__typename": "Album", "uri": "spotify:album:a", "name": "One", "artists": { "items": [{ "uri": "spotify:artist:ann", "profile": { "name": "Ann" } }, { "profile": { "name": "Bob" } }] }, "coverArt": { "sources": [{ "height": 640, "url": "big" }, { "height": 300, "url": "right" }, { "height": 64, "url": "small" }] } });
        let artist = json!({ "__typename": "Artist", "uri": "spotify:artist:a", "profile": { "name": "Ann" }, "visuals": { "avatarImage": null } });
        let liked = json!({ "__typename": "Playlist", "uri": "spotify:playlist:x", "name": "Titres likés", "format": "liked-songs" });
        let episode = json!({ "__typename": "Episode", "uri": "spotify:episode:e", "name": "Talk" });
        let items = vec![
            json!({ "uri": "spotify:section:s", "data": { "__typename": "HomeShortsSectionData" }, "sectionItems": { "items": [{ "content": { "data": liked } }, { "content": { "__typename": "UnknownType" } }] } }),
            section("HomeGenericSectionData", "Made For {0}", "Conçu pour Ann", vec![mix]),
            section("HomeGenericSectionData", "Recently played", "Écoutés récemment", vec![album.clone(), artist]),
            section("HomeGenericSectionData", "Episodes you might like", "", vec![episode]),
            section("HomeGenericSectionData", "Best of {0}", "Le meilleur", vec![album.clone()]),
            section("HomeFeedBaselineSectionData", "", "", vec![album]),
        ];
        let reply = json!({ "data": { "home": { "sectionContainer": { "sections": { "items": items } } } } });
        assert_eq!(address_of_liked(&reply), Some("spotify:playlist:x"));
        let shelves = read(&reply);
        assert_eq!(
            shelves.iter().map(|s| (s.key.as_str(), s.title.as_str())).collect::<Vec<_>>(),
            [("shortcuts", ""), ("made", "Conçu pour Ann"), ("recent", "Écoutés récemment"), ("abc", "Le meilleur")]
        );
        assert_eq!((shelves[0].things[0].id.as_str(), shelves[0].things.len()), ("liked", 1));
        assert_eq!(
            shelves[1].things[0],
            Thing { id: "spotify:playlist:m".into(), name: "Mix".into(), by: "Ann, Bob and more".into(), cover: "https://p/m".into(), ..Default::default() }
        );
        assert_eq!(
            (shelves[2].things[0].by.as_str(), shelves[2].things[0].by_uri.as_str(), shelves[2].things[0].cover.as_str()),
            ("Ann, Bob", "spotify:artist:ann", "right")
        );
        assert_eq!((shelves[2].things[1].by.as_str(), shelves[2].things[1].cover.as_str()), ("Artist", ""));
    }

    #[test]
    fn an_answer_of_another_shape_gives_nothing() {
        let refused = json!({ "errors": [{ "message": "PersistedQueryNotFound" }] });
        assert!(read(&refused).is_empty() && address_of_liked(&refused).is_none());
        assert!(read(&json!({ "data": { "home": { "sectionContainer": { "sections": { "items": [{}, { "data": { "__typename": "HomeGenericSectionData" } }] } } } } })).is_empty());
    }
}
