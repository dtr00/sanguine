//! Puts a new version in the old one's place, and back again when it doesn't start.
//!
//! The new version is complete beside the old one before that is touched, and then the two change places in one step where the
//! disk can do that. So one of them is there whenever Sanguine is opened, whatever happens in between. Where it can't, as on
//! Windows, there is a moment between two changes of name in which neither is.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::Fault;
use super::fetch::fault_of_disk;
use crate::platform;

/// Where the program is, with what lies beside it for as long as an update takes.
#[derive(Debug, Clone)]
pub struct Place {
    pub app: PathBuf,
}

impl Place {
    fn beside(&self, end: &str) -> PathBuf {
        let mut name = self.app.file_name().unwrap_or_default().to_os_string();
        name.push(end);
        self.app.with_file_name(name)
    }

    /// The new version, once it is complete.
    pub fn coming(&self) -> PathBuf {
        self.beside(".new")
    }

    /// Where it is unpacked to before it is known to be complete.
    #[cfg(any(unix, test))]
    pub fn part(&self) -> PathBuf {
        self.beside(".part")
    }

    /// The old one, until the new one has started.
    pub fn old(&self) -> PathBuf {
        self.beside(platform::OLD)
    }

    /// Copies the version that is there, for `back`, where something else than `swap` puts the new one in its place.
    #[cfg(any(windows, test))]
    pub fn keep(&self) -> Result<(), Fault> {
        fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
            std::fs::create_dir_all(to)?;
            for each in std::fs::read_dir(from)? {
                let each = each?;
                let to = to.join(each.file_name());
                if each.file_type()?.is_dir() { copy(&each.path(), &to)? } else { std::fs::copy(each.path(), to).map(|_| ())? }
            }
            Ok(())
        }
        self.forget();
        copy(&self.app, &self.old()).map_err(|e| {
            self.forget();
            fault_of_disk(&e)
        })
    }

    /// Leaves the old version as it was after an installer gave up, wherever that was.
    #[cfg(any(windows, test))]
    pub fn untouched(&self) -> Result<(), Fault> {
        // It takes the old one away only to put the new one there at once.
        if !self.app.exists() {
            std::fs::rename(self.old(), &self.app).map_err(|e| fault_of_disk(&e))?;
        }
        let _ = std::fs::remove_dir_all(self.coming());
        self.forget();
        Ok(())
    }

    pub fn forget(&self) {
        let _ = std::fs::remove_dir_all(self.old());
    }

    /// Clears away what an update that was cut short left. Without the program itself, that is the old version, which goes back.
    pub fn tidy(&self) {
        if !self.app.exists() && self.old().exists() {
            let _ = std::fs::rename(self.old(), &self.app);
        }
        let _ = std::fs::remove_dir_all(self.coming());
        #[cfg(any(unix, test))]
        let _ = std::fs::remove_dir_all(self.part());
        self.forget();
    }

    #[cfg(any(unix, test))]
    pub fn swap(&self) -> Result<(), Fault> {
        self.forget();
        if !self.traded(&self.coming())? {
            return self.move_in(&self.coming(), &self.old());
        }
        std::fs::rename(self.coming(), self.old()).map_err(|e| {
            let _ = platform::exchange(&self.app, &self.coming());
            fault_of_disk(&e)
        })
    }

    pub fn back(&self) -> Result<(), Fault> {
        if self.traded(&self.old())? {
            self.forget();
            return Ok(());
        }
        self.move_in(&self.old(), &self.coming())?;
        let _ = std::fs::remove_dir_all(self.coming());
        Ok(())
    }

    /// Has the program and the version in `next` change places in one step. Answers whether the disk can do that.
    fn traded(&self, next: &Path) -> Result<bool, Fault> {
        match platform::exchange(&self.app, next) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported => Ok(false),
            Err(e) => Err(fault_of_disk(&e)),
        }
    }

    /// Moves the program to `last` and the version in `next` to where it was.
    fn move_in(&self, next: &Path, last: &Path) -> Result<(), Fault> {
        std::fs::rename(&self.app, last).map_err(|e| fault_of_disk(&e))?;
        std::fs::rename(next, &self.app).map_err(|e| {
            let _ = std::fs::rename(last, &self.app);
            fault_of_disk(&e)
        })
    }
}

