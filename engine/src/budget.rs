//! How much may be asked of Spotify that nobody asked for. Every request passes `watch`, which tells a guess from what the
//! person asked for, counts both, and hears when Spotify wants fewer of them. `ahead` decides what is guessed.
//!
//! Spotify says no numbers. librespot lets itself make 300 requests in 30 seconds; people who measured the public
//! interface, which is another one and stricter, were refused at 2 to 3 a second, and then for hours. Guesses stay under both: 60
//! in 30 seconds, `BURST` of them after a rest, and then one every `EVERY` ms.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::{lock, now_ms};

/// What a first look at Home and the library beside it takes.
const BURST: f64 = 120.0;
const EVERY: f64 = 10_000.0;
/// Left for the page under the pointer: what is only on screen isn't asked for with less than this.
const KEPT_BACK: f64 = 15.0;
/// A picture comes from servers made for that, and is small.
const PICTURE: f64 = 0.2;

/// The most in any `SHORT` ms, and for the page under the pointer.
const SHORT: u64 = 30_000;
const IN_SHORT: usize = 60;
const IN_SHORT_POINTED: usize = 75;

/// How long after the person's last request a guess waits, in ms: more may follow it.
const AFTER_PERSON: u64 = 300;

/// The first pause after Spotify refused, when it says for how long and when it doesn't, and the longest that is made of these.
/// Each in a row is twice as long as the one before.
const REFUSED: u64 = 5 * MINUTE;
const REFUSED_UNSAID: u64 = 15 * MINUTE;
const REFUSED_MOST: u64 = 4 * HOUR;
/// The same after a guess that failed or took longer than `SLOW`.
const TROUBLE: u64 = MINUTE;
const TROUBLE_MOST: u64 = 32 * MINUTE;
pub const SLOW: u64 = 3_000;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
/// A wait longer than this is a clock that was set back.
const LONGEST: u64 = 48 * HOUR;

/// What outlasts the program, so that starting it again doesn't start the budget again.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
struct Kept {
    left: f64,
    /// When that was, in Unix ms.
    at: u64,
    /// No guess before then.
    until: u64,
    /// How often Spotify refused lately. Each makes what comes after half as fast.
    refusals: u32,
    refused_at: u64,
}

impl Kept {
    const NEW: Kept = Kept { left: BURST, at: 0, until: 0, refusals: 0, refused_at: 0 };
}

impl Default for Kept {
    fn default() -> Self {
        Kept::NEW
    }
}

#[derive(Default, Debug, PartialEq, Clone, Copy)]
struct Counted {
    since: u64,
    guesses: u32,
    pictures: u32,
    asked: u32,
    refused: u32,
    troubles: u32,
}

/// What a guess is for: the page under the pointer goes before what is only on screen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum For {
    Pointed,
    /// Something changed elsewhere that shows, or that the window has ready.
    News,
    Screen,
}

/// Why a guess can't be made now, and in how many ms to look again.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Not {
    /// Something the person asked for is under way.
    Busy(u64),
    /// Enough was asked, or Spotify wants to be left alone.
    Spent(u64),
    Unseen,
}

pub struct Budget {
    kept: Kept,
    /// When the last guesses were made.
    lately: VecDeque<u64>,
    troubles: u32,
    /// The person's requests under way, and when the last one ended.
    asking: usize,
    asked_at: u64,
    seen: bool,
    hour: Counted,
}

impl Budget {
    pub const fn new() -> Budget {
        Budget {
            kept: Kept::NEW,
            lately: VecDeque::new(),
            troubles: 0,
            asking: 0,
            asked_at: 0,
            seen: false,
            hour: Counted { since: 0, guesses: 0, pictures: 0, asked: 0, refused: 0, troubles: 0 },
        }
    }

    fn every(&self) -> f64 {
        EVERY * f64::from(1u32 << self.kept.refusals.min(4))
    }

    /// Takes in the time that went by.
    fn pass(&mut self, now: u64) {
        let k = &mut self.kept;
        // The clock was set back.
        k.at = k.at.min(now);
        k.until = k.until.min(now + LONGEST);
        while k.refusals > 0 && now >= k.refused_at + HOUR && now >= k.until {
            (k.refusals, k.refused_at) = (k.refusals - 1, k.refused_at + HOUR);
        }
        // Nothing gathers while Spotify wants to be left alone.
        let from = k.at.max(k.until.min(now));
        let more = (now - from) as f64 / self.every();
        self.kept.left = (self.kept.left + more).min(BURST);
        self.kept.at = now;
        while self.lately.front().is_some_and(|at| *at + SHORT <= now || *at > now) {
            self.lately.pop_front();
        }
    }

