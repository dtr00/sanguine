//! The person's themes: a folder for each, and one for their own changes, which lie over the one that is chosen. The window
//! reads them by itself. The engine adds, packs and removes them, and says when one was changed in another program.

pub mod pack;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use crate::protocol::{Ask, Tell, ThemeNews};
use crate::{
    lock,
    platform::{self, dialog::Pick},
    tell,
};
use pack::{CSS, ENDING, Fault, Part};

/// The folder of the person's own changes. No theme can have this name, as one never starts with a dot.
const OWN: &str = ".own";

/// Where people find more themes.
const MORE: &str = "https://github.com/dtr00/sanguine/tree/main/themes";

fn root() -> PathBuf {
    // As the window has it.
    #[cfg(not(test))]
    return platform::data_home().join("themes");
    #[cfg(test)]
    std::env::temp_dir().join(format!("sanguine-themes-tests-{}-{:?}", std::process::id(), std::thread::current().id()))
}

/// The folder of theme `id`, or of the person's own changes for "". Nothing for what can't be one.
fn folder(id: &str) -> Option<PathBuf> {
    match id {
        "" => Some(root().join(OWN)),
        _ => (id == plain_id(id)).then(|| root().join(id)),
    }
}

/// `name` as a folder can be called: small letters, digits and lines between them.
fn plain_id(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() == 48 {
            break;
        }
    }
    let out = out.trim_end_matches('-');
    // One without a letter that is known here, or that Windows keeps for itself.
    if out.is_empty() || pack::kept_by_windows(out) { format!("theme-{out}").trim_end_matches('-').into() } else { out.into() }
}

/// What a theme's CSS says it is called, as `@name` in its first comment.
fn said_name(css: &str) -> Option<String> {
    let head = css.trim_start_matches('\u{feff}').trim_start().strip_prefix("/*")?.split("*/").next()?;
    let line = head.lines().find_map(|l| l.trim_start_matches([' ', '*', '\t']).strip_prefix("@name "))?;
    let name: String = line.trim().chars().filter(|c| !c.is_control()).take(60).collect();
    (!name.is_empty()).then_some(name)
}

fn css_of(parts: &[Part]) -> &str {
    parts.iter().find(|p| p.name == CSS).and_then(|p| std::str::from_utf8(&p.bytes).ok()).unwrap_or_default()
}

/// A theme that was read and passed, waiting for the person to say whether it may take the place of one they have.
static WAITING: Mutex<Option<(String, Vec<Part>)>> = Mutex::new(None);

/// Does what the window asks about themes.
pub fn answer(ask: Ask) {
    /// What looks for changed files of what is worn now.
    static WATCHING: Mutex<Option<tokio::task::JoinHandle<()>>> = Mutex::new(None);
    let task = match ask {
        Ask::AddTheme => tokio::spawn(add()),
        Ask::ReplaceTheme => tokio::spawn(replace()),
        Ask::RemoveTheme { id } => tokio::spawn(remove(id)),
        Ask::ExportTheme { id, own, maker } => tokio::spawn(export(id, own, maker)),
        Ask::ShowTheme { id } => tokio::spawn(show(id)),
        Ask::MoreThemes => tokio::spawn(more()),
        Ask::ThemePicture => tokio::spawn(picture()),
        Ask::WearTheme { id, own } => {
            if let Some(old) = lock(&WATCHING).replace(tokio::spawn(watch(Worn { id, own }))) {
                old.abort();
            }
            return;
        }
        _ => return,
    };
    // It goes on by itself.
    drop(task);
}

/// Does `work` with files on a thread of its own, as a slow disk must not hold up the music, and one after another, as they share
/// folders. Nothing when it broke off.
async fn on_disk<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    static ONE: Mutex<()> = Mutex::new(());
    let done = tokio::task::spawn_blocking(move || {
        let _one = lock(&ONE);
        work()
    });
    done.await.inspect_err(|e| log::error!("a task about themes broke off: {e}")).ok()
}

