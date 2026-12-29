//! A theme as one file: a zip with `theme.css` and the pictures and fonts beside it. What comes in is a stranger's, so all of it
//! is checked in memory, and only what passed whole is ever written. What goes out is made by the same rules.

use std::io::{Read, Write};

/// The most one file may take, packed and unpacked, and how many there may be in it.
pub const MOST_PACKED: usize = 12 << 20;
const MOST_UNPACKED: usize = 24 << 20;
const MOST_FILES: usize = 40;
/// Also of what is passed over, so that nobody has to be waited for.
const MOST_ENTRIES: usize = 200;
/// As the window's reader of CSS has it.
pub const MOST_CSS: usize = 256 << 10;
const MOST_PICTURE: usize = 8 << 20;
const MOST_FONT: usize = 4 << 20;
/// The longest side of a picture, and how many pixels there may be in all of it, with every frame of one that moves.
const MOST_SIDE: u32 = 4096;
const MOST_PIXELS: u64 = 8_000_000;
const MOST_FRAME_PIXELS: u64 = 60_000_000;
const MOST_FRAMES: u64 = 240;

pub const CSS: &str = "theme.css";
/// What a packed theme's name ends in. Not `.zip`, which some browsers unpack by themselves.
pub const ENDING: &str = "sanguine-theme";

/// Why a file isn't a theme. The window has the words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Not a theme at all, or damaged.
    Broken,
    NoCss,
    TooLarge,
    TooMany,
    /// A file in it leads somewhere else, or has a name that not every computer can have.
    Name,
    /// A file in it is of no kind that a theme needs.
    Kind,
    Picture,
    /// A picture with too many pixels, and a GIF with too many frames.
    TooWide,
    TooLong,
    Font,
    /// It couldn't be read or written here.
    Disk,
}

impl Fault {
    pub fn word(self) -> &'static str {
        match self {
            Fault::Broken => "broken",
            Fault::NoCss => "no_css",
            Fault::TooLarge => "too_large",
            Fault::TooMany => "too_many",
            Fault::Name => "name",
            Fault::Kind => "kind",
            Fault::Picture => "picture",
            Fault::TooWide => "too_wide",
            Fault::TooLong => "too_long",
            Fault::Font => "font",
            Fault::Disk => "disk",
        }
    }
}

/// A file of a theme, whose name is plain: it leads nowhere.
#[derive(Debug, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Css,
    Picture,
    Font,
    /// Passed over: what people and computers leave beside a theme.
    Aside,
}

impl Kind {
    /// The most bytes a file of this kind can have.
    fn most(self) -> usize {
        match self {
            Kind::Css => MOST_CSS,
            Kind::Font => MOST_FONT,
            Kind::Picture | Kind::Aside => MOST_PICTURE,
        }
    }
}

fn kind_of(name: &str) -> Result<Kind, Fault> {
    if name == CSS {
        return Ok(Kind::Css);
    }
    let low = name.to_ascii_lowercase();
    if low.starts_with('.') || low == "thumbs.db" || low == "desktop.ini" {
        return Ok(Kind::Aside);
    }
    match low.rsplit_once('.').map(|(_, end)| end) {
        Some("png" | "jpg" | "jpeg" | "gif") => Ok(Kind::Picture),
        Some("ttf" | "otf") => Ok(Kind::Font),
        Some("md" | "txt") => Ok(Kind::Aside),
        _ => Err(Fault::Kind),
    }
}

/// Whether Windows keeps the name `stem`, in small letters, for itself, whatever comes after its dot.
pub fn kept_by_windows(stem: &str) -> bool {
    matches!(stem, "con" | "prn" | "aux" | "nul")
        || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")) && stem.as_bytes()[3].is_ascii_digit())
}

/// Whether every system can have a file called `name`, and it is only a name.
fn plain(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().to_ascii_lowercase();
    !name.is_empty()
        && name.len() <= 64
        && !kept_by_windows(&stem)
        && !name.starts_with(['.', ' ', '-'])
        && !name.ends_with(['.', ' '])
        && name.chars().all(|c| c.is_ascii_alphanumeric() || " ._-()".contains(c))
}

