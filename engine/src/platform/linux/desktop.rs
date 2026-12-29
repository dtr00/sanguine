//! The desktop around Sanguine: whether it is light or dark, what the sound can go to, opening Sanguine
//! when the person logs in, and saying which song plays.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::dbus::{self, Bus, Message, Value};

use crate::protocol::{Device, Song};

/// Everywhere PipeWire can send sound. Empty without PipeWire: Soloist can only be told where to play there.
pub async fn devices() -> Vec<Device> {
    let list = crate::platform::quiet("pw-dump").kill_on_drop(true).stderr(std::process::Stdio::null()).output();
    match tokio::time::timeout(Duration::from_secs(3), list).await {
        Ok(Ok(out)) => sinks(&out.stdout),
        _ => Vec::new(),
    }
}

/// What `pw-dump` says of one object, and only the little needed of it: a dump is hundreds of kilobytes, and
/// read into a tree of values it took over two megabytes at once.
#[derive(serde::Deserialize)]
struct Object {
    info: Option<Info>,
}

#[derive(serde::Deserialize)]
struct Info {
    props: Option<Props>,
}

#[derive(serde::Deserialize)]
struct Props {
    #[serde(rename = "media.class", default, deserialize_with = "text")]
    class: Option<String>,
    #[serde(rename = "node.name", default, deserialize_with = "text")]
    name: Option<String>,
    #[serde(rename = "node.description", default, deserialize_with = "text")]
    description: Option<String>,
    #[serde(rename = "node.nick", default, deserialize_with = "text")]
    nick: Option<String>,
}

/// A text, or nothing when it is empty or something else.
fn text<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<String>, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Any {
        Text(String),
        Other(serde::de::IgnoredAny),
    }
    Ok(match serde::Deserialize::deserialize(from)? {
        Any::Text(text) => Some(text).filter(|t| !t.is_empty()),
        Any::Other(_) => None,
    })
}

fn sinks(dump: &[u8]) -> Vec<Device> {
    let all: Vec<Object> = serde_json::from_slice(dump).unwrap_or_default();
    let mut found: Vec<Device> = all
        .into_iter()
        .filter_map(|o| o.info?.props)
        .filter(|p| matches!(p.class.as_deref(), Some("Audio/Sink" | "Audio/Duplex")))
        .filter_map(|p| {
            let id = p.name?;
            let name = p.description.or(p.nick).unwrap_or_else(|| id.clone());
            Some(Device { id, name })
        })
        .collect();
    found.sort_by_key(|d| d.name.to_lowercase());
    found
}

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_SETTINGS: &str = "org.freedesktop.portal.Settings";
const LOOKS: (&str, &str) = ("org.freedesktop.appearance", "color-scheme");

/// Calls `tell` with whether the desktop is dark, now and whenever that changes. Never, where the desktop doesn't say.
pub async fn watch_look(tell: impl Fn(bool)) {
    let watched = async { follow_look(&dbus::session().await?, tell).await };
    if let Err(e) = watched.await {
        log::info!("the desktop doesn't say whether it is dark: {e}");
    }
}

async fn follow_look(bus: &Bus, tell: impl Fn(bool)) -> io::Result<()> {
    let rule = format!("type='signal',interface='{PORTAL_SETTINGS}',member='SettingChanged',arg0='{}',arg1='{}'", LOOKS.0, LOOKS.1);
    // Listened for before the first look, so that nothing is missed between the two.
    let mut changes = bus.listen(Some(&rule), |m| m.is(PORTAL_SETTINGS, "SettingChanged") && m.text(0) == Some(LOOKS.0) && m.text(1) == Some(LOOKS.1)).await?;
    let ask = |member| Message::call(PORTAL, "/org/freedesktop/portal/desktop", PORTAL_SETTINGS, member, vec![Value::str(LOOKS.0), Value::str(LOOKS.1)]);
    // An older portal has only `Read`, which wraps the value once more.
    let now = match bus.call(ask("ReadOne")).await {
        Ok(now) => now,
        Err(_) => bus.call(ask("Read")).await?,
    };
    match now.first().map(Value::inner) {
        Some(Value::U32(look)) => tell(*look == 1),
        other => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("the look is {other:?}"))),
    }
    while let Some(change) = changes.recv().await {
        if let Some(Value::U32(look)) = change.body.get(2).map(Value::inner) {
            tell(*look == 1);
        }
    }
    Ok(())
}