    /// Whether a guess may begin. One that did is carried on with unless it is `held`, so the budget may go a little below nothing.
    pub fn may(&mut self, now: u64, what: For) -> Result<(), Not> {
        self.pass(now);
        if !self.seen {
            return Err(Not::Unseen);
        }
        if now < self.kept.until {
            return Err(Not::Spent(self.kept.until - now));
        }
        let (least, most) = if what == For::Screen { (KEPT_BACK, IN_SHORT) } else { (1.0, IN_SHORT_POINTED) };
        if self.kept.left < least {
            return Err(Not::Spent(((least - self.kept.left) * self.every()).ceil() as u64));
        }
        if self.lately.len() >= most {
            return Err(Not::Spent(self.lately[self.lately.len() - most] + SHORT - now));
        }
        if self.asking > 0 || now < self.asked_at + AFTER_PERSON {
            return Err(Not::Busy(AFTER_PERSON));
        }
        Ok(())
    }

    /// Whether a guess under way has to stop.
    fn held(&self, now: u64) -> bool {
        !self.seen || now < self.kept.until
    }

    fn guessed(&mut self, now: u64, picture: bool) {
        self.pass(now);
        self.count(now);
        self.kept.left -= if picture { PICTURE } else { 1.0 };
        if picture {
            self.hour.pictures += 1;
        } else {
            self.hour.guesses += 1;
            self.lately.push_back(now);
        }
    }

    /// Spotify wants fewer requests, whoever made the last one. `wait` is how long it says to wait, in ms.
    fn refused(&mut self, now: u64, wait: Option<u64>) {
        self.pass(now);
        self.count(now);
        self.hour.refused += 1;
        let k = &mut self.kept;
        // Several under way are refused together, which is once. A pause for other trouble is none.
        if k.refusals == 0 || now >= k.until {
            k.refusals += 1;
        }
        let first = if wait.is_some() { REFUSED } else { REFUSED_UNSAID };
        let ours = (first << (k.refusals - 1).min(8)).min(REFUSED_MOST);
        k.until = k.until.max(now + ours.max(wait.unwrap_or(0)));
        (k.left, k.refused_at) = (0.0, now);
        log::warn!("Spotify wants fewer requests: no guesses for {} minutes", (k.until - now).div_ceil(MINUTE));
    }

    fn went(&mut self, now: u64, well: bool) {
        if well {
            self.troubles = 0;
            return;
        }
        self.hour.troubles += 1;
        self.kept.until = self.kept.until.max(now + (TROUBLE << self.troubles.min(8)).min(TROUBLE_MOST));
        self.troubles += 1;
    }

    /// Writes down the hour that is over, for telling later how much was asked. Nothing in it says of what.
    fn count(&mut self, now: u64) {
        if now >= self.hour.since + HOUR {
            let h = std::mem::take(&mut self.hour);
            if h.since > 0 {
                log::warn!(
                    "asked of Spotify in an hour: {} ahead of time and {} pictures, {} by the person, {} refused, {} slow or failed",
                    h.guesses,
                    h.pictures,
                    h.asked,
                    h.refused,
                    h.troubles
                );
            }
            self.hour.since = now;
        }
    }
}

static BUDGET: Mutex<Budget> = Mutex::new(Budget::new());

tokio::task_local! {
    static GUESSING: ();
}

/// Runs `work` as a guess: its requests are counted against the budget, and are made once.
pub async fn as_guess<T>(work: impl Future<Output = T>) -> T {
    GUESSING.scope((), work).await
}

pub fn guessing() -> bool {
    GUESSING.try_with(|()| ()).is_ok()
}

pub fn may(what: For) -> Result<(), Not> {
    lock(&BUDGET).may(now_ms(), what)
}

pub fn seen(seen: bool) {
    lock(&BUDGET).seen = seen;
}

pub fn went(well: bool) {
    lock(&BUDGET).went(now_ms(), well);
    save();
}

pub fn refused(wait: Option<u64>) {
    lock(&BUDGET).refused(now_ms(), wait);
    save();
}

/// One of the person's requests, until it is over or given up.
struct Asking;

