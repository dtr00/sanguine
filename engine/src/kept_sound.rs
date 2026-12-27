//! The service where Spotify keeps settings of the sound: some for one player, some for the account. Soloist obeys what is
//! there. The messages are few and small, so they are put together by hand.

use librespot_core::Session;
use protobuf::rt::WireType;
use protobuf::{CodedInputStream, CodedOutputStream};

use crate::library::{self, Fail, in_time};
use crate::{net, sound};

const SERVICE: &str = "/playback-settings/spotify.playbacksettings.PlaybackSettingsService";

/// Whose settings: this player's, by its id, or the account's, which every device shares.
#[derive(Clone, Copy)]
pub enum Whose<'a> {
    Player(&'a str),
    Account,
}

/// What a setting is set to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value {
    On(bool),
    Number(u32),
}

/// What was set, each by the number of its field. One that was never set, or taken back, isn't there.
pub type Found = Vec<(u32, Vec<u8>)>;

pub fn device() -> Result<String, Fail> {
    sound::device_id().ok_or_else(|| "the player has no name yet".into())
}

pub async fn read(session: &Session, whose: Whose<'_>, fields: &[u32]) -> Result<Found, Fail> {
    let reply = library::read(session, || ask(session, "GetSettings", read_request(whose, fields))).await?;
    found_in(&reply, whose)
}

/// Made twice it is the same, so it may be tried again like something read.
pub async fn write(session: &Session, whose: Whose<'_>, id: u32, to: Value) -> Result<(), Fail> {
    let call = if let Whose::Player(_) = whose { "WriteDeviceValue" } else { "WriteUserSettingValue" };
    library::read(session, || ask(session, call, write_request(whose, id, to))).await?;
    Ok(())
}

/// How long to wait before each look at whether a change was taken, in ms.
const LOOKS: [u64; 4] = [0, 500, 1000, 2000];

/// What `read` says once it is as `taken` wants it, or in the end. Spotify can answer with the old value for a moment
/// after it took a new one.
pub async fn after_change<T, F: Future<Output = Result<T, Fail>>>(read: impl Fn() -> F, taken: impl Fn(&T) -> bool) -> Result<T, Fail> {
    let mut now = Err("not read".into());
    for wait in LOOKS {
        tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
        now = read().await;
        if now.as_ref().is_ok_and(&taken) {
            break;
        }
    }
    now
}

pub fn on(found: &Found, field: u32) -> Option<bool> {
    value_of(found, field, 2).map(|n| n != 0)
}

pub fn count(found: &Found, field: u32) -> Option<u32> {
    value_of(found, field, 3).and_then(|n| u32::try_from(n).ok())
}

/// Field `kind` of what `field` is set to. A value written without it is 0, as it is left out then.
fn value_of(found: &Found, field: u32, kind: u32) -> Option<u64> {
    let (_, value) = found.iter().find(|(id, _)| *id == field)?;
    match parts(value).ok()?.iter().find(|(n, _)| *n == kind) {
        Some((_, Part::Number(n))) => Some(*n),
        Some(_) => None,
        None => Some(0),
    }
}

/// Sent as Soloist sends it, which says which app it comes from. librespot's own way was refused.
async fn ask(session: &Session, call: &str, body: Vec<u8>) -> Result<Vec<u8>, Fail> {
    let headers =
        [("content-type", "application/x-protobuf"), ("spotify-app-version", &librespot_core::version::spotify_semantic_version()), ("app-platform", "Linux")];
    let url = format!("{}{SERVICE}/{call}", in_time(session.spclient().base_url()).await?);
    let (status, reply) = net::signed(session, "POST", &url, &headers, body).await?;
    if status == 200 { Ok(reply.to_vec()) } else { Err(format!("{call}: status {status}").into()) }
}

type Written = Result<(), protobuf::Error>;

fn message(fill: impl FnOnce(&mut CodedOutputStream) -> Written) -> Vec<u8> {
    let mut out = Vec::new();
    let mut to = CodedOutputStream::vec(&mut out);
    // Writing to memory doesn't fail.
    let _ = fill(&mut to).and_then(|()| to.flush());
    drop(to);
    out
}

/// A `DeviceDescriptor`.
fn descriptor(device: &str) -> Vec<u8> {
    message(|m| {
        m.write_string(1, device)?;
        m.write_string(2, &sound::device_name())
    })
}

/// A `GetSettingsRequest`.
fn read_request(whose: Whose, fields: &[u32]) -> Vec<u8> {
    message(|m| {
        if let Whose::Player(device) = whose {
            m.write_bytes(1, &message(|m| m.write_bytes(1, &descriptor(device))))?;
        }
        fields.iter().try_for_each(|f| m.write_uint32(4, *f))
    })
}

/// A `WriteDeviceValueRequest`, or a `WriteUserSettingValueRequest`.
fn write_request(whose: Whose, id: u32, to: Value) -> Vec<u8> {
    message(|m| {
        let at = match whose {
            Whose::Player(device) => {
                m.write_bytes(1, &descriptor(device))?;
                2
            }
            Whose::Account => 1,
        };
        m.write_bytes(at, &field(id, to))
    })
}

fn field(id: u32, value: Value) -> Vec<u8> {
    let value = message(|m| match value {
        Value::On(on) => m.write_bool(2, on),
        Value::Number(n) => m.write_uint32(3, n),
    });
    message(|m| {
        m.write_uint32(1, id)?;
        m.write_bytes(2, &value)
    })
}

/// The parts of a message: a number, or the bytes of what is inside.
enum Part {
    Number(u64),
    Inside(Vec<u8>),
}

