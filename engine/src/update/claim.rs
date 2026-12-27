//! One update at a time, among all the Sanguines that are open and the helper of one that has ended. Whoever wants to change
//! the download, the helper or the places beside the program has to hold this.
//!
//! The engine holds one lock and the helper another, which it takes before the engine ends. So there is no moment between
//! the two in which another engine could begin. A lock goes with the program that holds it, however that ends.

use std::fs::{File, TryLockError};
use std::path::Path;

use super::Fault;
use super::fetch::fault_of_disk;

const ENGINE: &str = "engine.lock";
const HELPER: &str = "helper.lock";

/// Held for as long as it lives.
#[derive(Debug)]
pub struct Claim(#[expect(dead_code, reason = "it holds the lock")] File);

impl Claim {
    /// For an engine. Nothing while another engine or a helper is at it.
    pub fn take(folder: &Path) -> Result<Option<Self>, Fault> {
        let Some(mine) = lock(folder, ENGINE)? else { return Ok(None) };
        // Only an engine that holds the first starts a helper, so none can come once this one is free.
        Ok(lock(folder, HELPER)?.map(|_| mine))
    }

    /// For the helper of the engine that holds the other.
    pub fn for_helper(folder: &Path) -> Result<Option<Self>, Fault> {
        lock(folder, HELPER)
    }
}

fn lock(folder: &Path, name: &str) -> Result<Option<Claim>, Fault> {
    std::fs::create_dir_all(folder).map_err(|e| fault_of_disk(&e))?;
    // Windows locks no file that is only appended to.
    let file = File::options().create(true).write(true).truncate(false).open(folder.join(name)).map_err(|e| fault_of_disk(&e))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Claim(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(fault_of_disk(&e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_engine_or_its_helper_is_at_it() {
        let dir = std::env::temp_dir().join(format!("sanguine-claim-{}", std::process::id()));
        let free = || Claim::take(&dir).unwrap().is_some();
        let engine = Claim::take(&dir).unwrap().unwrap();
        assert!(!free());
        // The helper comes while the engine is still there, and stays after it.
        let helper = Claim::for_helper(&dir).unwrap().unwrap();
        drop(engine);
        assert!(!free());
        drop(helper);
        assert!(free() && free());
    }
}
