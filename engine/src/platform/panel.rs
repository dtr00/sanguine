//! When the system's now-playing panel shows what, on macOS and Windows. Each has its own `Panel` in its `media`. Linux's
//! desktops ask for what they show instead, so it needs none of this.

use std::future::Future;

use tokio::sync::watch;

use crate::protocol::{Player, Song, Status};
use crate::sound::place;

/// The system's panel, once it is open.
pub trait Panel {
    /// Shows another song, or more of what is known of it. The picture that was there goes, unless it is to `keep_picture`.
    fn song(&mut self, song: &Song, keep_picture: bool);
    /// Gives the song that shows its picture.
    fn picture(&mut self, file: &[u8]);
    /// Says whether it plays, how far it is and how long, in ms. Told last, after a song or a picture.
    fn place(&mut self, status: Status, at: u32, length: u32);
    /// Shows nothing until the next song.
    fn hide(&mut self);
}

/// Whether a song in this state is enough to open the panel, which takes the media keys and about a megabyte. On Linux one that is
/// paused from last time is, too: with `Status::Paused` here the play key would work right after Sanguine opens.
fn opens_the_panel(status: Status) -> bool {
    matches!(status, Status::Loading | Status::Playing)
}

/// Shows what plays, until the news stops. The panel is opened for the first song, and only when it is this copy's turn.
#[cfg(not(target_os = "linux"))]
pub fn start<P: Panel + Send + 'static>(shared: &std::sync::Arc<crate::Shared>, open: impl FnOnce() -> Option<P> + Send + 'static) {
    let (news, shared) = (shared.news.subscribe(), shared.clone());
    let picture = move |url: String| {
        let (done, file) = tokio::sync::oneshot::channel();
        // On its own, as the window may come to wait for the same picture when this song is passed over. Logging out ends it.
        let account = shared.clone();
        shared.spawn(async move {
            let _ = done.send(crate::cover::file(&account, &url).await);
        });
        async move { std::fs::read(file.await.ok()??).ok() }
    };
    // Tried once: a system that has no panel won't have one for the next song.
    let (mut turn, mut open) = (Turn::default(), Some(open));
    tokio::spawn(stay(news, move || if turn.ours() { open.take()?() } else { None }, picture));
}

async fn stay<P: Panel, F: Future<Output = Option<Vec<u8>>>>(
    mut news: watch::Receiver<Player>,
    mut open: impl FnMut() -> Option<P>,
    picture: impl Fn(String) -> F,
) {
    let mut panel: Option<P> = None;
    let mut shown = Player::default();
    let mut coming = None;
    loop {
        let now = news.borrow_and_update().clone();
        if panel.is_none() && now.track != Song::default() && opens_the_panel(now.status) {
            panel = open();
        }
        if let Some(panel) = &mut panel {
            if now.track == Song::default() {
                if shown.track != now.track {
                    panel.hide();
                    coming = None;
                }
            } else {
                if shown.track != now.track {
                    let same_picture = !now.track.cover.is_empty() && shown.track.cover == now.track.cover;
                    panel.song(&now.track, same_picture);
                    if !same_picture {
                        coming = (!now.track.cover.is_empty()).then(|| Box::pin(picture(now.track.cover.clone())));
                    }
                }
                if shown.track != now.track || (shown.status, shown.position_ms, shown.at_ms) != (now.status, now.position_ms, now.at_ms) {
                    panel.place(now.status, place(&now, crate::now_ms()), now.track.ms);
                }
            }
            shown = now;
        }
        tokio::select! {
            changed = news.changed() => if changed.is_err() {
                return;
            },
            Some(file) = async { Some(coming.as_mut()?.await) } => {
                coming = None;
                if let (Some(panel), Some(file)) = (&mut panel, file) {
                    panel.picture(&file);
                    panel.place(shown.status, place(&shown, crate::now_ms()), shown.track.ms);
                }
            }
        }
    }
}

/// Which copy of Sanguine has the panel: the one that held this file first, until it ends. Another one asks again with each
/// change of what it plays.
#[cfg(not(target_os = "linux"))]
#[derive(Default)]
struct Turn(Option<std::fs::File>);