/// How long a new version may take to show its window and hear from its engine.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// Whether the new version, just started as `window`, says within `patience` that it is there, by writing `version` to
/// `sign`. One that ends before is given up at once, and one that says nothing is stopped.
pub async fn starts(mut window: tokio::process::Child, sign: &Path, version: &str, patience: Duration) -> bool {
    let end = tokio::time::Instant::now() + patience;
    let there = || std::fs::read_to_string(sign).is_ok_and(|said| said.trim() == version);
    loop {
        if there() {
            return true;
        }
        let ended = !matches!(window.try_wait(), Ok(None));
        if ended || tokio::time::Instant::now() >= end {
            // It may have said so and been closed by the person in the same moment.
            let there = there();
            if !there {
                log::warn!("update: {version} didn't start: {}", if ended { "it ended" } else { "it said nothing" });
                let _ = window.kill().await;
            }
            return there;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A place of its own with an old version, and with a new one beside it if `new`.
    fn place(name: &str, new: bool) -> Place {
        let dir = std::env::temp_dir().join(format!("sanguine-swap-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = Place { app: dir.join("app") };
        for (folder, what) in [(p.app.clone(), "old"), (p.coming(), "new")] {
            if what == "old" || new {
                std::fs::create_dir_all(folder.join("fonts")).unwrap();
                std::fs::write(folder.join("version"), what).unwrap();
            }
        }
        p
    }

    fn is(p: &Path) -> String {
        std::fs::read_to_string(p.join("version")).unwrap_or_default()
    }

    #[test]
    fn a_new_version_takes_the_place_and_gives_it_back() {
        let p = place("both", true);
        assert_eq!(p.swap(), Ok(()));
        assert_eq!((is(&p.app), is(&p.old()), p.coming().exists()), ("new".into(), "old".into(), false));
        assert_eq!(p.back(), Ok(()));
        assert_eq!((is(&p.app), p.old().exists(), p.coming().exists()), ("old".into(), false, false));
    }

    #[test]
    fn what_an_installer_overwrote_comes_back_from_a_copy() {
        let p = place("kept", false);
        assert_eq!(p.keep(), Ok(()));
        std::fs::write(p.app.join("version"), "new").unwrap();
        assert_eq!((p.back(), is(&p.app), p.app.join("fonts").is_dir(), p.old().exists()), (Ok(()), "old".into(), true, false));
    }

    #[test]
    fn an_installer_that_gave_up_leaves_the_old_version() {
        // Before it took the old one away, and just after.
        for gone in [false, true] {
            let p = place(if gone { "gave-up-late" } else { "gave-up" }, true);
            p.keep().unwrap();
            if gone {
                std::fs::remove_dir_all(&p.app).unwrap();
            }
            assert_eq!(p.untouched(), Ok(()));
            assert_eq!((is(&p.app), p.coming().exists(), p.old().exists()), ("old".into(), false, false));
        }
    }

    #[test]
    fn without_a_new_version_the_old_one_stays() {
        let p = place("none", false);
        assert!(p.swap().is_err());
        assert_eq!((is(&p.app), p.old().exists()), ("old".into(), false));
        // Nothing to go back to leaves what is there.
        assert!(p.back().is_err());
        assert_eq!(is(&p.app), "old");
    }

    #[test]
    fn an_update_that_was_cut_short_is_tidied_up_wherever_it_stopped() {
        // While it was unpacked, between the two names, and after them.
        let unpacking = place("a", true);
        let between = place("b", true);
        std::fs::rename(&between.app, between.old()).unwrap();
        std::fs::create_dir_all(between.part()).unwrap();
        let after = place("c", true);
        after.swap().unwrap();
        for (p, left) in [(unpacking, "old"), (between, "old"), (after, "new")] {
            p.tidy();
            assert_eq!((is(&p.app), p.old().exists(), p.coming().exists()), (left.into(), false, false));
            assert!(!p.part().exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_swap_that_fails_late_leaves_the_old_version_in_place() {
        use std::os::unix::fs::PermissionsExt as _;
        let p = place("late", true);
        // An older one that can't be cleared away.
        let stuck = p.old().join("stuck");
        std::fs::create_dir_all(stuck.join("in")).unwrap();
        std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o500)).unwrap();
        assert!(p.swap().is_err());
        assert_eq!((is(&p.app), is(&p.coming())), ("old".into(), "new".into()));
        std::fs::set_permissions(&stuck, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!((p.swap(), is(&p.app)), (Ok(()), "new".into()));
    }

    /// Without the one step, as on Windows and on some disks.
    #[test]
    fn two_names_change_one_after_the_other() {
        let p = place("names", true);
        assert_eq!(p.move_in(&p.coming(), &p.old()), Ok(()));
        assert_eq!((is(&p.app), is(&p.old())), ("new".into(), "old".into()));
        assert!(p.move_in(&p.coming(), &p.part()).is_err());
        assert_eq!(is(&p.app), "new");
    }

    /// The disks of the computers these tests run on can all do it.
    #[cfg(unix)]
    #[test]
    fn two_folders_change_places_in_one_step() {
        let p = place("step", true);
        platform::exchange(&p.app, &p.coming()).unwrap();
        assert_eq!((is(&p.app), is(&p.coming())), ("new".into(), "old".into()));
        // Cut short right after it, the new version is there, and what is left goes.
        p.tidy();
        assert_eq!((is(&p.app), p.coming().exists()), ("new".into(), false));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_version_has_started_when_it_says_so_and_only_then() {
        let dir = place("start", false).app;
        let sign = dir.join("sign");
        let run = |does: String| crate::platform::quiet("sh").args(["-c", &does]).kill_on_drop(true).spawn().unwrap();
        let soon = Duration::from_millis(1500);
        let says = |what: &str| format!("sleep 0.2; echo {what} > '{}'; sleep 5", sign.display());
        assert!(starts(run(says("0.2.0")), &sign, "0.2.0", soon).await);
        // What an earlier one said doesn't count for this one.
        assert!(!starts(run("sleep 5".into()), &sign, "0.3.0", Duration::from_millis(300)).await);
        let begun = std::time::Instant::now();
        assert!(!starts(run("exit 3".into()), &sign, "0.3.0", PATIENCE).await);
        assert!(begun.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn one_that_says_nothing_is_stopped() {
        let dir = place("stop", false).app;
        let mark = dir.join("alive");
        let does = format!("sleep 1; touch '{}'", mark.display());
        let window = crate::platform::quiet("sh").args(["-c", &does]).spawn().unwrap();
        assert!(!starts(window, &dir.join("sign"), "1.0.0", Duration::from_millis(200)).await);
        tokio::time::sleep(Duration::from_millis(1300)).await;
        assert!(!mark.exists());
    }
}