/// Whether the desktop's animations are off, by what its portal says of its own settings.
pub async fn less_motion() -> bool {
    let Ok(bus) = dbus::session().await else { return false };
    less_motion_by(&bus).await
}

async fn less_motion_by(bus: &Bus) -> bool {
    let read = async |place: &str, name: &str| {
        let ask = Message::call(PORTAL, "/org/freedesktop/portal/desktop", PORTAL_SETTINGS, "Read", vec![Value::str(place), Value::str(name)]);
        bus.call(ask).await.ok()?.first().map(|v| v.inner().clone())
    };
    match read("org.gnome.desktop.interface", "enable-animations").await {
        Some(Value::Bool(on)) => !on,
        _ => match read("org.kde.kdeglobals.KDE", "AnimationDurationFactor").await {
            Some(Value::Str(factor)) => factor.parse::<f64>().is_ok_and(|f| f == 0.0),
            Some(Value::F64(factor)) => factor == 0.0,
            _ => false,
        },
    }
}

/// Whether what nobody asked for may be loaded now: not while the screen is locked, nor over a network that is paid for by how much
/// goes over it. Where the computer doesn't say, it may.
pub async fn good_time() -> bool {
    let Ok(bus) = dbus::system().await else { return true };
    // It is hung up on when this ends.
    good_time_by(&bus).await
}

async fn good_time_by(bus: &Bus) -> bool {
    let get = |of: (&str, &str, &str, &str)| Message::call(of.0, of.1, "org.freedesktop.DBus.Properties", "Get", vec![Value::str(of.2), Value::str(of.3)]);
    let said = async |of| tokio::time::timeout(std::time::Duration::from_secs(1), bus.call(get(of))).await.ok()?.ok()?.first().map(|v| v.inner().clone());
    let locked = said(("org.freedesktop.login1", "/org/freedesktop/login1/session/auto", "org.freedesktop.login1.Session", "LockedHint")).await;
    let paid = said(("org.freedesktop.NetworkManager", "/org/freedesktop/NetworkManager", "org.freedesktop.NetworkManager", "Metered")).await;
    // 1 is yes, and 3 a guess that it is.
    !matches!(locked, Some(Value::Bool(true))) && !matches!(paid, Some(Value::U32(1 | 3)))
}

const NOTIFICATIONS: &str = "org.freedesktop.Notifications";

/// Says which song plays, in place of what `last` said. Answers the number to give next time.
pub async fn announce(song: &Song, picture: Option<PathBuf>, last: u32) -> u32 {
    let say = async { notify(&dbus::session().await?, song, picture, last).await };
    match tokio::time::timeout(Duration::from_secs(5), say).await {
        Ok(Ok(number)) => number,
        Ok(Err(e)) => {
            log::warn!("no notification: {e}");
            last
        }
        Err(_) => last,
    }
}

async fn notify(bus: &Bus, song: &Song, picture: Option<PathBuf>, last: u32) -> io::Result<u32> {
    let mut hints = vec![("suppress-sound", Value::Bool(true)), ("transient", Value::Bool(true)), ("desktop-entry", Value::str("sanguine"))];
    if let Some(p) = picture {
        hints.push(("image-path", Value::Str(p.to_string_lossy().into_owned())));
    }
    let what = vec![
        Value::str("Sanguine"),
        Value::U32(last),
        Value::str("sanguine"),
        Value::str(&song.title),
        Value::Str(plain(&song.artist)),
        Value::Array("s".into(), Vec::new()),
        Value::properties(hints),
        Value::I32(5000),
    ];
    let reply = bus.call(Message::call(NOTIFICATIONS, "/org/freedesktop/Notifications", NOTIFICATIONS, "Notify", what)).await?;
    match reply.first() {
        Some(Value::U32(number)) => Ok(*number),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "Notify answered something else")),
    }
}