#[cfg(not(target_os = "linux"))]
impl Turn {
    fn ours(&mut self) -> bool {
        if self.0.is_none() {
            let folder = super::data_home();
            let file = std::fs::create_dir_all(&folder)
                .and_then(|_| std::fs::File::options().write(true).create(true).truncate(false).open(folder.join("media-keys")));
            self.0 = file.ok().filter(|f| f.try_lock().is_ok());
        }
        self.0.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct Heard(Rc<RefCell<Vec<String>>>);

    impl Heard {
        fn note(&self, what: String) {
            self.0.borrow_mut().push(what);
        }

        /// What the panel was told since the last look, once everything else has had its turn.
        async fn since(&self) -> Vec<String> {
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            self.0.take()
        }
    }

    impl Panel for Heard {
        fn song(&mut self, song: &Song, keep_picture: bool) {
            self.note(format!("{}{}", song.title, if keep_picture { ", same picture" } else { "" }));
        }

        fn picture(&mut self, file: &[u8]) {
            self.note(String::from_utf8_lossy(file).into());
        }

        fn place(&mut self, status: Status, at: u32, length: u32) {
            self.note(format!("{status:?} {at} of {length}"));
        }

        fn hide(&mut self) {
            self.note("hidden".into());
        }
    }

    fn paused(title: &str, cover: &str) -> Player {
        let track = Song { title: title.into(), cover: cover.into(), ms: 9000, ..Default::default() };
        Player { status: Status::Paused, track, position_ms: 500, ..Default::default() }
    }

    fn with(p: &Player, status: Status) -> Player {
        // Far ahead, so that the clock doesn't move it.
        Player { status, at_ms: u64::MAX, ..p.clone() }
    }

    #[tokio::test]
    async fn the_panel_opens_with_the_first_song_that_plays_and_follows_it() {
        let (heard, turn, opened) = (Heard::default(), Rc::new(Cell::new(false)), Rc::new(Cell::new(0)));
        let (news, told) = watch::channel(Player::default());
        let open = {
            let (heard, turn, opened) = (heard.clone(), turn.clone(), opened.clone());
            move || {
                opened.set(opened.get() + 1);
                turn.get().then(|| heard.clone())
            }
        };
        let running = stay(news.subscribe(), open, |url| async move { (url != "none").then(|| format!("picture {url}").into_bytes()) });
        drop(told);
        let steps = async {
            let (one, two, three) = (paused("One", "a"), paused("Two", "a"), paused("Three", "none"));
            news.send_replace(one.clone());
            assert_eq!((heard.since().await, opened.get()), (vec![], 0), "a song that is paused from last time opens nothing");
            news.send_replace(with(&one, Status::Loading));
            assert_eq!((heard.since().await, opened.get()), (vec![], 1), "another copy has the keys");
            turn.set(true);
            news.send_replace(with(&one, Status::Playing));
            assert_eq!(heard.since().await, ["One", "Playing 500 of 9000", "picture a", "Playing 500 of 9000"]);
            news.send_replace(Player { volume: 7, ..with(&one, Status::Playing) });
            assert_eq!(heard.since().await, Vec::<String>::new(), "the panel shows no volume");
            news.send_replace(with(&one, Status::Paused));
            assert_eq!(heard.since().await, ["Paused 500 of 9000"]);
            news.send_replace(with(&two, Status::Playing));
            assert_eq!(heard.since().await, ["Two, same picture", "Playing 500 of 9000"]);
            news.send_replace(with(&three, Status::Playing));
            assert_eq!(heard.since().await, ["Three", "Playing 500 of 9000"], "a picture that can't be had is left out");
            news.send_replace(Player::default());
            assert_eq!(heard.since().await, ["hidden"]);
            news.send_replace(Player { volume: 8, ..Default::default() });
            assert_eq!((heard.since().await, opened.get()), (vec![], 2));
            news.send_replace(with(&paused("Four", ""), Status::Playing));
            assert_eq!(heard.since().await, ["Four", "Playing 500 of 9000"], "the picture from before is not kept for one that has none");
        };
        tokio::select! { biased; _ = steps => {}, _ = running => panic!("it ended by itself") }
    }

    #[tokio::test]
    async fn a_picture_that_comes_late_is_not_given_to_the_next_song() {
        let heard = Heard::default();
        let (news, told) = watch::channel(with(&paused("One", "slow"), Status::Playing));
        let picture = |url: String| async move {
            if url == "slow" {
                std::future::pending::<()>().await;
            }
            Some(url.into_bytes())
        };
        let steps = async {
            assert_eq!(heard.since().await, ["One", "Playing 500 of 9000"]);
            news.send_replace(with(&paused("Two", "quick"), Status::Playing));
            assert_eq!(heard.since().await, ["Two", "Playing 500 of 9000", "quick", "Playing 500 of 9000"]);
        };
        tokio::select! { biased; _ = steps => {}, _ = stay(told, || Some(heard.clone()), picture) => panic!("it ended by itself") }
    }
}