/// Checks the content of one file against what its name says it is.
fn check(name: &str, bytes: &[u8], kind: Kind) -> Result<(), Fault> {
    match kind {
        _ if bytes.len() > kind.most() => Err(Fault::TooLarge),
        Kind::Css => std::str::from_utf8(bytes).map(|_| ()).map_err(|_| Fault::Broken),
        Kind::Picture => picture_fits(name, bytes).map(|_| ()),
        Kind::Font => (bytes.len() > 12 && [&b"\x00\x01\x00\x00"[..], b"OTTO", b"true"].contains(&&bytes[..4])).then_some(()).ok_or(Fault::Font),
        Kind::Aside => Ok(()),
    }
}

/// How large the picture `bytes` is, if it may be in a theme as `name`.
pub fn fits(name: &str, bytes: &[u8]) -> Result<(u32, u32), Fault> {
    if kind_of(name)? != Kind::Picture {
        return Err(Fault::Kind);
    }
    if bytes.len() > Kind::Picture.most() {
        return Err(Fault::TooLarge);
    }
    picture_fits(name, bytes)
}

/// Whether the picture is of the kind its name says and small enough to be unpacked, going by its first bytes alone.
fn picture_fits(name: &str, bytes: &[u8]) -> Result<(u32, u32), Fault> {
    let low = name.to_ascii_lowercase();
    let (w, h, frames) =
        if low.ends_with(".gif") { gif_size(bytes) } else { if low.ends_with(".png") { png_size(bytes) } else { jpeg_size(bytes) }.map(|(w, h)| (w, h, 1)) }
            .ok_or(Fault::Picture)?;
    let pixels = u64::from(w) * u64::from(h);
    match () {
        () if pixels == 0 || frames == 0 => Err(Fault::Picture),
        () if w > MOST_SIDE || h > MOST_SIDE || pixels > MOST_PIXELS => Err(Fault::TooWide),
        () if frames > MOST_FRAMES || frames * pixels > MOST_FRAME_PIXELS => Err(Fault::TooLong),
        () => Ok((w, h)),
    }
}

fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if !b.starts_with(b"\x89PNG\r\n\x1a\n") || b.get(12..16)? != b"IHDR" {
        return None;
    }
    Some((u32::from_be_bytes(b.get(16..20)?.try_into().ok()?), u32::from_be_bytes(b.get(20..24)?.try_into().ok()?)))
}

fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    if !b.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut at = 2;
    while *b.get(at)? == 0xff {
        let mark = *b.get(at + 1)?;
        if mark == 0xff {
            at += 1;
            continue;
        }
        let long = usize::from(u16::from_be_bytes([*b.get(at + 2)?, *b.get(at + 3)?]));
        if matches!(mark, 0xc0..=0xcf) && !matches!(mark, 0xc4 | 0xc8 | 0xcc) {
            let side = |i: usize| Some(u32::from(u16::from_be_bytes([*b.get(at + i)?, *b.get(at + i + 1)?])));
            return Some((side(7)?, side(5)?));
        }
        at += 2 + long.max(2);
    }
    None
}

/// The size of a GIF whose frames can all be gone through, and how many those are.
fn gif_size(b: &[u8]) -> Option<(u32, u32, u64)> {
    if !b.starts_with(b"GIF87a") && !b.starts_with(b"GIF89a") {
        return None;
    }
    let side = |i: usize| Some(u32::from(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?])));
    let table = |flags: u8| if flags & 0x80 != 0 { 3 << ((flags & 7) + 1) } else { 0 };
    let (w, h) = (side(6)?, side(8)?);
    let mut at = 13 + table(*b.get(10)?);
    let mut frames = 0u64;
    // Past blocks of up to 255 bytes, each with its length before it, to the empty one.
    let blocks = |mut at: usize| {
        while *b.get(at)? != 0 {
            at += 1 + usize::from(b[at]);
        }
        Some(at + 1)
    };
    loop {
        match *b.get(at)? {
            0x21 => at = blocks(at + 2)?,
            0x2c => {
                frames += 1;
                if side(at + 1)? + side(at + 5)? > w || side(at + 3)? + side(at + 7)? > h {
                    return None;
                }
                at = blocks(at + 10 + table(*b.get(at + 9)?) + 1)?;
            }
            0x3b => break,
            _ => return None,
        }
    }
    Some((w, h, frames))
}

