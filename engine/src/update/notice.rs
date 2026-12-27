//! The signed notice of the newest version: one small public file that comes with every release. It names the version, the
//! download for each system with its size and fingerprint, and what was new in the last versions.
//!
//! Its first line is the signature, in base64, and all after it is JSON, signed as it is to the byte. Nothing in it is
//! believed, or even read, before the signature is checked.

use std::cmp::Ordering;

use serde::Deserialize;

/// The largest notice that is read. The release is stopped when it makes a larger one.
pub const MOST: usize = 32 << 10;

#[derive(Debug, PartialEq)]
pub enum Fault {
    /// It isn't signed by us, or was changed.
    Untrusted,
    /// It is ours, but not in a form this version knows.
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct Notice {
    pub version: Version,
    files: std::collections::HashMap<String, Download>,
    /// What was new, the newest version first.
    #[serde(default)]
    versions: Vec<News>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Download {
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Deserialize)]
struct News {
    version: Version,
    #[serde(flatten)]
    notes: Notes,
}

/// What listeners notice of a version, a plain line each.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, serde::Serialize)]
#[serde(default)]
pub struct Notes {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub fixed: Vec<String>,
}

impl Notes {
    /// What `log`, written as CHANGELOG.md is, says of `version`. `scripts/tests/changelog` checks its form.
    pub fn of(log: &str, version: &Version) -> Self {
        let mut notes = Self::default();
        let mut here = false;
        let mut group = &mut notes.added;
        for line in log.lines() {
            if let Some(named) = line.strip_prefix("## ") {
                here = named.split(' ').next().and_then(|v| v.parse().ok()).as_ref() == Some(version);
            } else if let Some(line) = line.strip_prefix("- ").filter(|_| here) {
                group.push(line.into());
            } else {
                match line {
                    "### New" => group = &mut notes.added,
                    "### Changed" => group = &mut notes.changed,
                    "### Fixed" => group = &mut notes.fixed,
                    _ => {}
                }
            }
        }
        notes
    }
}

impl Notice {
    /// Reads `file`, which has to be signed with one of `keys`.
    pub fn read(file: &[u8], keys: &[[u8; 32]]) -> Result<Self, Fault> {
        use base64::Engine as _;
        let end = file.iter().position(|b| *b == b'\n').filter(|_| file.len() <= MOST).ok_or(Fault::Untrusted)?;
        let (sign, body) = (&file[..end], &file[end + 1..]);
        let sign = base64::engine::general_purpose::STANDARD.decode(sign).map_err(|_| Fault::Untrusted)?;
        let ours = |key: &[u8; 32]| ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key).verify(body, &sign).is_ok();
        if !keys.iter().any(ours) {
            return Err(Fault::Untrusted);
        }
        serde_json::from_slice(body).map_err(|_| Fault::Unknown)
    }

    pub fn download(&self, system: &str) -> Option<&Download> {
        self.files.get(system)
    }

    /// All that is new since `version`, by group, the newest version's lines first.
    pub fn since(&self, version: &Version) -> Notes {
        let mut all = Notes::default();
        for news in self.versions.iter().filter(|n| n.version > *version && n.version <= self.version) {
            all.added.extend_from_slice(&news.notes.added);
            all.changed.extend_from_slice(&news.notes.changed);
            all.fixed.extend_from_slice(&news.notes.fixed);
        }
        all
    }
}

/// A version such as `0.1.0` or `0.1.0-alpha.3`, in the order of Semantic Versioning: a pre-release comes before its release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct Version {
    numbers: [u64; 3],
    before: Vec<Part>,
}

/// Numbers come before words, as the order of these two says.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Number(u64),
    Word(String),
}

impl std::str::FromStr for Version {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let number = |t: &str| if t.bytes().all(|b| b.is_ascii_digit()) { t.parse::<u64>().map_err(|_| ()) } else { Err(()) };
        let (plain, before) = text.split_once('-').map_or((text, None), |(p, b)| (p, Some(b)));
        let numbers = plain.split('.').map(number).collect::<Result<Vec<_>, _>>()?.try_into().map_err(|_| ())?;
        let part = |t: &str| match number(t) {
            Ok(n) => Ok(Part::Number(n)),
            // It becomes part of an address.
            Err(()) if !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric()) => Ok(Part::Word(t.into())),
            Err(()) => Err(()),
        };
        Ok(Self { numbers, before: before.map_or(Ok(Vec::new()), |b| b.split('.').map(part).collect())? })
    }
}

