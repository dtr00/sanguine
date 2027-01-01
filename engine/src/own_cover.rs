//! A picture of the person's own as the cover of one of their playlists. The engine has them pick a file and hands Spotify what the
//! window makes of it, which has what reads pictures already.

use librespot_core::Session;
use librespot_protocol::playlist4_external::{RegisterPlaylistImageRequest, RegisterPlaylistImageResponse};
use protobuf::Message as _;

use crate::library::{self, Edit, Fail};
use crate::platform::{self, dialog::Pick};
use crate::protocol::{Ask, Tell};
use crate::{Shared, cover, failed, net, others, sync, tell, themes};

/// What the address of a cover made here starts with, until Spotify has one for it. Nobody can be asked for it.
pub const MADE: &str = "https://made-here.invalid/";

/// The largest file that is looked at. A photo of a good camera takes half of that.
const MOST_BYTES: u64 = 40 * 1024 * 1024;

/// Has the person pick a picture for playlist `id`.
pub async fn pick(id: String) {
    let file = match platform::dialog::open(Pick::Cover).await {
        Ok(Some(file)) => file,
        Ok(None) => return,
        Err(e) => return themes::no_dialog(&e),
    };
    let refuse = |why, fix| tell(Tell::Notice { why, fix, of: None });
    let Some(about) = std::fs::metadata(&file).ok().filter(|about| about.is_file()) else {
        return refuse("Couldn’t read the picture", "Try another one");
    };
    if about.len() > MOST_BYTES {
        return refuse("This picture is too large", "40 MB is the most");
    }
    let made = others::random_name().ok().map(|name| format!("{MADE}{name}"));
    let to = made.as_deref().and_then(cover::place);
    // Without it the window says that the cover couldn’t be saved.
    let _ = std::fs::create_dir_all(cover::dir());
    let (Some(made), Some(to), Some(path)) = (made, to.as_ref().and_then(|t| t.to_str()), file.to_str()) else {
        return refuse("Couldn’t read the picture", "Try another one");
    };
    tell(Tell::CoverPicked { id, path: path.into(), to: to.into(), made });
}

/// Gives playlist `id` the cover the window made at the address `made`, as `of` asked. Answers whether it worked, and says why when it
/// didn't.
pub async fn set(shared: &Shared, session: &Session, id: &str, made: &str, of: Ask) -> bool {
    const SORRY: &str = "Couldn’t change the cover";
    let Some(jpeg) = read_made(made) else {
        // The saved pictures were cleared meanwhile.
        tell(Tell::Notice { why: SORRY, fix: "Choose the picture again", of: None });
        return false;
    };
    let picture = match hand_over(session, id, jpeg).await {
        Ok(picture) => picture,
        Err(e) => {
            refused(e, SORRY, of);
            return false;
        }
    };
    if !sync::change_or(shared, session, id, Edit::Cover(Some(picture.clone())), |e| refused(e, SORRY, of)).await {
        return false;
    }
    match library::picture(session, id).await {
        Ok((name, cover)) if name == picture => tell(Tell::CoverTaken { made: made.into(), cover }),
        // Changed elsewhere meanwhile.
        Ok(_) => {}
        Err(e) => log::warn!("where a new cover is: {e}"),
    }
    true
}

/// Takes the cover of playlist `id` away, as `of` asked. Answers the same.
pub async fn remove(shared: &Shared, session: &Session, id: &str, of: Ask) -> bool {
    sync::change_or(shared, session, id, Edit::Cover(None), |e| refused(e, "Couldn’t remove the cover", of)).await
}

fn read_made(made: &str) -> Option<Vec<u8>> {
    if !made.starts_with(MADE) {
        return None;
    }
    std::fs::read(cover::saved(made)?).ok()
}

/// Says why a cover stays as it was: `sorry`, unless trying again would come to nothing.
fn refused(e: Fail, sorry: &'static str, of: Ask) {
    let (why, fix) = if e.is::<Unwanted>() {
        ("Spotify didn’t take this picture", "Try another one")
    } else if library::forbidden(&e) {
        ("You can’t change this playlist’s cover", "")
    } else {
        return failed("cover", e, sorry, of);
    };
    log::error!("cover: {e}");
    tell(Tell::Notice { why, fix, of: None });
}