/// Takes in the files of a theme one by one and refuses what doesn't belong.
#[derive(Default)]
struct Taken {
    parts: Vec<Part>,
    size: usize,
}

impl Taken {
    fn take(&mut self, name: &str, bytes: Vec<u8>, kind: Kind) -> Result<(), Fault> {
        if !plain(name) {
            return Err(Fault::Name);
        }
        // Two names that differ only in their capitals are one file on some systems.
        if self.parts.iter().any(|p| p.name.eq_ignore_ascii_case(name)) {
            return Err(Fault::Name);
        }
        self.size += bytes.len();
        if self.size > MOST_UNPACKED {
            return Err(Fault::TooLarge);
        }
        if self.parts.len() == MOST_FILES {
            return Err(Fault::TooMany);
        }
        check(name, &bytes, kind)?;
        self.parts.push(Part { name: name.to_string(), bytes });
        Ok(())
    }

    fn whole(self) -> Result<Vec<Part>, Fault> {
        if self.parts.iter().any(|p| p.name == CSS) { Ok(self.parts) } else { Err(Fault::NoCss) }
    }
}

/// The files of the theme in `bytes`: a packed one, or CSS alone, as `name` says.
pub fn open(name: &str, bytes: &[u8]) -> Result<Vec<Part>, Fault> {
    if name.to_ascii_lowercase().ends_with(".css") {
        let mut taken = Taken::default();
        taken.take(CSS, bytes.to_vec(), Kind::Css)?;
        return taken.whole();
    }
    unpack(bytes)
}

/// The files of a theme that is a folder here, checked in the same way. Only what its CSS names is a part of it: a picture that
/// isn’t used any more, or one that shows the theme, is not.
pub fn from_folder(folder: &std::path::Path) -> Result<Vec<Part>, Fault> {
    let mut taken = Taken::default();
    let css = std::fs::read_to_string(folder.join(CSS)).map_err(|_| Fault::NoCss)?;
    let mut found: Vec<_> = std::fs::read_dir(folder).map_err(|_| Fault::Disk)?.flatten().take(MOST_ENTRIES).collect();
    found.sort_by_key(|e| e.file_name());
    for entry in found {
        // Of the link itself, not of what it leads to.
        let Ok(about) = entry.path().symlink_metadata() else { continue };
        let Some(name) = entry.file_name().to_str().map(String::from) else { continue };
        if !about.is_file() {
            continue;
        }
        let Ok(kind) = kind_of(&name) else { continue };
        if kind == Kind::Aside || (kind != Kind::Css && !css.contains(&name)) {
            continue;
        }
        if about.len() > kind.most() as u64 {
            return Err(Fault::TooLarge);
        }
        taken.take(&name, std::fs::read(entry.path()).map_err(|_| Fault::Disk)?, kind)?;
    }
    taken.whole()
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?)))
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?)).ok()
}

/// One file as the list at the end of a zip has it.
struct Entry<'a> {
    name: &'a str,
    method: usize,
    check: u32,
    packed: usize,
    size: usize,
    at: usize,
}