impl TryFrom<String> for Version {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse().map_err(|()| format!("{text:?} is no version"))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c] = self.numbers;
        write!(f, "{a}.{b}.{c}")?;
        for (i, part) in self.before.iter().enumerate() {
            f.write_str(if i == 0 { "-" } else { "." })?;
            match part {
                Part::Number(n) => write!(f, "{n}")?,
                Part::Word(w) => f.write_str(w)?,
            }
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let released = |v: &Self| v.before.is_empty();
        self.numbers.cmp(&other.numbers).then(released(self).cmp(&released(other))).then_with(|| self.before.cmp(&other.before))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    pub fn key(seed: u8) -> (Ed25519KeyPair, [u8; 32]) {
        let pair = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
        let public = pair.public_key().as_ref().try_into().unwrap();
        (pair, public)
    }

    pub fn signed(body: &str, pair: &Ed25519KeyPair) -> Vec<u8> {
        use base64::Engine as _;
        let sign = base64::engine::general_purpose::STANDARD.encode(pair.sign(body.as_bytes()));
        format!("{sign}\n{body}").into_bytes()
    }

    fn v(text: &str) -> Version {
        text.parse().unwrap()
    }

    const BODY: &str = r#"{"version":"0.1.0-alpha.4","files":{"linux-x64":{"size":7,"sha256":"ab"}},"later":true,"versions":[
        {"version":"0.1.0-alpha.4","added":["d"],"fixed":["y"]},{"version":"0.1.0-alpha.3","added":["c"],"changed":["m"]},{"version":"0.1.0-alpha.2","added":["b"]}]}"#;

    #[test]
    fn only_what_one_of_our_keys_signed_is_read() {
        let ((ours, public), (spare, second), (other, _)) = (key(1), key(2), key(3));
        let keys = [public, second];
        assert_eq!(Notice::read(&signed(BODY, &ours), &keys).unwrap().version, v("0.1.0-alpha.4"));
        assert!(Notice::read(&signed(BODY, &spare), &keys).is_ok());
        assert_eq!(Notice::read(&signed(BODY, &other), &keys).unwrap_err(), Fault::Untrusted);
        assert_eq!(Notice::read(&signed(BODY, &ours), &[]).unwrap_err(), Fault::Untrusted);
        // One byte more, less or other, in the text or the signature.
        let good = signed(BODY, &ours);
        for at in [0, 40, 100, good.len() - 1] {
            let mut bad = good.clone();
            bad[at] ^= 1;
            assert_eq!(Notice::read(&bad, &keys).unwrap_err(), Fault::Untrusted);
        }
        for bad in [&good[..good.len() - 1], &good[1..], BODY.as_bytes(), b"", b"\n", b"\n{}"] {
            assert_eq!(Notice::read(bad, &keys).unwrap_err(), Fault::Untrusted);
        }
        assert_eq!(Notice::read(&signed("{}", &ours), &keys).unwrap_err(), Fault::Unknown);
        assert_eq!(Notice::read(&signed(&format!("{BODY}{}", " ".repeat(MOST)), &ours), &keys).unwrap_err(), Fault::Untrusted);
    }

    #[test]
    fn the_lines_of_all_versions_since_ours_are_joined_by_group() {
        let (pair, public) = key(1);
        let notice = Notice::read(&signed(BODY, &pair), &[public]).unwrap();
        let since = notice.since(&v("0.1.0-alpha.2"));
        assert_eq!((since.added, since.changed, since.fixed), (vec!["d".into(), "c".into()], vec!["m".into()], vec!["y".into()]));
        assert_eq!(notice.since(&v("0.1.0-alpha.4")), Notes::default());
        assert_eq!(notice.download("linux-x64").unwrap().size, 7);
        assert!(notice.download("windows-x64").is_none());
    }

    #[test]
    fn the_changelog_says_what_was_new_in_a_version() {
        let log = "# Log\n\n- no\n## Unreleased\n### New\n- a\n\n## 0.1.0-alpha.2 (2026-12-26)\n\n### New\n\n- b\n- c\n\n### Fixed\n\n- d\n## 0.1.0-alpha.1 (2026-12-26)\n### Changed\n- e\n";
        let of = |v: &str| Notes::of(log, &v.parse().unwrap());
        assert_eq!(of("0.1.0-alpha.2"), Notes { added: vec!["b".into(), "c".into()], fixed: vec!["d".into()], ..Default::default() });
        assert_eq!(of("0.1.0-alpha.1"), Notes { changed: vec!["e".into()], ..Default::default() });
        // One that was built between two versions says nothing.
        assert_eq!(of("0.1.0"), Notes::default());
        assert_eq!(Notes::of(include_str!("../../../CHANGELOG.md"), &"0.1.0-alpha.2".parse().unwrap()).changed.len(), 3);
    }

    #[test]
    fn versions_are_in_order_and_nothing_else_is_one() {
        let order = ["0.1.0-alpha.2", "0.1.0-alpha.3", "0.1.0-alpha.10", "0.1.0-beta", "0.1.0-beta.1", "0.1.0", "0.1.1-alpha.1", "0.1.1", "0.2.0", "1.0.0"];
        for pair in order.windows(2) {
            assert!(v(pair[0]) < v(pair[1]), "{pair:?}");
        }
        for text in order {
            assert_eq!(v(text).to_string(), text);
        }
        for bad in ["", "1", "1.2", "1.2.3.4", "v1.2.3", "1.2.x", "1.2.3-", "1.2.3-a..b", "1.2.3-a/b", "1.2.3-../x", "+1.2.3", "1.2.3 "] {
            assert!(bad.parse::<Version>().is_err(), "{bad:?}");
        }
    }
}