impl Drop for Asking {
    fn drop(&mut self) {
        let mut b = lock(&BUDGET);
        (b.asking, b.asked_at) = (b.asking - 1, now_ms());
    }
}

/// Makes one request, a `picture` or not, or answers nothing when it is a guess that has to stop. Every request goes through here.
pub async fn watch<T>(picture: bool, request: impl Future<Output = T>) -> Option<T> {
    let now = now_ms();
    if guessing() {
        {
            let mut b = lock(&BUDGET);
            if b.held(now) {
                return None;
            }
            b.guessed(now, picture);
        }
        return Some(request.await);
    }
    // Pictures come from elsewhere, and one after another for as long as a list is scrolled.
    let _asking = (!picture).then(|| {
        let mut b = lock(&BUDGET);
        b.count(now);
        (b.asking, b.hour.asked) = (b.asking + 1, b.hour.asked + 1);
        Asking
    });
    Some(request.await)
}

fn file() -> PathBuf {
    crate::data_dir().join("budget.json")
}

pub fn read_kept() {
    if let Some(kept) = std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()) {
        lock(&BUDGET).kept = kept;
    }
}

fn save() {
    let kept = lock(&BUDGET).kept;
    crate::cache::save(file(), &kept);
}

/// Hears librespot say that it was refused: it waits up to ten seconds by itself and then tells nobody else.
pub struct Listening(pub env_logger::Logger);

impl log::Log for Listening {
    fn enabled(&self, about: &log::Metadata) -> bool {
        self.0.enabled(about)
    }

    fn log(&self, record: &log::Record) {
        if record.target().starts_with("librespot_core::http_client")
            && let Some(wait) = told_to_wait(&record.args().to_string())
        {
            refused(Some(wait));
        }
        self.0.log(record);
    }

    fn flush(&self) {
        self.0.flush();
    }
}