fn parts(bytes: &[u8]) -> Result<Vec<(u32, Part)>, protobuf::Error> {
    let mut from = CodedInputStream::from_bytes(bytes);
    let mut out = Vec::new();
    while let Some(tag) = from.read_raw_tag_or_eof()? {
        let kind = tag & 7;
        if kind == WireType::Varint as u32 {
            out.push((tag >> 3, Part::Number(from.read_raw_varint64()?)));
        } else if kind == WireType::LengthDelimited as u32 {
            out.push((tag >> 3, Part::Inside(from.read_bytes()?)));
        } else if let Some(kind) = WireType::new(kind) {
            from.skip_field(kind)?;
        }
    }
    Ok(out)
}

/// What is inside each field `number`.
fn inside(bytes: &[u8], number: u32) -> Result<Vec<Vec<u8>>, protobuf::Error> {
    Ok(parts(bytes)?.into_iter().filter_map(|(n, part)| if let Part::Inside(b) = part { (n == number).then_some(b) } else { None }).collect())
}

/// The first number in field `number`, 0 when there is none.
fn number(bytes: &[u8], number: u32) -> Result<u64, protobuf::Error> {
    Ok(parts(bytes)?.into_iter().find_map(|(n, part)| if let Part::Number(v) = part { (n == number).then_some(v) } else { None }).unwrap_or(0))
}

/// What a `GetSettingsResponse` says is set. An answer that says nothing of who was asked about is an error.
pub fn found_in(reply: &[u8], whose: Whose) -> Result<Found, Fail> {
    let Whose::Player(device) = whose else {
        let fields = inside(reply, 3)?;
        return if fields.is_empty() { Err("the answer says nothing of the account".into()) } else { set_in(fields) };
    };
    for one in inside(reply, 1)? {
        let mut names = Vec::new();
        for of in inside(&one, 1)? {
            for descriptor in inside(&of, 1)? {
                names.extend(inside(&descriptor, 1)?);
            }
        }
        if names.iter().any(|name| name == device.as_bytes()) {
            return set_in(inside(&one, 2)?);
        }
    }
    Err("the answer isn't about this player".into())
}

fn set_in(fields: Vec<Vec<u8>>) -> Result<Found, Fail> {
    let mut found = Vec::new();
    for field in fields {
        // The fourth says that it was taken back.
        if number(&field, 4)? == 0 {
            found.push((number(&field, 1)? as u32, inside(&field, 2)?.pop().unwrap_or_default()));
        }
    }
    Ok(found)
}

/// What Spotify answers about the player `device`, or about the account.
#[cfg(test)]
pub fn answer(whose: Whose, fields: &[(u32, Value)]) -> Vec<u8> {
    message(|m| match whose {
        Whose::Player(device) => {
            let of = message(|m| m.write_bytes(1, &descriptor(device)));
            let one = message(|m| {
                m.write_bytes(1, &of)?;
                fields.iter().try_for_each(|(id, v)| m.write_bytes(2, &field(*id, *v)))
            });
            m.write_bytes(1, &one)
        }
        Whose::Account => fields.iter().try_for_each(|(id, v)| m.write_bytes(3, &field(*id, *v))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: Whose = Whose::Player("me");

    #[test]
    fn a_change_is_written_as_soloist_keeps_it() {
        let sent = write_request(ME, 1, Value::Number(0));
        assert_eq!(inside(&sent, 2).unwrap(), [b"\x08\x01\x12\x02\x18\x00"]);
        assert_eq!(inside(&inside(&sent, 1).unwrap()[0], 1).unwrap(), [b"me"]);
        assert_eq!(number(&read_request(ME, &[1]), 4).unwrap(), 1);
        // The account's say nothing of a player.
        assert_eq!(write_request(Whose::Account, 11, Value::Number(5000)), b"\x0a\x07\x08\x0b\x12\x03\x18\x88\x27");
        assert_eq!(write_request(Whose::Account, 10, Value::On(true)), b"\x0a\x06\x08\x0a\x12\x02\x10\x01");
        assert_eq!(read_request(Whose::Account, &[9, 10]), b"\x20\x09\x20\x0a");
    }

    #[test]
    fn only_what_was_asked_about_is_read() {
        let account = answer(Whose::Account, &[(9, Value::On(false)), (11, Value::Number(7000))]);
        let me = answer(ME, &[(12, Value::Number(9)), (1, Value::Number(2))]);
        let all = [answer(Whose::Player("phone"), &[(1, Value::Number(4))]), me, account].concat();
        let mine = found_in(&all, ME).unwrap();
        assert_eq!((count(&mine, 1), on(&mine, 9)), (Some(2), None));
        let account = found_in(&all, Whose::Account).unwrap();
        assert_eq!((on(&account, 9), count(&account, 11), on(&account, 10)), (Some(false), Some(7000), None));
        assert!(
            found_in(&all, Whose::Player("nobody")).is_err()
                && found_in(b"", ME).is_err()
                && found_in(b"", Whose::Account).is_err()
                && found_in(b"\xff\xff", ME).is_err()
        );
        // A value of another kind is no answer, and one left empty is zero.
        assert_eq!((on(&vec![(9, b"\x12\x00".to_vec())], 9), on(&vec![(9, Vec::new())], 9), count(&vec![(9, Vec::new())], 9)), (None, Some(false), Some(0)));
    }

    #[test]
    fn what_was_taken_back_is_not_set() {
        let taken_back = [field(1, Value::Number(4)), message(|m| m.write_uint32(4, 1))].concat();
        assert!(set_in(vec![taken_back]).unwrap().is_empty());
    }
}