/// Has the person pick a file and adds the theme in it.
async fn add() {
    match platform::dialog::open(Pick::Theme).await {
        Ok(Some(file)) => {
            on_disk(move || add_file(&file)).await;
        }
        Ok(None) => {}
        Err(e) => no_dialog(&e),
    }
}

/// Adds the theme that waits in place of the one with its name.
async fn replace() {
    let Some((id, parts)) = lock(&WAITING).take() else { return };
    on_disk(move || say_added(&id, put(&id, &parts))).await;
}

fn add_file(file: &Path) {
    let (id, name, parts) = match read(file) {
        Ok(read) => read,
        Err(fault) => return refuse(fault),
    };
    if folder(&id).is_some_and(|f| f.exists()) {
        *lock(&WAITING) = Some((id.clone(), parts));
        return tell(Tell::Theme { news: ThemeNews::There, id, name, why: "" });
    }
    say_added(&id, put(&id, &parts));
}

/// The theme in `file`: the name of its folder, what it is called, and what is in it.
fn read(file: &Path) -> Result<(String, String, Vec<Part>), Fault> {
    let about = std::fs::metadata(file).map_err(|_| Fault::Disk)?;
    if !about.is_file() {
        return Err(Fault::Broken);
    }
    if about.len() > pack::MOST_PACKED as u64 {
        return Err(Fault::TooLarge);
    }
    let bytes = std::fs::read(file).map_err(|_| Fault::Disk)?;
    let named = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let parts = pack::open(&named, &bytes)?;
    let stem = named.rsplit_once('.').map_or(named.as_str(), |(stem, _)| stem);
    let name = said_name(css_of(&parts)).unwrap_or_else(|| stem.to_string());
    Ok((plain_id(&name), name, parts))
}

fn say_added(id: &str, done: Result<(), Fault>) {
    match done {
        Ok(()) => tell(Tell::Theme { news: ThemeNews::Added, id: id.into(), name: String::new(), why: "" }),
        Err(fault) => refuse(fault),
    }
}

fn refuse(fault: Fault) {
    log::warn!("this theme isn't added: {fault:?}");
    tell(Tell::Theme { news: ThemeNews::Refused, id: String::new(), name: String::new(), why: fault.word() });
}

/// Puts a theme in its folder. It is written beside it first, so there is all of it or nothing, and the old one until then.
fn put(id: &str, parts: &[Part]) -> Result<(), Fault> {
    let to = folder(id).ok_or(Fault::Name)?;
    let (new, old) = (root().join(".new"), root().join(".old"));
    let clear = |dir: &Path| if dir.exists() { std::fs::remove_dir_all(dir) } else { Ok(()) };
    let written = || -> std::io::Result<()> {
        clear(&new)?;
        clear(&old)?;
        std::fs::create_dir_all(&new)?;
        for p in parts {
            std::fs::write(new.join(&p.name), &p.bytes)?;
        }
        if to.exists() {
            std::fs::rename(&to, &old)?;
        }
        std::fs::rename(&new, &to).inspect_err(|_| {
            let _ = std::fs::rename(&old, &to);
        })
    };
    let done = written();
    let _ = clear(&new);
    if done.is_ok() {
        let _ = clear(&old);
    }
    done.map_err(|e| {
        log::error!("writing a theme: {e}");
        Fault::Disk
    })
}

async fn remove(id: String) {
    if !id.is_empty() {
        on_disk(move || remove_folder(&id)).await;
    }
}

fn remove_folder(id: &str) {
    let done = folder(id).ok_or(std::io::ErrorKind::NotFound.into()).and_then(std::fs::remove_dir_all);
    match done {
        Ok(()) => tell(Tell::Theme { news: ThemeNews::Removed, id: id.into(), name: String::new(), why: "" }),
        Err(e) => {
            log::error!("removing a theme: {e}");
            tell(Tell::Notice { why: "Couldn’t remove the theme", fix: "Close programs that use its files, then try again", of: None });
        }
    }
}