/// The list at the end of a zip. Only the plain kind is read: one part, nothing secret, no links.
fn entries(b: &[u8]) -> Result<Vec<Entry<'_>>, Fault> {
    const END: usize = 22;
    let from = b.len().saturating_sub(END + 0xffff);
    let end = (from..(b.len() + 1).saturating_sub(END)).rev().find(|&i| b[i..].starts_with(b"PK\x05\x06")).ok_or(Fault::Broken)?;
    let read = || -> Option<(usize, usize, usize)> {
        let (disk, first, here, all) = (u16_at(b, end + 4)?, u16_at(b, end + 6)?, u16_at(b, end + 8)?, u16_at(b, end + 10)?);
        (disk == 0 && first == 0 && here == all).then_some((all, u32_at(b, end + 16)?, u32_at(b, end + 12)?))
    };
    let (count, mut at, long) = read().ok_or(Fault::Broken)?;
    if count > MOST_ENTRIES {
        return Err(Fault::TooMany);
    }
    if at.checked_add(long).is_none_or(|stop| stop > end) {
        return Err(Fault::Broken);
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let one = || -> Option<(Entry<'_>, usize, usize, usize)> {
            if b.get(at..at + 4)? != b"PK\x01\x02" {
                return None;
            }
            let (named, extra, comment) = (u16_at(b, at + 28)?, u16_at(b, at + 30)?, u16_at(b, at + 32)?);
            let entry = Entry {
                name: std::str::from_utf8(b.get(at + 46..at + 46 + named)?).ok()?,
                method: u16_at(b, at + 10)?,
                check: u32_at(b, at + 16)? as u32,
                packed: u32_at(b, at + 20)?,
                size: u32_at(b, at + 24)?,
                at: u32_at(b, at + 42)?,
            };
            Some((entry, u16_at(b, at + 8)?, u32_at(b, at + 38)? >> 16, at + 46 + named + extra + comment))
        };
        let (entry, flags, mode, next) = one().ok_or(Fault::Broken)?;
        // Something secret, or a part of something larger.
        if flags & 0x2041 != 0 {
            return Err(Fault::Broken);
        }
        // A link, or anything else that is neither a file nor a folder.
        if !matches!(mode & 0o170000, 0 | 0o100000 | 0o040000) {
            return Err(Fault::Name);
        }
        out.push(entry);
        at = next;
    }
    Ok(out)
}

fn content(b: &[u8], e: &Entry<'_>, most: usize) -> Result<Vec<u8>, Fault> {
    if e.size > most {
        return Err(Fault::TooLarge);
    }
    let packed = || -> Option<&[u8]> {
        if b.get(e.at..e.at + 4)? != b"PK\x03\x04" || b.get(e.at + 30..e.at + 30 + u16_at(b, e.at + 26)?)? != e.name.as_bytes() {
            return None;
        }
        let from = e.at + 30 + u16_at(b, e.at + 26)? + u16_at(b, e.at + 28)?;
        b.get(from..from.checked_add(e.packed)?)
    };
    let packed = packed().ok_or(Fault::Broken)?;
    let bytes = match e.method {
        0 => packed.to_vec(),
        8 => {
            let mut out = Vec::new();
            // One more than it says it is, to notice a lie without unpacking all of it.
            flate2::read::DeflateDecoder::new(packed).take(e.size as u64 + 1).read_to_end(&mut out).map_err(|_| Fault::Broken)?;
            out
        }
        _ => return Err(Fault::Broken),
    };
    let mut sum = flate2::Crc::new();
    sum.update(&bytes);
    if bytes.len() == e.size && sum.sum() == e.check { Ok(bytes) } else { Err(Fault::Broken) }
}

fn unpack(b: &[u8]) -> Result<Vec<Part>, Fault> {
    if b.len() > MOST_PACKED {
        return Err(Fault::TooLarge);
    }
    let all: Vec<_> = entries(b)?.into_iter().filter(|e| !e.name.ends_with('/') && !e.name.starts_with("__MACOSX/")).collect();
    // Someone may have packed the folder and not what is in it. One folder around everything is taken off.
    let around = all.first().and_then(|e| e.name.split_once('/')).map(|(folder, _)| format!("{folder}/"));
    let around = around.filter(|f| plain(&f[..f.len() - 1]) && all.iter().all(|e| e.name.starts_with(f.as_str()))).unwrap_or_default();
    let mut taken = Taken::default();
    for e in &all {
        let name = &e.name[around.len()..];
        if name.contains(['/', '\\', ':', '\0']) {
            return Err(Fault::Name);
        }
        let kind = kind_of(name)?;
        if kind == Kind::Aside {
            continue;
        }
        taken.take(name, content(b, e, kind.most())?, kind)?;
    }
    taken.whole()
}

