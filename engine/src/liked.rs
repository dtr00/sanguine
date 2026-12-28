//! Spotify's player calls Liked Songs by the address of a playlist that Spotify made for the account, whatever address they were
//! asked for by. It is known here so that the window is told of its own page. Its name doesn't tell, as that is in the account's
//! language, and other playlists by Spotify have addresses that begin the same.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use crate::library::Fail;
use crate::protocol::Player;
use crate::{Shared, ahead, cache, library, lock};

/// What Spotify calls that playlist's kind.
pub const FORMAT: &str = "liked-songs";

/// How the addresses of the playlists that Spotify makes begin.
const BY_SPOTIFY: &str = "spotify:playlist:37i9dQZF1";

/// How long to leave Spotify alone after it gave no answer.
const PAUSE: Duration = Duration::from_secs(60);

/// Notes the address, and corrects what the window was told before it was known.
pub fn learn(shared: &Shared, address: &str) {
    if std::mem::replace(&mut *lock(&shared.liked), address.into()) != address {
        cache::save_liked(address);
        shared.change(|_| {});
    }
}

/// Has the player play from the window's page where it named that playlist.
pub fn name(shared: &Shared, p: &mut Player) {
    if !p.context.is_empty() && p.context == *lock(&shared.liked) {
        p.context = ahead::LIKED.into();
    }
}

/// Looks up the playlists by Spotify that are played, here or on another device, for as long as the address isn't known: its
/// home page usually says it, but not everyone has Liked Songs there.
pub async fn stay(shared: Arc<Shared>) {
    look(&shared, |id| {
        let shared = shared.clone();
        async move {
            let session = shared.session_soon().await.ok_or("no connection to Spotify")?;
            library::read(&session, || library::format(&session, &id)).await
        }
    })
    .await
}

/// Each is asked about until Spotify answers, with its kind or a plain no. `ask` answers the kind.
async fn look<F: Future<Output = Result<String, Fail>>>(shared: &Shared, ask: impl Fn(String) -> F) {
    let mut others = HashSet::new();
    let mut news = shared.news.subscribe();
    loop {
        let may_be = |p: &Player| {
            p.context.starts_with(BY_SPOTIFY)
                && !others.contains(&p.context)
                && lock(&shared.liked).is_empty()
                && !lock(&shared.known.listed).contains(&p.context)
        };
        let Ok(id) = news.wait_for(may_be).await.map(|p| p.context.clone()) else { return };
        match ask(id.clone()).await {
            Ok(format) if format == FORMAT => learn(shared, &id),
            Err(e) if !library::said_no(&e) => {
                log::warn!("what is played from: {e}");
                tokio::time::sleep(PAUSE).await;
            }
            _ => {
                others.insert(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const LIKED: &str = "spotify:playlist:37i9dQZF1F0000000000Li";
    const TOP: &str = "spotify:playlist:37i9dQZF1F0000000000Tp";
    const GONE: &str = "spotify:playlist:37i9dQZF1F0000000000Gn";

    fn engine() -> Arc<Shared> {
        Arc::new(Shared::new(librespot_core::cache::Cache::new(None::<&str>, None, None, None).unwrap(), 50))
    }

    /// The player says that it plays from `context`. Answers what the window is told.
    fn plays(shared: &Shared, context: &str) -> String {
        shared.change(|p| (p.context, p.position_ms) = (context.into(), p.position_ms + 1));
        page(shared)
    }

    fn page(shared: &Shared) -> String {
        shared.news.borrow().context.clone()
    }

    #[test]
    fn the_playlist_of_liked_songs_is_the_windows_page() {
        let shared = engine();
        assert_eq!(plays(&shared, ""), "");
        // Said before it is known, as right after a login or by the version before an update.
        assert_eq!(plays(&shared, LIKED), LIKED);
        learn(&shared, LIKED);
        assert_eq!(page(&shared), "liked");
        assert_eq!(cache::liked(), LIKED);
        for (context, told) in [(TOP, TOP), (LIKED, "liked"), ("spotify:album:a", "spotify:album:a"), ("", "")] {
            assert_eq!(plays(&shared, context), told);
        }
    }

    #[tokio::test]
    async fn the_next_account_has_an_address_of_its_own() {
        let shared = engine();
        learn(&shared, LIKED);
        crate::forget_account(&shared).await;
        assert_eq!((plays(&shared, LIKED), cache::liked()), (LIKED.into(), String::new()));
    }

    #[tokio::test(start_paused = true)]
    async fn without_it_on_the_home_page_a_playlist_by_spotify_is_looked_up_until_there_is_an_answer() {
        let shared = engine();
        lock(&shared.known.listed).insert("spotify:playlist:37i9dQZF1F0000000000Yr".into());
        let asked = Mutex::new(Vec::new());
        let ask = |id: String| {
            lock(&asked).push(id.clone());
            let first = lock(&asked).len() == 1;
            async move {
                match id.as_str() {
                    _ if first => Err("no answer".into()),
                    LIKED => Ok(FORMAT.into()),
                    GONE => Err(librespot_core::Error::from(librespot_core::http_client::HttpClientError::StatusCode(http::StatusCode::NOT_FOUND)).into()),
                    _ => Ok("format".into()),
                }
            }
        };
        let seen = async {
            let calm = || tokio::time::sleep(Duration::from_secs(1));
            for context in ["", "spotify:playlist:p", "spotify:album:a", "liked", "spotify:playlist:37i9dQZF1F0000000000Yr"] {
                plays(&shared, context);
                calm().await;
            }
            assert!(lock(&asked).is_empty());
            // It gave no answer the first time, and isn't asked again with every song.
            for _ in 0..5 {
                assert_eq!(plays(&shared, TOP), TOP);
                calm().await;
            }
            assert_eq!(*lock(&asked), [TOP]);
            tokio::time::sleep(PAUSE).await;
            for context in [TOP, GONE] {
                plays(&shared, context);
                calm().await;
            }
            tokio::time::sleep(PAUSE).await;
            for context in [GONE, "spotify:playlist:p", TOP, LIKED] {
                plays(&shared, context);
                calm().await;
            }
            assert_eq!(page(&shared), "liked");
            for context in [LIKED, "spotify:playlist:37i9dQZF1F0000000000Ot"] {
                plays(&shared, context);
                calm().await;
            }
            assert_eq!(*lock(&asked), [TOP, TOP, GONE, LIKED]);
        };
        tokio::select! {
            _ = look(&shared, ask) => unreachable!(),
            _ = seen => {}
        }
    }
}
