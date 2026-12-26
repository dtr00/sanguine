//! What was played on this computer, for the home page. It is kept with the saved library, so it goes at
//! log out, and with "Clear cache". Spotify is told nothing of it.

use crate::protocol::{Play, Tell, Thing};
use crate::{cache, now_ms, tell};

/// Things remembered of each sort: those that were started themselves, and those heard in something else.
const MOST: usize = 60;

pub fn show() {
    tell(Tell::Plays { list: cache::plays() });
}

pub fn note(thing: Thing, started: bool) {
    let mut plays = cache::plays();
    add(&mut plays, thing, started, now_ms());
    cache::save_plays(&plays);
    tell(Tell::Plays { list: plays });
}

/// Takes out a playlist that is gone. Answers what there was of it.
pub fn drop_thing(id: &str) -> Vec<Play> {
    let (gone, plays): (Vec<Play>, Vec<Play>) = cache::plays().into_iter().partition(|p| p.thing.id == id);
    if !gone.is_empty() {
        cache::save_plays(&plays);
    }
    gone
}

/// Puts back what was taken out, unless it was played again since. The newest is first.
pub fn bring_things(gone: Vec<Play>) {
    let mut plays = cache::plays();
    for play in gone {
        if !plays.iter().any(|p| p.thing.id == play.thing.id && p.started == play.started) {
            plays.push(play);
        }
    }
    plays.sort_by_key(|p| std::cmp::Reverse(p.at));
    cache::save_plays(&plays);
    show();
}

pub fn clear() {
    cache::save_plays(&[]);
    show();
}

/// Counts one more play, and lets go of the one last heard the longest ago when there are too many. The newest is first.
fn add(plays: &mut Vec<Play>, thing: Thing, started: bool, at: u64) {
    let times = plays.iter().find(|p| p.thing.id == thing.id && p.started == started).map_or(0, |p| p.times);
    plays.retain(|p| p.thing.id != thing.id || p.started != started);
    plays.insert(0, Play { thing, at, times: times + 1, started });
    let mut kept = 0;
    plays.retain(|p| {
        kept += usize::from(p.started == started);
        p.started != started || kept <= MOST
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plays_add_up_and_the_oldest_of_their_sort_go() {
        let thing = |id: usize| Thing { id: id.to_string(), ..Default::default() };
        let mut plays = Vec::new();
        add(&mut plays, thing(1), true, 5);
        add(&mut plays, thing(1), false, 6);
        add(&mut plays, Thing { name: "New name".into(), ..thing(1) }, true, 7);
        assert_eq!(plays.iter().map(|p| (p.times, p.at, p.started)).collect::<Vec<_>>(), [(2, 7, true), (1, 6, false)]);
        assert_eq!(plays[0].thing.name, "New name");
        for i in 0..MOST {
            add(&mut plays, thing(100 + i), false, 10);
        }
        assert_eq!((plays.iter().filter(|p| !p.started).count(), plays.len()), (MOST, MOST + 1));
        assert!(plays.iter().any(|p| p.thing.id == "1" && p.started));
    }
}