/// Packs a theme into one file. The same files always make the same bytes.
pub fn pack(parts: &[Part]) -> std::io::Result<Vec<u8>> {
    let (mut out, mut list) = (Vec::new(), Vec::new());
    let mut order: Vec<_> = parts.iter().collect();
    order.sort_by(|a, b| a.name.cmp(&b.name));
    for p in &order {
        let mut pen = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
        pen.write_all(&p.bytes)?;
        let packed = pen.finish()?;
        // A picture is packed already.
        let (method, body): (u16, &[u8]) = if packed.len() < p.bytes.len() { (8, &packed) } else { (0, &p.bytes) };
        let mut sum = flate2::Crc::new();
        sum.update(&p.bytes);
        // Version 2.0, no flags, the method, and the first day a zip can have.
        let mut about = vec![20, 0, 0, 0];
        about.extend(method.to_le_bytes());
        about.extend([0, 0, 0x21, 0]);
        about.extend(sum.sum().to_le_bytes());
        about.extend((body.len() as u32).to_le_bytes());
        about.extend((p.bytes.len() as u32).to_le_bytes());
        about.extend((p.name.len() as u16).to_le_bytes());
        about.extend([0, 0]);
        let at = (out.len() as u32).to_le_bytes();
        out.extend(b"PK\x03\x04");
        out.extend(&about);
        out.extend(p.name.as_bytes());
        out.extend(body);
        list.extend(b"PK\x01\x02\x14\x00");
        list.extend(&about);
        list.extend([0; 10]);
        list.extend(at);
        list.extend(p.name.as_bytes());
    }
    let at = (out.len() as u32).to_le_bytes();
    let count = (order.len() as u16).to_le_bytes();
    out.extend(&list);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count);
    out.extend(count);
    out.extend((list.len() as u32).to_le_bytes());
    out.extend(at);
    out.extend([0, 0]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, bytes: &[u8]) -> Part {
        Part { name: name.into(), bytes: bytes.into() }
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend([8, 2, 0, 0, 0]);
        b
    }

    fn gif(w: u16, h: u16, frames: usize) -> Vec<u8> {
        let mut b = b"GIF89a".to_vec();
        b.extend(w.to_le_bytes());
        b.extend(h.to_le_bytes());
        b.extend([0, 0, 0]);
        for _ in 0..frames {
            b.extend([0x21, 0xf9, 4, 0, 5, 0, 0, 0, 0x2c, 0, 0, 0, 0]);
            b.extend(w.to_le_bytes());
            b.extend(h.to_le_bytes());
            b.extend([0, 2, 1, 0, 0]);
        }
        b.push(0x3b);
        b
    }

    fn theme() -> Vec<Part> {
        vec![part("night.png", &png(1200, 800)), part(CSS, b".sidebar { color: red }")]
    }

    #[test]
    fn what_was_packed_comes_out_the_same() {
        let packed = pack(&theme()).unwrap();
        assert_eq!(open("a.sanguine-theme", &packed).unwrap(), theme());
        assert_eq!(pack(&theme()).unwrap(), packed);
        assert_eq!(open("My theme.CSS", b"a{}").unwrap(), [part(CSS, b"a{}")]);
        assert_eq!(open("a.css", b"\xff\xfe"), Err(Fault::Broken));
    }

    #[test]
    fn a_folder_around_everything_is_taken_off_and_leftovers_are_passed_over() {
        let packed =
            pack(&[part("Night/theme.css", b"a{}"), part("Night/README.md", b"hi"), part("Night/.DS_Store", b"x"), part("__MACOSX/Night/._theme.css", b"x")])
                .unwrap();
        assert_eq!(open("a.zip", &packed).unwrap(), [part(CSS, b"a{}")]);
    }

    #[test]
    fn nothing_leads_out_of_the_folder() {
        for name in ["../a.png", "/a.png", "a/b.png", "..\\a.png", "C:a.png", "a\0.png", "con.png", "LPT1.png", "x .png.", " a.png", "-a.png", "é.png"] {
            let packed = pack(&[part(CSS, b"a{}"), part(name, &png(1, 1))]).unwrap();
            assert!(matches!(open("a", &packed), Err(Fault::Name | Fault::Kind)), "{name}");
        }
        for name in ["../theme.css", "../../theme.css", "/theme.css", "./theme.css"] {
            assert!(open("a", &pack(&[part(name, b"a{}")]).unwrap()).is_err(), "{name}");
        }
        let twice = pack(&[part(CSS, b"a{}"), part("a.png", &png(1, 1)), part("A.png", &png(1, 1))]).unwrap();
        assert_eq!(open("a", &twice), Err(Fault::Name));
    }

    #[test]
    fn a_link_is_refused() {
        let mut packed = pack(&[part(CSS, b"/etc/passwd")]).unwrap();
        let at = packed.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        packed[at + 38..at + 42].copy_from_slice(&(0o120777u32 << 16).to_le_bytes());
        assert_eq!(open("a", &packed), Err(Fault::Name));
    }

    #[test]
    fn only_what_a_theme_needs_comes_in() {
        for name in ["run.exe", "a.svg", "a.js", "theme.html", "noend", "b.css"] {
            assert_eq!(open("a", &pack(&[part(CSS, b"a{}"), part(name, b"x")]).unwrap()), Err(Fault::Kind), "{name}");
        }
        assert_eq!(open("a", &pack(&[part("a.png", &png(1, 1))]).unwrap()), Err(Fault::NoCss));
        // Not what its name says.
        assert_eq!(open("a", &pack(&[part(CSS, b"a{}"), part("a.png", b"MZ not a picture at all")]).unwrap()), Err(Fault::Picture));
        assert_eq!(open("a", &pack(&[part(CSS, b"a{}"), part("a.ttf", b"MZ not a font at all")]).unwrap()), Err(Fault::Font));
    }

    #[test]
    fn a_picture_is_measured_before_it_is_unpacked() {
        for (name, bytes, fits) in [
            ("a.png", png(4096, 1900), true),
            ("a.png", png(4097, 10), false),
            ("a.png", png(4096, 4096), false),
            ("a.png", png(0, 10), false),
            ("a.gif", gif(200, 200, 24), true),
            ("a.gif", gif(200, 200, 241), false),
            ("a.gif", gif(2000, 2000, 20), false),
            ("a.gif", gif(200, 200, 0), false),
            ("a.gif", gif(200, 200, 3)[..40].to_vec(), false),
            ("a.jpg", b"\xff\xd8\xff\xe0\0\x04ab\xff\xc2\0\x0b\x08\x03\x20\x04\xb0\x03".to_vec(), true),
            ("a.jpg", b"\xff\xd8\xff\xc0\0\x0b\x08\xff\xff\xff\xff\x03".to_vec(), false),
            ("a.jpg", b"\xff\xd8\xff\xe0\0\0".to_vec(), false),
        ] {
            assert_eq!(check(name, &bytes, Kind::Picture).is_ok(), fits, "{name} {}", bytes.len());
        }
    }

    #[test]
    fn a_small_file_that_unpacks_to_a_huge_one_is_stopped() {
        let huge = pack(&[part(CSS, &vec![b' '; MOST_CSS + 1])]).unwrap();
        assert!(huge.len() < 2_000);
        assert_eq!(open("a", &huge), Err(Fault::TooLarge));
        // The same, saying that it is small.
        let mut lies = huge.clone();
        let at = lies.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        lies[at + 24..at + 28].copy_from_slice(&10u32.to_le_bytes());
        assert_eq!(open("a", &lies), Err(Fault::Broken));
        let many: Vec<_> = (0..MOST_FILES).map(|i| part(&format!("{i}.png"), &png(1, 1))).chain([part(CSS, b"")]).collect();
        assert_eq!(open("a", &pack(&many).unwrap()), Err(Fault::TooMany));
        assert_eq!(open("a", &vec![0; MOST_PACKED + 1]), Err(Fault::TooLarge));
    }

    #[test]
    fn damaged_files_are_refused_and_never_break_it() {
        let whole = pack(&theme()).unwrap();
        for end in 0..whole.len() {
            assert!(open("a", &whole[..end]).is_err());
        }
        // Every byte changed in several ways: refused or read, but always over.
        for i in 0..whole.len() {
            for with in [0x00, 0xff, whole[i] ^ 0x01, whole[i] ^ 0x80] {
                let mut bent = whole.clone();
                bent[i] = with;
                let _ = open("a", &bent);
            }
        }
    }
}