fn told_to_wait(words: &str) -> Option<u64> {
    let seconds: u64 = words.strip_prefix("Rate limited by service, retrying in ")?.split(' ').next()?.parse().ok()?;
    Some(seconds * 1000)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    const T: u64 = 1_000 * HOUR;

    /// Has the program's own budget be `left` requests and no more for some minutes.
    pub fn only(left: f64) {
        *lock(&BUDGET) = Budget { kept: Kept { left, at: now_ms(), until: 0, refusals: 4, refused_at: now_ms() }, ..seen_budget() };
    }

    /// How many guesses, refusals and slow or failed ones there were.
    pub fn counts() -> (u32, u32, u32) {
        let hour = lock(&BUDGET).hour;
        (hour.guesses, hour.refused, hour.troubles)
    }

    pub fn seen_budget() -> Budget {
        Budget { seen: true, ..Budget::new() }
    }

    impl Budget {
        /// For going through an hour in a test.
        pub fn spend(&mut self, now: u64) {
            self.guessed(now, false);
        }
    }

    /// Makes as many guesses as may be made up to `until`, looking every 100 ms.
    fn all(b: &mut Budget, what: For, from: u64, until: u64) -> Vec<u64> {
        let mut made = Vec::new();
        for now in (from..until).step_by(100) {
            if b.may(now, what).is_ok() {
                b.guessed(now, false);
                made.push(now - from);
            }
        }
        made
    }

    #[test]
    fn a_burst_and_then_a_steady_rate_never_more_than_60_in_30_seconds() {
        let mut b = seen_budget();
        let made = all(&mut b, For::Screen, T, T + 3 * HOUR);
        let within = |from: u64, for_: u64| made.iter().filter(|at| (from..from + for_).contains(*at)).count();
        for at in &made {
            assert!(within(*at, SHORT) <= IN_SHORT);
        }
        // The worst there can be: this many in the first hour, and in each one after.
        assert_eq!((within(0, 30_000), within(0, HOUR), within(HOUR, HOUR)), (60, 465, 360));
    }

    #[test]
    fn the_page_under_the_pointer_has_some_left_for_it() {
        let mut b = seen_budget();
        all(&mut b, For::Screen, T, T + 10 * MINUTE);
        let now = T + 10 * MINUTE;
        assert!(matches!(b.may(now, For::Screen), Err(Not::Spent(_))) && b.may(now, For::Pointed).is_ok());
    }

    #[test]
    fn nothing_is_guessed_unseen_or_beside_what_the_person_asked_for() {
        let mut b = seen_budget();
        b.seen = false;
        assert_eq!(b.may(T, For::Pointed), Err(Not::Unseen));
        assert!(b.held(T));
        b.seen = true;
        b.asking = 1;
        assert!(matches!(b.may(T, For::Pointed), Err(Not::Busy(_))) && !b.held(T));
        (b.asking, b.asked_at) = (0, T);
        assert!(matches!(b.may(T + 299, For::Pointed), Err(Not::Busy(_))) && b.may(T + 300, For::Pointed).is_ok());
    }

    #[test]
    fn a_refusal_stops_all_guesses_for_as_long_as_spotify_says_and_then_starts_slower() {
        let mut b = seen_budget();
        // Shorter than our own pause, and longer.
        b.refused(T, Some(7_000));
        assert_eq!(b.may(T, For::Pointed), Err(Not::Spent(REFUSED)));
        assert!(b.held(T));
        let mut b = seen_budget();
        b.refused(T, Some(22 * HOUR));
        // Those that were under way with it don't count again.
        b.refused(T + 10, Some(1_000));
        assert_eq!((b.kept.refusals, b.may(T, For::Pointed)), (1, Err(Not::Spent(22 * HOUR))));
        let after = T + 22 * HOUR;
        // It starts from nothing.
        assert!(matches!(b.may(after, For::Pointed), Err(Not::Spent(_))));
        let mut b = seen_budget();
        b.refused(T, None);
        let from = T + REFUSED_UNSAID;
        let made = all(&mut b, For::Pointed, from, from + 40 * MINUTE).len();
        assert_eq!(made, 40 * 60 / 20 - 1, "half as fast, from nothing");
        // Another one is twice as long, up to a point, and an hour without any makes up for one.
        let second = from + 41 * MINUTE;
        b.refused(second, None);
        assert_eq!((b.kept.until - second, b.every()), (2 * REFUSED_UNSAID, 4.0 * EVERY));
        b.pass(second + 3 * HOUR);
        assert_eq!((b.kept.refusals, b.every()), (0, EVERY));
        for longest in [15, 30, 60, 120, 240, 240] {
            let now = b.kept.until.max(second + 3 * HOUR);
            b.kept.refused_at = now;
            b.refused(now, None);
            assert_eq!(b.kept.until - now, longest * MINUTE);
        }
    }

    #[test]
    fn trouble_makes_longer_and_longer_pauses_until_one_goes_well() {
        let mut b = seen_budget();
        let mut now = T;
        for minutes in [1, 2, 4, 8, 16, 32, 32] {
            b.went(now, false);
            assert_eq!(b.kept.until - now, minutes * MINUTE);
            now = b.kept.until;
        }
        b.went(now, true);
        b.went(now, false);
        assert_eq!(b.kept.until - now, MINUTE);
        assert_eq!(b.kept.refusals, 0);
        // A refusal during that is the first.
        b.refused(now + 1, None);
        assert_eq!((b.kept.refusals, b.kept.until - now - 1), (1, REFUSED_UNSAID));
    }

    #[test]
    fn starting_again_or_a_clock_set_back_gives_no_new_budget() {
        let mut b = seen_budget();
        all(&mut b, For::Screen, T, T + MINUTE * 10);
        b.refused(T + MINUTE * 10, Some(HOUR));
        let text = serde_json::to_vec(&b.kept).unwrap();
        let mut again = Budget { kept: serde_json::from_slice(&text).unwrap(), ..seen_budget() };
        assert_eq!(again.kept, b.kept);
        assert!(matches!(again.may(T + MINUTE * 11, For::Pointed), Err(Not::Spent(_))));
        // A year back.
        let back = T - 300 * HOUR;
        assert_eq!(again.may(back, For::Pointed), Err(Not::Spent(LONGEST)));
        assert!(again.kept.left <= 1.0);
    }

    #[test]
    fn what_librespot_says_of_a_refusal_is_understood() {
        assert_eq!(told_to_wait("Rate limited by service, retrying in 7 seconds..."), Some(7_000));
        assert_eq!(told_to_wait("Invalid user agent"), None);
    }

    #[tokio::test]
    async fn a_guess_knows_that_it_is_one() {
        assert!(!guessing());
        as_guess(async { assert!(guessing()) }).await;
        assert!(!guessing());
        // Nobody sees the window in a test, so a guess asks nothing, and the person still may.
        assert_eq!(as_guess(watch(false, async { 1 })).await, None);
        assert_eq!(watch(false, async { 1 }).await, Some(1));
    }
}