/// Text that a notification won't take for markup.
fn plain(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn login_file() -> PathBuf {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    config.unwrap_or_else(|| crate::platform::home().join(".config")).join("autostart/sanguine.desktop")
}

/// The window's program: the one beside this, or the installed one.
fn window() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.join("sanguine")));
    [beside, Some(super::data_home().join("app/sanguine"))].into_iter().flatten().find(|p| p.is_file())
}

/// Whether Sanguine opens when the person logs in: `no`, `yes` or `minimized`. Nothing where it can't.
pub fn at_login() -> Option<&'static str> {
    window()?;
    Some(std::fs::read_to_string(login_file()).map_or("no", |t| read_login(&t)))
}

fn read_login(text: &str) -> &'static str {
    let says = |line: &str| text.lines().any(|l| l.trim() == line);
    if says("Hidden=true") || says("X-GNOME-Autostart-enabled=false") {
        "no"
    } else if text.lines().any(|l| l.starts_with("Exec=") && l.trim_end().ends_with(" --minimized")) {
        "minimized"
    } else {
        "yes"
    }
}

pub fn set_at_login(how: &str) -> std::io::Result<()> {
    let file = login_file();
    if how == "no" {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    let program = window().ok_or(std::io::ErrorKind::NotFound)?;
    std::fs::create_dir_all(file.parent().unwrap_or(Path::new("/")))?;
    std::fs::write(file, login_entry(&program, how == "minimized"))
}

fn login_entry(program: &Path, minimized: bool) -> String {
    // Quoted as the Desktop Entry rules ask, with every backslash doubled again for being in a file.
    let mut path = String::new();
    for c in program.to_string_lossy().chars() {
        match c {
            '\\' => path.push_str(r"\\\\"),
            '"' | '`' | '$' => path.extend(['\\', '\\', c]),
            '%' => path.push_str("%%"),
            c => path.push(c),
        }
    }
    format!(
        "[Desktop Entry]\nType=Application\nName=Sanguine\nComment=Play your Spotify music\nExec=\"{path}\"{}\nIcon=sanguine\nTerminal=false\n",
        if minimized { " --minimized" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_locked_screen_or_a_network_that_is_paid_for_is_no_time_for_guesses() {
        let Some(daemon) = dbus::private::Daemon::start("good-time") else { return };
        let asker = Bus::connect(&daemon.address).await.unwrap();
        // A computer that says nothing.
        assert!(good_time_by(&asker).await);
        let computer = Bus::connect(&daemon.address).await.unwrap();
        let mut logins = computer.serve("/org/freedesktop/login1/session/auto");
        let mut network = computer.serve("/org/freedesktop/NetworkManager");
        computer.request_name("org.freedesktop.login1", 0).await.unwrap();
        computer.request_name("org.freedesktop.NetworkManager", 0).await.unwrap();
        for (locked, metered, good) in [(false, 2, true), (true, 2, false), (false, 1, false), (false, 3, false), (false, 4, true), (false, 0, true)] {
            let answers = async {
                let call = logins.recv().await.unwrap();
                computer.reply(&call, vec![Value::variant(Value::Bool(locked))]);
                let call = network.recv().await.unwrap();
                computer.reply(&call, vec![Value::variant(Value::U32(metered))]);
            };
            assert_eq!(tokio::join!(good_time_by(&asker), answers).0, good, "{locked} {metered}");
        }
    }

    #[test]
    fn only_what_plays_sound_is_listed_by_the_name_people_know() {
        let dump = br#"[{"id":1,"info":{"props":{"media.class":"Audio/Sink","node.name":"b","node.description":"Speakers"}}},
            {"id":2,"info":{"props":{"media.class":"Audio/Source","node.name":"mic","node.description":"Mic"}}},
            {"id":3,"info":{"props":{"media.class":"Audio/Sink","node.name":"a","node.nick":"DAC"}}},
            {"id":4,"info":null},{"id":5,"info":{"props":{"media.class":"Audio/Sink"}}}]"#;
        assert_eq!(sinks(dump), [Device { id: "a".into(), name: "DAC".into() }, Device { id: "b".into(), name: "Speakers".into() }]);
        assert!(sinks(b"not json").is_empty());
    }

    #[test]
    fn a_dump_of_other_shapes_still_finds_the_sinks() {
        // As PipeWire writes them: metadata without info, props of every kind, a sink with odd values.
        let dump = br#"[
            {"id":0,"type":"PipeWire:Interface:Core","info":{"cookie":1,"user-name":"me","props":{"config.name":"pipewire.conf","cpu.max-align":32,"default.clock.rate":48000,"mem.allow-mlock":true}}},
            {"id":30,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[{"subject":0,"key":"default.audio.sink","type":"Spa:String:JSON","value":{"name":"alsa_output.usb"}}]},
            {"id":44,"type":"PipeWire:Interface:Node","info":{"max-input-ports":0,"state":"suspended","error":null,"props":{"media.class":"Audio/Sink","node.name":"alsa_output.usb","node.description":"","node.nick":"EVO4","object.id":44,"priority.session":1009,"audio.position":["FL","FR"],"node.pause-on-idle":false},"params":{"EnumFormat":[{"mediaType":"audio","rate":{"default":48000,"min":1,"max":384000}}]}}},
            {"id":45,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":"Audio/Duplex","node.name":"bt","node.description":["not","text"]}}},
            {"id":46,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":"Audio/Sink","node.name":""}}},
            {"id":47,"type":"PipeWire:Interface:Node","info":{"props":{"media.class":7,"node.name":"x"}}},
            {"id":48,"type":"PipeWire:Interface:Link","info":{"props":null}}
        ]"#;
        assert_eq!(sinks(dump), [Device { id: "bt".into(), name: "bt".into() }, Device { id: "alsa_output.usb".into(), name: "EVO4".into() }]);
        assert!(sinks(b"[]").is_empty() && sinks(b"{}").is_empty());
    }

    /// A dump saved from this computer, read without building it whole: `PW_DUMP=<file> cargo test`.
    #[test]
    fn a_saved_dump_is_read_in_little_memory() {
        let Some(file) = std::env::var_os("PW_DUMP") else { return };
        let dump = std::fs::read(file).unwrap();
        let (found, _, most) = crate::counted::cost(|| sinks(&dump));
        let (_, _, tree) = crate::counted::cost(|| serde_json::from_slice::<serde_json::Value>(&dump).unwrap());
        eprintln!("pw-dump of {} bytes: {} sinks, {most} bytes at the most; as a tree of values {tree}", dump.len(), found.len());
        assert!(!found.is_empty() && most * 20 < tree, "{most} against {tree}");
    }

    #[test]
    fn opening_at_login_is_read_as_it_is_written() {
        let program = Path::new("/home/a b/100%/sanguine");
        let entry = login_entry(program, false);
        assert!(entry.contains("Exec=\"/home/a b/100%%/sanguine\"\n"), "{entry}");
        assert!(login_entry(Path::new(r"/a$b\c"), false).contains(r#"Exec="/a\\$b\\\\c""#));
        assert_eq!(read_login(&entry), "yes");
        assert_eq!(read_login(&login_entry(program, true)), "minimized");
        // Turned off in the desktop's own settings.
        assert_eq!(read_login(&(entry.clone() + "X-GNOME-Autostart-enabled=false\n")), "no");
        assert_eq!(read_login(&(entry + "Hidden=true\n")), "no");
    }

    /// A stand-in for the desktop's portal and notifications, on a bus of its own.
    async fn desktop(daemon: &dbus::private::Daemon, look: Value) -> (Bus, tokio::sync::mpsc::UnboundedReceiver<Message>) {
        let desktop = Bus::connect(&daemon.address).await.unwrap();
        assert_eq!(desktop.request_name(PORTAL, 4).await.unwrap(), 1);
        assert_eq!(desktop.request_name(NOTIFICATIONS, 4).await.unwrap(), 1);
        let (mut portal, mut notices) = (desktop.serve("/org/freedesktop/portal/desktop"), desktop.serve("/org/freedesktop/Notifications"));
        let (told, heard) = tokio::sync::mpsc::unbounded_channel();
        let d = desktop.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(call) = portal.recv() => match (call.member.as_deref(), &look) {
                        // An older portal, without ReadOne.
                        (Some("ReadOne"), Value::Variant(_)) => d.error(&call, "org.freedesktop.DBus.Error.UnknownMethod", "no"),
                        (Some("ReadOne" | "Read"), look) if call.text(0) == Some(LOOKS.0) && call.text(1) == Some(LOOKS.1) => d.reply(&call, vec![Value::variant(look.clone())]),
                        _ => d.error(&call, "org.freedesktop.portal.Error.NotFound", "no"),
                    },
                    Some(call) = notices.recv() => {
                        d.reply(&call, vec![Value::U32(41 + call.body.get(1).map_or(0, |v| if let Value::U32(n) = v { *n } else { 0 }))]);
                        let _ = told.send(call);
                    }
                    else => break,
                }
            }
        });
        (desktop, heard)
    }

    #[tokio::test]
    async fn the_desktops_look_is_followed_on_a_bus_of_its_own() {
        let Some(daemon) = dbus::private::Daemon::start("look") else { return eprintln!("no dbus-daemon: skipped") };
        for (look, first) in [(Value::U32(1), true), (Value::variant(Value::U32(2)), false)] {
            let (portal, _) = desktop(&daemon, look).await;
            let sanguine = Bus::connect(&daemon.address).await.unwrap();
            let (said, mut heard) = tokio::sync::mpsc::unbounded_channel();
            let watching = tokio::spawn(async move { follow_look(&sanguine, move |dark| said.send(dark).unwrap()).await });
            assert_eq!(heard.recv().await, Some(first));
            let change = |setting: &str, v: u32| {
                Message::signal(
                    "/org/freedesktop/portal/desktop",
                    PORTAL_SETTINGS,
                    "SettingChanged",
                    vec![Value::str(LOOKS.0), Value::str(setting), Value::variant(Value::U32(v))],
                )
            };
            portal.send(&change("accent-color", 1)).unwrap();
            portal.send(&change(LOOKS.1, 1)).unwrap();
            portal.send(&change(LOOKS.1, 0)).unwrap();
            assert_eq!((heard.recv().await, heard.recv().await), (Some(true), Some(false)));
            watching.abort();
            portal.close();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Where nobody says, nothing is said.
        let sanguine = Bus::connect(&daemon.address).await.unwrap();
        assert!(follow_look(&sanguine, |_| panic!("nobody said")).await.is_err());
    }

    #[tokio::test]
    async fn a_song_is_announced_over_the_same_connection_each_time() {
        let Some(daemon) = dbus::private::Daemon::start("notify") else { return eprintln!("no dbus-daemon: skipped") };
        let (_desktop, mut told) = desktop(&daemon, Value::U32(0)).await;
        let sanguine = Bus::connect(&daemon.address).await.unwrap();
        let song = Song { title: "One".into(), artist: "Simon & <b>".into(), ..Default::default() };
        let first = notify(&sanguine, &song, Some(PathBuf::from("/covers/ab")), 0).await.unwrap();
        let second = notify(&sanguine, &song, None, first).await.unwrap();
        assert_eq!((first, second), (41, 82));
        let call = told.recv().await.unwrap();
        assert_eq!(call.signature(), "susssasa{sv}i");
        assert_eq!(call.sender.as_deref(), Some(sanguine.name()));
        assert_eq!(&call.body[..5], [Value::str("Sanguine"), Value::U32(0), Value::str("sanguine"), Value::str("One"), Value::str("Simon &amp; &lt;b&gt;")]);
        assert_eq!(call.body[7], Value::I32(5000));
        let Value::Dict(_, _, hints) = &call.body[6] else { panic!() };
        assert!(
            hints.contains(&(Value::str("image-path"), Value::variant(Value::str("/covers/ab"))))
                && hints.contains(&(Value::str("transient"), Value::variant(Value::Bool(true))))
        );
        let call = told.recv().await.unwrap();
        assert_eq!((call.body[1].clone(), call.sender.as_deref()), (Value::U32(41), Some(sanguine.name())));
        let Value::Dict(_, _, hints) = &call.body[6] else { panic!() };
        assert_eq!(hints.len(), 3);
    }

    #[test]
    fn an_artist_is_not_taken_for_markup() {
        assert_eq!(plain("Simon & <b>"), "Simon &amp; &lt;b&gt;");
    }
}