/// Where Spotify takes the pictures of playlists.
const PICTURES_GO: &str = "https://image-upload.spotify.com/v4/playlist";

/// Spotify looked at a picture and doesn't want it.
#[derive(Debug)]
struct Unwanted(u16);

impl std::fmt::Display for Unwanted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the picture was turned down with {}", self.0)
    }
}

impl std::error::Error for Unwanted {}

/// Hands Spotify a JPEG for playlist `id`, and answers its name for it. The playlist stays as it is until it is changed.
async fn hand_over(session: &Session, id: &str, jpeg: Vec<u8>) -> Result<Vec<u8>, Fail> {
    let list = library::playlist_id(id)?;
    let headers = [("content-type", "image/jpeg"), ("accept", "application/json")];
    let (status, reply) = net::signed(session, "POST", PICTURES_GO, &headers, jpeg).await?;
    if matches!(status, 400 | 413 | 415 | 422) {
        return Err(Box::new(Unwanted(status)));
    }
    let token = upload_token(&reply).filter(|_| matches!(status, 200..300)).ok_or_else(|| format!("handing the picture over: {status}"))?;
    let mut request = RegisterPlaylistImageRequest::new();
    request.set_upload_token(token);
    let endpoint = format!("/playlist/v2/playlist/{}/register-image", list.to_base62());
    let bytes = library::asked(session.spclient().request_with_protobuf(&http::Method::POST, &endpoint, None, &request)).await?;
    let picture = RegisterPlaylistImageResponse::parse_from_bytes(&bytes)?.picture().to_vec();
    if picture.is_empty() { Err("Spotify has no name for the picture".into()) } else { Ok(picture) }
}

fn upload_token(reply: &[u8]) -> Option<String> {
    let reply: serde_json::Value = serde_json::from_slice(reply).ok()?;
    reply["uploadToken"].as_str().filter(|t| !t.is_empty()).map(String::from)
}

