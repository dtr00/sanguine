//! Finds a newer version of Sanguine and puts it in this one's place.

mod fetch;
pub mod handover;
pub mod notice;
mod swap;

/// Why a newer version isn't here, in the words the window knows. The log says more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Fault {
    /// Nothing that has a name of its own.
    Unknown,
    Offline,
    /// GitHub doesn't answer, or not with the file.
    Silent,
    /// The download broke off.
    Broken,
    /// It isn't what we signed.
    Untrusted,
    /// No room on the disk.
    Full,
    /// Our own folder can't be written to.
    Locked,
    /// The Windows installer gave up.
    Installer,
    /// The new version didn't start, and this one is back.
    Unstarted,
}