/// Has the person say where, and saves theme `id` there as one file, or with `own` their changes over it, by `maker`.
async fn export(id: String, own: bool, maker: String) {
    let Some(gathered) = on_disk(move || gather(&id, own)).await else { return };
    let parts = match gathered {
        Ok(parts) => parts,
        Err(fault) => {
            log::error!("packing a theme: {fault:?}");
            return tell(Tell::Theme { news: ThemeNews::Unsaved, id: String::new(), name: String::new(), why: fault.word() });
        }
    };
    let called = said_name(css_of(&parts)).filter(|_| !own).unwrap_or_else(|| "My theme".into());
    let safe: String = called.chars().map(|c| if c.is_alphanumeric() || " -_".contains(c) { c } else { '-' }).collect();
    let to = match platform::dialog::save("Export theme", &format!("{}.{ENDING}", safe.trim()), ENDING).await {
        Ok(Some(to)) => to,
        Ok(None) => return,
        Err(e) => return no_dialog(&e),
    };
    let done = on_disk(move || save(parts, &to, own.then_some(maker.as_str())).inspect_err(|e| log::error!("saving a theme: {e}")).is_ok()).await;
    let (news, why) = if done == Some(true) { (ThemeNews::Saved, "") } else { (ThemeNews::Unsaved, Fault::Disk.word()) };
    tell(Tell::Theme { news, id: String::new(), name: String::new(), why });
}

/// `text` as it can stand in a comment of CSS: on one line, and without what would end that.
fn in_comment(text: &str) -> String {
    let plain: String = text.chars().filter(|c| !c.is_control()).take(60).collect();
    plain.replace("*/", "").trim().to_string()
}

/// Writes `parts` to the file `to`. A look of one's own is called after that, and says who made it when they gave a name.
fn save(mut parts: Vec<Part>, to: &Path, maker: Option<&str>) -> std::io::Result<()> {
    if let Some(maker) = maker {
        let stem = to.file_stem().map(|s| in_comment(&s.to_string_lossy())).unwrap_or_default();
        let by = Some(in_comment(maker)).filter(|m| !m.is_empty()).map(|m| format!("\n   @author {m}")).unwrap_or_default();
        if let Some(css) = parts.iter_mut().find(|p| p.name == CSS) {
            let mut all = format!("/* @name {stem}{by} */\n").into_bytes();
            all.append(&mut css.bytes);
            css.bytes = all;
        }
    }
    let packed = pack::pack(&parts)?;
    let (beside, mut file) = new_beside(to)?;
    let done = std::io::Write::write_all(&mut file, &packed);
    // Windows moves no file that is open.
    drop(file);
    done.and_then(|()| std::fs::rename(&beside, to)).inspect_err(|_| {
        let _ = std::fs::remove_file(&beside);
    })
}