/// Deletes the cover made at the address `made`. Spotify has it now, at an address of its own.
pub fn forget(made: &str) {
    if let Some(file) = cover::saved(made) {
        let _ = std::fs::remove_file(file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_word_for_a_picture_handed_over_is_read() {
        assert_eq!(upload_token(br#"{"uploadToken":"ab.1.cd"}"#).as_deref(), Some("ab.1.cd"));
        for odd in ["", "{}", r#"{"uploadToken":""}"#, r#"{"uploadToken":7}"#, "<html>"] {
            assert_eq!(upload_token(odd.as_bytes()), None, "{odd}");
        }
    }

    #[test]
    fn a_cover_made_here_has_a_file_of_its_own_and_an_address_nobody_is_asked_for() {
        let made = format!("{MADE}{}", others::random_name().unwrap());
        let file = cover::place(&made).unwrap();
        assert_eq!(file.parent(), Some(cover::dir().as_path()));
        assert_eq!(file.file_name().and_then(|n| n.to_str()), made.strip_prefix(MADE));
    }
}

/// Tries covers on a real account, for `scripts/check-cover`. It makes a private playlist of its own, changes nothing else, takes that
/// out of the library at the end, and says no names and no addresses.
#[cfg(test)]
mod on_the_account {
    use std::time::Duration;

    use base64::Engine;
    use librespot_core::{SessionConfig, authentication::Credentials, spclient::RequestStrategy};

    use super::*;
    use crate::library::in_time;

    /// Green over blue, 300 pixels each way.
    const PICTURE: &str = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAA0JCgsKCA0LCgsODg0PEyAVExISEyccHhcgLikxMC4pLSwzOko+MzZGNywtQFdBRkxOUlNSMj5aYVpQYEpRUk//2wBDAQ4ODhMREyYVFSZPNS01T09PT09PT09PT09PT09PT09PT09PT09PT09PT09PT09PT09PT09PT09PT09PT09PT0//wAARCAEsASwDASIAAhEBAxEB/8QAFgABAQEAAAAAAAAAAAAAAAAAAAEC/8QAFRABAQAAAAAAAAAAAAAAAAAAABH/xAAYAQEBAQEBAAAAAAAAAAAAAAAAAgEEBv/EABURAQEAAAAAAAAAAAAAAAAAAAAR/9oADAMBAAIRAxEAPwCCDijzEUQIRRAhFECEUQIRRAhFECEUQIRRAhFECEUQIRRAhFECEUQIRRAhFECEUQIRRAhFECEZEFRqiBBRAgogQUQIKIEFECCiBBRAgogQUQIKIEFECCiBBRAgogQUQIKIEFECCDIqKaGQg0MhBoZCDQyEGhkINDIQaGQg0MhBoZCDQyEGhkINDIQaGQg0MhBoZCDQyEGhkINDIQSlQUpaVAFpUAWlQBaVAFpUAWlQBaVAFpUAWlQBaVAFpUAWlQBaVAFpUAWlQBaVAFpUAWlQBKVBUUtKgQWlQILSoEFpUCC0qBBaVAgtKgQWlQILSoEFpUCC0qBBaVAgtKgQWlQILSoEFpUCC0qBBaVAggzSqjWhmlINDNKQaGaUg0M0pBoZpSDQzSkGhmlINDNKQaGaUg0M0pBoZpSDQzSkGhmlINDNKQaGaUg0M0pBoZpSDQzSkEEFRSiBBRAgogQUQIKIEFECCiBBRAgogQUQIKIEFECCiBBRAgogQUQIKIEFECCUrIuKapWQg1SshBqlZCDVKyEGqVkINUrIQapWQg1SshBqlZCDVKyEGqVkINUrIQapWQg1SshBqlZCDVKyEGqVkINUrIQQQVGqIEFECCiBBRAgogQUQIKIEFECCiBBRAgogQUQIKIEFECCiBBRAgogQUQIIMioqNDIQjQyEI0MhCNDIQjQyEI0MhCNDIQjQyEI0MhCNDIQjQyEI0MhCNDIQjQyEI0MhCNDIQjQyEI0MhCIJSqilEpSCiUpBRKUgolKQUSlIKJSkFEpSCiUpBRKUgolKQUSlIKJSkFEpSCiUpBRKUgolKQUSlIKJSkEEFRUUQIRRAhFECEUQIRRAhFECEUQIRRAhFECEUQIRRAhFECEUQIRRAhFECEUQIRRAhFECEZpUFRq0qBBaVAgtKgQWlQILSoEFpUCC0qBBaVAgtKgQWlQILSoEFpUCC0qBBaVAgtKgQWlQILSoEFpUCCUqCopaVAgtKgQWlQILSoEFpUCC0qBBaVAgtKgQWlQILSoEFpUCC0qBBaVAgtKgQWlQILSoEFpUCC0qBBkSlVGqJSkFEpSCiUpBRKUgolKQUSlIKJSkFEpSCiUpBRKUgolKQUSlIKJSkFEpSCiUpBRKUgolKQUSlIIIKioogQiiBCKIEIogQiiBCKIEIogQiiBCKIEIogQiiBCKIEIogQiiBCKIEIogQiiBCKIEIgyKimhkINDIQaGQg0MhBoZCDQyEGhkINDIQaGQg0MhBoZCDQyEGhkINDIQaGQg0MhBoZCDQyEEEFRSiBBRAgogQUQIKIEFECCiBBRAgogQUQIKIEFECCiBBRAgogQUQIKIEFECCUrIqNapWQg1SshBqlZCDVKyEGqVkINUrIQapWQg1SshBqlZCDVKyEGqVkINUrIQapWQg1SshBqlZCDVKyEGqVkINUrIQf/Z";

    /// Four songs of different albums, which is what Spotify makes a cover of.
    const SONGS: [&str; 4] = ["4uLU6hMCjMI75M1A2tKUQC", "11dFghVXANMlKmJXsNCbNl", "7ouMYWpwJ422jRcDASZB7P", "3n3Ppam7vgaVa1iaRUc9Lp"];

    async fn edit(session: &Session, id: &str, edit: Edit) -> Result<(), Fail> {
        let list = library::playlist_id(id)?;
        let rows = library::rows(session, &list).await?;
        let (ops, _) = library::plan(&rows.uris, &edit)?.ok_or("nothing to change")?;
        library::change(session, &list, &rows.revision, ops).await?;
        Ok(())
    }

    /// Says what cover Spotify has for the playlist, in the list of all of them and by itself, now and a little later.
    async fn look(session: &Session, id: &str, when: &str) -> Result<(), Fail> {
        for wait in [0, 4] {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let listed = library::root(session).await?.playlists.into_iter().find(|p| p.id == id).ok_or("it isn't in the library")?;
            let alone = library::about(session, id).await?;
            let kind = |url: &str| match url.split('/').nth(2) {
                None => "none".to_string(),
                Some(host) => format!("one at {host}"),
            };
            println!(
                "{when}, after {wait} s: in the library {} (someone's own: {}), by itself {} (someone's own: {})",
                kind(&listed.cover),
                listed.pictured,
                kind(&alone.cover),
                alone.pictured
            );
            if !listed.cover.is_empty() {
                let (status, bytes) = net::send(session, "GET", &listed.cover, &[], Vec::new()).await?;
                println!("  it downloads: {}, {} bytes", status == 200, bytes.len());
            }
        }
        Ok(())
    }

    async fn run(session: &Session, id: &str) -> Result<(), Fail> {
        edit(session, id, Edit::Add(SONGS.iter().map(|s| format!("spotify:track:{s}")).collect())).await?;
        look(session, id, "with songs alone").await?;
        let jpeg = base64::engine::general_purpose::STANDARD.decode(PICTURE)?;
        let picture = hand_over(session, id, jpeg).await.map_err(|e| format!("handing the picture over: {e}"))?;
        println!("Spotify took the picture and has a name of {} bytes for it", picture.len());
        edit(session, id, Edit::Cover(Some(picture.clone()))).await.map_err(|e| format!("setting the cover: {e}"))?;
        let (name, cover) = library::picture(session, id).await?;
        println!("asked at once, the playlist has that picture: {}, with an address: {}", name == picture, !cover.is_empty());
        look(session, id, "with the cover").await?;
        edit(session, id, Edit::Cover(None)).await.map_err(|e| format!("removing the cover: {e}"))?;
        look(session, id, "without it again").await
    }

    #[tokio::test]
    #[ignore = "it is for a real account"]
    async fn check() -> Result<(), String> {
        let named = std::path::PathBuf::from(std::env::var_os("SANGUINE_CHECK_FOLDER").ok_or("name Sanguine's folder")?);
        let folder = if named.join("engine").is_dir() { named.join("engine") } else { named };
        let login = std::fs::read(folder.join("credentials.json")).map_err(|_| "there is no login in that folder")?;
        let login: Credentials = serde_json::from_slice(&login).map_err(|_| "the login couldn't be read")?;
        // Under a name of its own, so that the Sanguine that is open keeps its connection. Without a cache nothing is saved.
        let name = others::random_name().map_err(|e| e.to_string())?;
        let session = Session::new(SessionConfig { device_id: format!("{name:0>40}"), ..Default::default() }, None);
        session.spclient().set_strategy(RequestStrategy::TryTimes(1));
        in_time(session.connect(login, false)).await.map_err(|e| format!("couldn't log in: {:?}", e.kind))?;
        let id = library::create(&session, "Sanguine cover check", false).await.map_err(|e| format!("making the playlist, LOOK WHETHER IT IS THERE: {e}"))?;
        println!("made a private playlist");
        let done = run(&session, &id).await;
        let gone = library::delete(&session, &id).await;
        println!("the playlist is out of the library again: {}", gone.is_ok());
        session.shutdown();
        gone.map_err(|e| format!("REMOVE THE PLAYLIST \"Sanguine cover check\" BY HAND: {e}"))?;
        done.map_err(|e| e.to_string())
    }
}