/// A new file in the folder of `to`, for what is to become that. Nothing that is there already is touched.
fn new_beside(to: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    for n in 0..100 {
        let path = to.with_file_name(format!(".sanguine-{}-{n}.part", std::process::id()));
        match std::fs::File::create_new(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            made => return made.map(|file| (path, file)),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// `css` with `to` wherever the file name `from` is all there is: in a url( ), in quotes, or in a variable or its fallback, which can
/// come to be in one. Words that are only shown stay as they are, and so do notes.
fn with_file(css: &str, from: &str, to: &str) -> String {
    let bare = without_notes(css);
    let mut out = String::with_capacity(css.len());
    // Where the declaration began that it is in, whether its words are only shown, once its name is read, and how far it is.
    let (mut line, mut shown, mut at) = (0, None, 0);
    while at < bare.len() {
        let piece = &bare[at..at + piece_len(&bare[at..])];
        let end = at + piece.len();
        let name = piece.split_at_checked(4).filter(|(start, _)| start.eq_ignore_ascii_case("url(")).map_or(piece, |(_, name)| name);
        let name = name.trim_matches(|c: char| "\"'".contains(c) || c.is_ascii_whitespace());
        let mut rest = at;
        if shown != Some(true) && name.strip_prefix("./").unwrap_or(name) == from {
            let named = at + piece.find(from).unwrap_or_default();
            out.push_str(&css[at..named]);
            out.push_str(to);
            rest = named + from.len();
        }
        out.push_str(&css[rest..end]);
        match piece {
            ":" if shown.is_none() => shown = Some(bare[line..at].trim().eq_ignore_ascii_case("content")),
            ";" | "{" | "}" => (line, shown) = (end, None),
            _ => {}
        }
        at = end;
    }
    out
}

/// `css` with spaces for its notes, so that everything else stays where it is. The window reads it the same way.
fn without_notes(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    while out.len() < css.len() {
        let rest = &css[out.len()..];
        if let Some(note) = rest.strip_prefix("/*") {
            let long = note.find("*/").map_or(rest.len(), |n| n + 4);
            out.extend(std::iter::repeat_n(' ', long));
        } else {
            let words = if rest.starts_with(['"', '\'']) { quoted_len(rest) } else { 1 };
            let next = |i: &usize| b"/\"'".contains(&rest.as_bytes()[*i]);
            out.push_str(&rest[..(words..rest.len()).find(next).unwrap_or(rest.len())]);
        }
    }
    out
}

/// How long the first piece of `text` is: words in quotes, a url( ) up to its bracket, one mark, or what is before the next of these.
/// There are no notes in it.
fn piece_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    let url_at = |i: usize| bytes[i..].get(..4).is_some_and(|b| b.eq_ignore_ascii_case(b"url("));
    match bytes[0] {
        b'"' | b'\'' => quoted_len(text),
        b'(' | b')' | b',' | b':' | b';' | b'{' | b'}' => 1,
        _ if url_at(0) => {
            // A name without quotes can have brackets in it. One in quotes or with a variable is looked at piece by piece.
            let inner = &text[4..4 + bracketed_len(&text[4..])];
            if inner.contains("var(") || inner.trim_start().starts_with(['"', '\'']) { 4 } else { 4 + inner.len() }
        }
        _ => {
            let ends = |i: &usize| b"(),:;{}\"'".contains(&bytes[*i]);
            let long = (0..bytes.len()).find(ends).unwrap_or(bytes.len());
            if long > 3 && url_at(long - 3) { long - 3 } else { long }
        }
    }
}

/// How long the words in quotes are that `text` starts with, with both quotes. A line ends them, too.
fn quoted_len(text: &str) -> usize {
    let (quote, mut escaped) = (text.as_bytes()[0], false);
    for (i, b) in text.bytes().enumerate().skip(1) {
        match b {
            b'\n' => return i,
            _ if escaped => escaped = false,
            b'\\' => escaped = true,
            _ if b == quote => return i + 1,
            _ => {}
        }
    }
    text.len()
}

/// How far it is in `text` to the bracket that closes the one before it. No file name is as long as where it gives up.
fn bracketed_len(text: &str) -> usize {
    let mut open = 1;
    for (i, b) in text.bytes().enumerate().take(2000) {
        open += i32::from(b == b'(') - i32::from(b == b')');
        if open == 0 {
            return i;
        }
    }
    0
}

/// What is in theme `id`, or in none for "", and with `own` the person's changes after it.
fn gather(id: &str, own: bool) -> Result<Vec<Part>, Fault> {
    let mut parts = if id.is_empty() { vec![Part { name: CSS.into(), bytes: Vec::new() }] } else { pack::from_folder(&folder(id).ok_or(Fault::Name)?)? };
    let mine = folder("").filter(|f| own && f.join(CSS).exists());
    let Some(mine) = mine else { return Ok(parts) };
    let mut added = pack::from_folder(&mine)?;
    let mut css = String::from(css_of(&added));
    let mut taken: Vec<String> = parts.iter().chain(&added).map(|p| p.name.to_ascii_lowercase()).collect();
    for p in added.iter_mut().filter(|p| p.name != CSS) {
        // Two pictures of one name: the person's gets another that none has, and their CSS asks for it by that.
        if parts.iter().any(|q| q.name.eq_ignore_ascii_case(&p.name) && q.bytes != p.bytes) {
            let other = (1..)
                .map(|n| if n == 1 { format!("own-{}", p.name) } else { format!("own-{n}-{}", p.name) })
                .find(|o| !taken.contains(&o.to_ascii_lowercase()));
            let other = other.ok_or(Fault::Name)?;
            css = with_file(&css, &p.name, &other);
            taken.push(other.to_ascii_lowercase());
            p.name = other;
        }
    }
    parts.iter_mut().filter(|p| p.name == CSS).for_each(|p| {
        p.bytes.extend(b"\n");
        p.bytes.extend(css.as_bytes());
    });
    for p in added {
        if !parts.iter().any(|q| q.name.eq_ignore_ascii_case(&p.name)) {
            parts.push(p);
        }
    }
    // It has to come in again elsewhere.
    pack::open("", &pack::pack(&parts).map_err(|_| Fault::Disk)?)
}

/// Has the person pick a picture and puts it beside their own changes. The window hears what it is called there.
async fn picture() {
    let file = match platform::dialog::open(Pick::Picture).await {
        Ok(Some(file)) => file,
        Ok(None) => return,
        Err(e) => return no_dialog(&e),
    };
    match on_disk(move || keep_picture(&file)).await.unwrap_or(Err(Fault::Disk)) {
        Ok((name, (wide, high))) => tell(Tell::Picked { name, wide, high }),
        Err(fault) => tell(Tell::Theme { news: ThemeNews::Unused, id: String::new(), name: String::new(), why: fault.word() }),
    }
}

/// What the picture `file` is called beside their changes, and how large it is.
fn keep_picture(file: &Path) -> Result<(String, (u32, u32)), Fault> {
    let own = folder("").ok_or(Fault::Disk)?;
    if std::fs::metadata(file).map_err(|_| Fault::Disk)?.len() > pack::MOST_PACKED as u64 {
        return Err(Fault::TooLarge);
    }
    let bytes = std::fs::read(file).map_err(|_| Fault::Disk)?;
    let named = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, end) = named.rsplit_once('.').ok_or(Fault::Kind)?;
    let (stem, end) = (plain_id(stem), end.to_ascii_lowercase());
    // Another picture of that name stays as it is.
    let name = (1..100)
        .map(|n| if n == 1 { format!("{stem}.{end}") } else { format!("{stem}-{n}.{end}") })
        .find(|name| std::fs::read(own.join(name)).map_or(true, |there| there == bytes))
        .ok_or(Fault::TooMany)?;
    let size = pack::fits(&name, &bytes)?;
    std::fs::create_dir_all(&own).and_then(|()| std::fs::write(own.join(&name), &bytes)).map_err(|_| Fault::Disk)?;
    Ok((name, size))
}

/// Shows the files of theme `id`, or opens the person's own CSS in the program they write text with.
async fn show(id: String) {
    let Some(at) = folder(&id) else { return };
    if !id.is_empty() {
        platform::open_in_browser(&at.to_string_lossy()).await;
        return;
    }
    let css = at.join(CSS);
    let made = {
        let css = css.clone();
        on_disk(move || start_own(&at, &css).is_ok()).await
    };
    if made != Some(true) {
        return tell(Tell::Notice { why: "Couldn’t open your changes", fix: "Try again", of: None });
    }
    if !platform::edit_text(&css).await {
        tell(Tell::Notice { why: "Couldn’t open a text editor", fix: "Open the file in your own", of: None });
        platform::open_in_browser(&css.with_file_name("").to_string_lossy()).await;
    }
}

/// Makes the file of the person's own changes, with where the names are to be found, unless there is one.
fn start_own(at: &Path, css: &Path) -> std::io::Result<()> {
    if css.exists() {
        return Ok(());
    }
    let start = "/* Your changes. Each save shows in Sanguine at once. The names of all parts are on\n   https://github.com/dtr00/sanguine/blob/main/themes/README.md */\n";
    std::fs::create_dir_all(at)?;
    std::fs::write(css, start)
}

async fn more() {
    platform::open_in_browser(MORE).await;
}

pub fn no_dialog(e: &std::io::Error) {
    log::error!("no file dialog: {e}");
    tell(Tell::Notice { why: "Couldn’t open the file dialog", fix: "Try again", of: None });
}

/// What the window looks like: the theme that is chosen, if any, and whether the person's own changes lie over it.
#[derive(Clone, PartialEq, Eq)]
struct Worn {
    id: String,
    own: bool,
}

/// When each file of what is worn was last written, and how large it is.
fn stamp(worn: &Worn) -> Vec<(PathBuf, Option<SystemTime>, u64)> {
    let mut out = Vec::new();
    for dir in [(!worn.id.is_empty()).then(|| folder(&worn.id)).flatten(), worn.own.then(|| folder("")).flatten()].into_iter().flatten() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten().take(200) {
            if let Ok(about) = e.metadata() {
                out.push((e.path(), about.modified().ok(), about.len()));
            }
        }
    }
    out.sort();
    out
}

/// Tells the window whenever a file of what it wears is saved. Without a theme nothing is looked at.
async fn watch(worn: Worn) {
    if worn.id.is_empty() && !worn.own {
        return;
    }
    let look = || {
        let worn = worn.clone();
        on_disk(move || stamp(&worn))
    };
    let mut last = look().await;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = look().await;
        if now != last {
            last = now;
            tell(Tell::Theme { news: ThemeNews::Changed, id: String::new(), name: String::new(), why: "" });
        }
    }
}

/// `sanguine-engine pack-theme <folder> <file>`: makes the one file of a theme from its folder, for `scripts/pack-themes`.
pub fn pack_by_hand(from: &Path, to: &Path) -> Result<(), String> {
    let parts = pack::from_folder(from).map_err(|f| format!("{} isn’t a theme: {f:?}", from.display()))?;
    pack::pack(&parts).and_then(|bytes| std::fs::write(to, bytes)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, bytes: &[u8]) -> Part {
        Part { name: name.into(), bytes: bytes.into() }
    }

    const GIF: &[u8] = b"GIF89a\x01\0\x01\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x01\0\0;";

    /// An empty folder of its own for each test, as each runs on a thread of its own.
    fn fresh() -> PathBuf {
        let _ = std::fs::remove_dir_all(root());
        std::fs::create_dir_all(root()).unwrap();
        root()
    }

    #[test]
    fn a_name_becomes_a_folder_that_leads_nowhere() {
        for (name, id) in [
            ("Dusk", "dusk"),
            ("  My  Theme! ", "my-theme"),
            ("../../etc", "etc"),
            ("..", "theme"),
            ("", "theme"),
            ("夜", "theme"),
            ("CON", "theme-con"),
            ("a/b\\c", "a-b-c"),
        ] {
            assert_eq!(plain_id(name), id);
        }
        for id in ["..", "../x", "a/b", ".own", "A", "a b", "-a"] {
            assert_eq!(folder(id), None, "{id}");
        }
        assert_eq!(said_name("/*\n * @name  Dusk \n */ a{}"), Some("Dusk".into()));
        assert_eq!(said_name("a{} /* @name Late */"), None);
    }

    #[test]
    fn a_theme_is_added_whole_or_not_at_all() {
        let root = fresh();
        put("dusk", &[part(CSS, b"one"), part("a.gif", GIF)]).unwrap();
        put("dusk", &[part(CSS, b"two")]).unwrap();
        assert_eq!(std::fs::read(root.join("dusk/theme.css")).unwrap(), b"two");
        assert!(!root.join("dusk/a.gif").exists());
        // One that can't be written leaves the old one as it was.
        assert_eq!(put("dusk", &[part(CSS, b"three"), part("no/such/folder", b"x")]), Err(Fault::Disk));
        assert_eq!(std::fs::read(root.join("dusk/theme.css")).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_picture_of_a_name_that_is_taken_keeps_its_own_bytes() {
        let root = fresh();
        let (one, two, three) = (GIF.to_vec(), [GIF, b" "].concat(), [GIF, b"  "].concat());
        put("dusk", &[part(CSS, b".a{background:url(a.gif)} .b{background:url(own-a.gif)}"), part("a.gif", &one), part("own-a.gif", &two)]).unwrap();
        let own = root.join(OWN);
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("a.gif"), &three).unwrap();
        std::fs::write(own.join("ba.gif"), &two).unwrap();
        std::fs::write(own.join(CSS), ".c{background:url(\n\t\"./a.gif\"\n)} .d{background:url( 'ba.gif' )} .e::after{content:\"a.gif\"}").unwrap();
        let parts = gather("dusk", true).unwrap();
        let of = |name: &str| parts.iter().find(|p| p.name == name).unwrap().bytes.clone();
        assert_eq!((of("a.gif"), of("own-a.gif"), of("own-2-a.gif"), of("ba.gif")), (one, two.clone(), three, two));
        assert!(css_of(&parts).ends_with(".c{background:url(\n\t\"./own-2-a.gif\"\n)} .d{background:url( 'ba.gif' )} .e::after{content:\"a.gif\"}"));
    }

    #[test]
    fn a_file_gets_its_new_name_wherever_it_is_asked_for() {
        // Each has the name once more or less, with what becomes of it.
        for (css, then) in [
            (":root{--picture: a.gif;--b:\"./a.gif\"}", ":root{--picture: z.gif;--b:\"./z.gif\"}"),
            (".d{background:url(\n a.gif )}", ".d{background:url(\n z.gif )}"),
            (".g{background:url(var(--none,a.gif))}", ".g{background:url(var(--none,z.gif))}"),
            (".h{--i:var(--none, \"a.gif\")}", ".h{--i:var(--none, \"z.gif\")}"),
            (".e{ /* a.gif: */ background: URL('a.gif') }", ".e{ /* a.gif: */ background: URL('z.gif') }"),
            (".f{background: red url(/* note */ a.gif)}", ".f{background: red url(/* note */ z.gif)}"),
            (".f{/* é */background: url(/* 1) */a.gif)/* a.gif */}", ".f{/* é */background: url(/* 1) */z.gif)/* a.gif */}"),
            (".f{--a: \"/*\"; --b: a.gif; --c: \"*/\"}", ".f{--a: \"/*\"; --b: z.gif; --c: \"*/\"}"),
        ] {
            assert_eq!(with_file(css, "a.gif", "z.gif"), then);
        }
        for same in [
            ".e::after{content:\"a.gif\"}",
            ".e::after{/* note */ content: \"hello; a.gif\"}",
            ".f{background:url(ba.gif)}",
            ".f{background:url(\"b a.gif\")}",
            ".f{background:url(b a.gif)}",
            ".f{background:url(b (a.gif))}",
            ".f{background: url(b (a.gif))}",
            ".f{background: url(/* a.gif */ b.gif)}",
            "/* a.gif",
            "\"a.gif x",
            "",
        ] {
            assert_eq!(with_file(same, "a.gif", "z.gif"), same);
        }
        for hostile in ["url(", "url(var(", "a b\n", "url(/* var( */ ", "\"", ":a ", "/* */ ", "/", "content"] {
            let css = " ".repeat(128 * 1024) + &hostile.repeat(128 * 1024 / hostile.len());
            let begun = std::time::Instant::now();
            with_file(&css, "a.gif", "z.gif");
            assert!(begun.elapsed().as_secs() < 5, "{hostile:?} takes too long");
        }
        assert_eq!(with_file(".é{background:url(a (1).gif)}", "a (1).gif", "z.gif"), ".é{background:url(z.gif)}");
        assert_eq!(with_file(".é{background: é url(a (1).gif)}", "a (1).gif", "z.gif"), ".é{background: é url(z.gif)}");
    }

    #[test]
    fn an_export_touches_no_other_file() {
        let root = fresh();
        std::fs::write(root.join("Night.part"), "mine").unwrap();
        save(vec![part(CSS, b".a{color:red}")], &root.join("Night.sanguine-theme"), None).unwrap();
        assert_eq!(std::fs::read(root.join("Night.part")).unwrap(), b"mine");
        // Where it can't be put, nothing of it is left behind.
        std::fs::create_dir_all(root.join("Full.sanguine-theme/inside")).unwrap();
        assert!(save(vec![part(CSS, b".a{color:red}")], &root.join("Full.sanguine-theme"), None).is_err());
        assert_eq!(std::fs::read_dir(&root).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(".sanguine-")).count(), 0);
    }

    #[test]
    fn a_look_goes_out_and_comes_in_again() {
        let root = fresh();
        put("dusk", &[part(CSS, b"/* @name Dusk */ .a{background:url(a.gif)}"), part("a.gif", GIF), part("shown.gif", GIF)]).unwrap();
        let own = root.join(OWN);
        std::fs::create_dir_all(&own).unwrap();
        let other = [GIF, b" "].concat();
        std::fs::write(own.join("a.gif"), &other).unwrap();
        std::fs::write(own.join(CSS), ".b{background:url(a.gif)}").unwrap();
        let file = root.join("Night out.sanguine-theme");
        save(gather("dusk", true).unwrap(), &file, Some("Ann */ B\n@name x")).unwrap();
        let (id, name, parts) = read(&file).unwrap();
        assert_eq!((id.as_str(), name.as_str()), ("night-out", "Night out"));
        // Whatever a name has in it, it stays in the comment.
        assert!(css_of(&parts).starts_with("/* @name Night out\n   @author Ann  B@name x */\n"));
        assert!(css_of(&parts).contains(".b{background:url(own-a.gif)}"));
        assert_eq!(parts.iter().find(|p| p.name == "own-a.gif").unwrap().bytes, other);
        assert_eq!(parts.iter().find(|p| p.name == "a.gif").unwrap().bytes, GIF);
        // Nothing in it asks for this one.
        assert!(parts.iter().all(|p| p.name != "shown.gif"));
        // The theme alone is as it came.
        assert_eq!(gather("dusk", false).unwrap(), pack::from_folder(&root.join("dusk")).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_picture_is_kept_beside_what_is_there() {
        let root = fresh();
        let file = root.join("My Cat.GIF");
        std::fs::write(&file, GIF).unwrap();
        assert_eq!(keep_picture(&file).unwrap().0, "my-cat.gif");
        assert_eq!(keep_picture(&file).unwrap().0, "my-cat.gif");
        std::fs::write(&file, [GIF, b" "].concat()).unwrap();
        assert_eq!(keep_picture(&file).unwrap().0, "my-cat-2.gif");
        std::fs::write(&file, b"not a picture").unwrap();
        assert_eq!(keep_picture(&file), Err(Fault::Picture));
        // Larger than it may be unpacked, by what its first bytes say.
        let wide = root.join("wide.png");
        std::fs::write(&wide, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x14\x50\0\0\x14\x50").unwrap();
        assert_eq!(keep_picture(&wide), Err(Fault::TooWide));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_saved_file_is_noticed() {
        let root = fresh();
        put("dusk", &[part(CSS, b"one")]).unwrap();
        let worn = Worn { id: "dusk".into(), own: false };
        let before = stamp(&worn);
        assert_eq!(stamp(&worn), before);
        std::fs::write(root.join("dusk/theme.css"), "longer").unwrap();
        assert_ne!(stamp(&worn), before);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// The files people download from GitHub are made from the folders beside them.
    #[test]
    fn the_packed_examples_are_what_their_folders_are() {
        let all = Path::new(env!("CARGO_MANIFEST_DIR")).join("../themes");
        for name in ["arcade", "dusk", "newsprint"] {
            let parts = pack::from_folder(&all.join(name)).unwrap();
            let packed = std::fs::read(all.join(format!("{name}.{ENDING}"))).unwrap_or_default();
            assert_eq!(pack::open("", &packed), Ok(parts), "run scripts/pack-themes");
        }
    }
}
