//! Media keys, headset buttons and the desktop's now-playing panel, over MPRIS, on the shared D-Bus connection.

use std::io;

use tokio::sync::{mpsc::UnboundedSender, watch};

use super::dbus::{self, Bus, INTROSPECTABLE, Message, PROPERTIES, Value};
use crate::protocol::{Ask, Player, Song, Status};

const NAME: &str = "org.mpris.MediaPlayer2.sanguine";
const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

/// Without a session bus there are simply no media keys.
pub fn start(shared: &crate::Shared, keys: UnboundedSender<Ask>) {
    let news = shared.news.subscribe();
    tokio::spawn(async move {
        let ran = async { run(&dbus::session().await?, news, keys).await };
        if let Err(e) = ran.await {
            log::warn!("no media keys: {e}");
        }
    });
}

/// Shows what plays and passes the keys on, until the news stops or the bus goes.
///
/// The name is asked for without taking it from anyone and without letting anyone take it: a second Sanguine
/// waits in line behind the first, which keeps the keys, and gets them by itself when the first one closes.
/// Taken from it, the first would leave nobody with them when the second closed.
pub async fn run(bus: &Bus, mut news: watch::Receiver<Player>, keys: UnboundedSender<Ask>) -> io::Result<()> {
    // Listened for before asking, so that the bus's word that the name is ours is never missed.
    let from_bus = |m: &Message| m.sender.as_deref() == Some(dbus::BUS) && m.text(0) == Some(NAME);
    let mut owning = bus.listen(None, move |m| (m.is(dbus::BUS, "NameAcquired") || m.is(dbus::BUS, "NameLost")) && from_bus(m)).await?;
    let mut calls = bus.serve(PATH);
    let mut ours = matches!(bus.request_name(NAME, 0).await?, 1 | 4);
    if !ours {
        log::info!("another Sanguine has the media keys: this one waits for them");
    }
    let mut shown = news.borrow_and_update().clone();
    loop {
        tokio::select! {
            Some(m) = owning.recv() => ours = m.is(dbus::BUS, "NameAcquired"),
            call = calls.recv() => match call {
                Some(call) => answer(bus, &call, &shown, &keys),
                None => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the session bus closed")),
            },
            changed = news.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                let p = news.borrow_and_update().clone();
                let changes = changed_properties(&shown, &p);
                shown = p;
                // One waiting for the name says nothing: the panel follows only the Sanguine that has it.
                if ours && !changes.is_empty() {
                    bus.send(&Message::signal(PATH, PROPERTIES, "PropertiesChanged", vec![Value::str(PLAYER), Value::properties(changes), Value::Array("s".into(), Vec::new())]))?;
                }
            }
        }
    }
}

fn playback_status(p: &Player) -> &'static str {
    match p.status {
        Status::Playing | Status::Loading => "Playing",
        Status::Paused => "Paused",
        Status::Idle => "Stopped",
    }
}

fn loop_status(p: &Player) -> &'static str {
    match p.repeat.as_str() {
        "track" => "Track",
        "context" => "Playlist",
        _ => "None",
    }
}

/// What the panel shows of a song. Nothing until there is one: a song can be known by its address alone at
/// first, and its title come later.
fn metadata(song: &Song) -> Value {
    if *song == Song::default() {
        return Value::properties(Vec::new());
    }
    let mut about = vec![
        ("xesam:title", Value::str(&song.title)),
        ("xesam:artist", Value::Array("s".into(), vec![Value::str(&song.artist)])),
        ("xesam:album", Value::str(&song.album)),
        ("mpris:length", Value::I64(i64::from(song.ms) * 1000)),
    ];
    if !song.cover.is_empty() {
        about.push(("mpris:artUrl", Value::str(&song.cover)));
    }
    Value::properties(about)
}

/// The properties that are told when they change.
fn changed_properties(before: &Player, now: &Player) -> Vec<(&'static str, Value)> {
    let mut changes = Vec::new();
    if before.track != now.track {
        changes.push(("Metadata", metadata(&now.track)));
    }
    if before.volume != now.volume {
        changes.push(("Volume", Value::F64(f64::from(now.volume) / 100.0)));
    }
    if before.shuffle != now.shuffle {
        changes.push(("Shuffle", Value::Bool(now.shuffle)));
    }
    if loop_status(before) != loop_status(now) {
        changes.push(("LoopStatus", Value::str(loop_status(now))));
    }
    if playback_status(before) != playback_status(now) {
        changes.push(("PlaybackStatus", Value::str(playback_status(now))));
    }
    changes
}

const ROOT_NAMES: [&str; 9] =
    ["CanQuit", "Fullscreen", "CanSetFullscreen", "CanRaise", "HasTrackList", "Identity", "DesktopEntry", "SupportedUriSchemes", "SupportedMimeTypes"];
const PLAYER_NAMES: [&str; 15] = [
    "PlaybackStatus",
    "LoopStatus",
    "Rate",
    "Shuffle",
    "Metadata",
    "Volume",
    "Position",
    "MinimumRate",
    "MaximumRate",
    "CanGoNext",
    "CanGoPrevious",
    "CanPlay",
    "CanPause",
    "CanSeek",
    "CanControl",
];

/// One property of the panel as it stands, or nothing for one it doesn't have.
fn property(interface: &str, name: &str, p: &Player) -> Option<Value> {
    Some(match (interface, name) {
        (ROOT, "CanQuit" | "Fullscreen" | "CanSetFullscreen" | "CanRaise" | "HasTrackList") => Value::Bool(false),
        (ROOT, "Identity") => Value::str("Sanguine"),
        (ROOT, "DesktopEntry") => Value::str(""),
        (ROOT, "SupportedUriSchemes" | "SupportedMimeTypes") => Value::Array("s".into(), Vec::new()),
        (PLAYER, "PlaybackStatus") => Value::str(playback_status(p)),
        (PLAYER, "LoopStatus") => Value::str(loop_status(p)),
        (PLAYER, "Rate" | "MinimumRate" | "MaximumRate") => Value::F64(1.0),
        (PLAYER, "Shuffle") => Value::Bool(p.shuffle),
        (PLAYER, "Metadata") => metadata(&p.track),
        (PLAYER, "Volume") => Value::F64(f64::from(p.volume) / 100.0),
        // Where the song is now, not where it was last reported.
        (PLAYER, "Position") => Value::I64(i64::from(crate::sound::place(p, crate::now_ms())) * 1000),
        (PLAYER, "CanGoNext" | "CanGoPrevious" | "CanPlay" | "CanPause" | "CanSeek" | "CanControl") => Value::Bool(true),
        _ => return None,
    })
}

fn all_properties(interface: &str, p: &Player) -> Option<Value> {
    let names: &[&str] = match interface {
        ROOT => &ROOT_NAMES,
        PLAYER => &PLAYER_NAMES,
        _ => return None,
    };
    Some(Value::properties(names.iter().filter_map(|n| Some((*n, property(interface, n, p)?))).collect()))
}

const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";

/// Answers one call made on the panel, passing on what the person pressed.
fn answer(bus: &Bus, call: &Message, p: &Player, keys: &UnboundedSender<Ask>) {
    let press = |ask: Ask| {
        let _ = keys.send(ask);
        bus.reply(call, Vec::new());
    };
    let (interface, member) = (call.interface.as_deref().unwrap_or_default(), call.member.as_deref().unwrap_or_default());
    match (interface, member, call.signature().as_str()) {
        (INTROSPECTABLE, "Introspect", "") => bus.reply(call, vec![Value::Str(format!("{}{INTROSPECTION}", dbus::INTROSPECTION_HEAD))]),
        (PROPERTIES, "Get", "ss") => match property(call.text(0).unwrap_or_default(), call.text(1).unwrap_or_default(), p) {
            Some(v) => bus.reply(call, vec![Value::variant(v)]),
            None => bus.error(call, "org.freedesktop.DBus.Error.UnknownProperty", "No such property"),
        },
        (PROPERTIES, "GetAll", "s") => match all_properties(call.text(0).unwrap_or_default(), p) {
            Some(all) => bus.reply(call, vec![all]),
            None => bus.error(call, "org.freedesktop.DBus.Error.UnknownInterface", "No such interface"),
        },
        (PROPERTIES, "Set", "ssv") => set(bus, call, keys),
        (ROOT, "Raise" | "Quit", "") => bus.reply(call, Vec::new()),
        (PLAYER, "Play", "") => press(Ask::Resume),
        (PLAYER, "Pause" | "Stop", "") => press(Ask::Pause),
        (PLAYER, "PlayPause", "") => press(if matches!(p.status, Status::Playing | Status::Loading) { Ask::Pause } else { Ask::Resume }),
        (PLAYER, "Next", "") => press(Ask::Next),
        (PLAYER, "Previous", "") => press(Ask::Previous),
        (PLAYER, "Seek", "x") => {
            let Some(Value::I64(by)) = call.body.first() else { return };
            let to = i64::from(crate::sound::place(p, crate::now_ms())).saturating_add(by / 1000).max(0);
            let to = if p.track.ms > 0 { to.min(i64::from(p.track.ms)) } else { to };
            press(Ask::Seek { ms: u32::try_from(to).unwrap_or(u32::MAX) })
        }
        // Which song it was said for is passed over.
        (PLAYER, "SetPosition", "ox") => {
            let Some(Value::I64(to)) = call.body.get(1) else { return };
            press(Ask::Seek { ms: u32::try_from((to / 1000).max(0)).unwrap_or(u32::MAX) })
        }
        (PLAYER, "OpenUri", "s") => bus.reply(call, Vec::new()),
        (INTROSPECTABLE, "Introspect", _)
        | (PROPERTIES, "Get" | "GetAll" | "Set", _)
        | (ROOT, "Raise" | "Quit", _)
        | (PLAYER, "Play" | "Pause" | "Stop" | "PlayPause" | "Next" | "Previous" | "Seek" | "SetPosition" | "OpenUri", _) => {
            bus.error(call, INVALID_ARGS, "Wrong arguments")
        }
        _ => bus.error(call, UNKNOWN_METHOD, "No such method"),
    }
}

/// Changes a property, as the person asked from the desktop. The panel shows it once the player has done it.
fn set(bus: &Bus, call: &Message, keys: &UnboundedSender<Ask>) {
    let (interface, name) = (call.text(0).unwrap_or_default(), call.text(1).unwrap_or_default());
    let value = call.body.get(2).map(Value::inner);
    let ask = match (interface, name, value) {
        (PLAYER, "Volume", Some(Value::F64(v))) => Some(Ask::Volume { percent: (v.clamp(0.0, 1.0) * 100.0).round() as u32 }),
        (PLAYER, "Shuffle", Some(Value::Bool(on))) => Some(Ask::Shuffle { on: *on }),
        // Taken, and nothing done with them.
        (PLAYER, "LoopStatus", Some(Value::Str(how))) if ["None", "Track", "Playlist"].contains(&how.as_str()) => None,
        (PLAYER, "Rate", Some(Value::F64(_))) | (ROOT, "Fullscreen", Some(Value::Bool(_))) => None,
        (PLAYER, "Volume" | "Shuffle" | "LoopStatus" | "Rate", _) | (ROOT, "Fullscreen", _) => return bus.error(call, INVALID_ARGS, "Wrong kind of value"),
        (ROOT | PLAYER, name, _) if ROOT_NAMES.contains(&name) || PLAYER_NAMES.contains(&name) => {
            return bus.error(call, "org.freedesktop.DBus.Error.PropertyReadOnly", "Read-only property");
        }
        (ROOT | PLAYER, _, _) => return bus.error(call, "org.freedesktop.DBus.Error.UnknownProperty", "No such property"),
        _ => return bus.error(call, "org.freedesktop.DBus.Error.UnknownInterface", "No such interface"),
    };
    if let Some(ask) = ask {
        let _ = keys.send(ask);
    }
    bus.reply(call, Vec::new());
}

const INTROSPECTION: &str = r#"<node>
 <interface name="org.freedesktop.DBus.Peer">
  <method name="Ping"/>
  <method name="GetMachineId"><arg type="s" name="machine_uuid" direction="out"/></method>
 </interface>
 <interface name="org.freedesktop.DBus.Introspectable">
  <method name="Introspect"><arg type="s" name="xml_data" direction="out"/></method>
 </interface>
 <interface name="org.freedesktop.DBus.Properties">
  <method name="Get"><arg type="s" name="interface_name" direction="in"/><arg type="s" name="property_name" direction="in"/><arg type="v" name="value" direction="out"/></method>
  <method name="GetAll"><arg type="s" name="interface_name" direction="in"/><arg type="a{sv}" name="properties" direction="out"/></method>
  <method name="Set"><arg type="s" name="interface_name" direction="in"/><arg type="s" name="property_name" direction="in"/><arg type="v" name="value" direction="in"/></method>
  <signal name="PropertiesChanged"><arg type="s" name="interface_name"/><arg type="a{sv}" name="changed_properties"/><arg type="as" name="invalidated_properties"/></signal>
 </interface>
 <interface name="org.mpris.MediaPlayer2">
  <method name="Raise"/>
  <method name="Quit"/>
  <property name="CanQuit" type="b" access="read"/>
  <property name="Fullscreen" type="b" access="readwrite"/>
  <property name="CanSetFullscreen" type="b" access="read"/>
  <property name="CanRaise" type="b" access="read"/>
  <property name="HasTrackList" type="b" access="read"/>
  <property name="Identity" type="s" access="read"/>
  <property name="DesktopEntry" type="s" access="read"/>
  <property name="SupportedUriSchemes" type="as" access="read"/>
  <property name="SupportedMimeTypes" type="as" access="read"/>
 </interface>
 <interface name="org.mpris.MediaPlayer2.Player">
  <method name="Next"/>
  <method name="Previous"/>
  <method name="Pause"/>
  <method name="PlayPause"/>
  <method name="Stop"/>
  <method name="Play"/>
  <method name="Seek"><arg type="x" name="Offset" direction="in"/></method>
  <method name="SetPosition"><arg type="o" name="TrackId" direction="in"/><arg type="x" name="Position" direction="in"/></method>
  <method name="OpenUri"><arg type="s" name="Uri" direction="in"/></method>
  <signal name="Seeked"><arg type="x" name="Position"/></signal>
  <property name="PlaybackStatus" type="s" access="read"/>
  <property name="LoopStatus" type="s" access="readwrite"/>
  <property name="Rate" type="d" access="readwrite"/>
  <property name="Shuffle" type="b" access="readwrite"/>
  <property name="Metadata" type="a{sv}" access="read"/>
  <property name="Volume" type="d" access="readwrite"/>
  <property name="Position" type="x" access="read"/>
  <property name="MinimumRate" type="d" access="read"/>
  <property name="MaximumRate" type="d" access="read"/>
  <property name="CanGoNext" type="b" access="read"/>
  <property name="CanGoPrevious" type="b" access="read"/>
  <property name="CanPlay" type="b" access="read"/>
  <property name="CanPause" type="b" access="read"/>
  <property name="CanSeek" type="b" access="read"/>
  <property name="CanControl" type="b" access="read"/>
 </interface>
</node>
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use dbus::private::Daemon;
    use std::time::Duration;
    use tokio::sync::mpsc;

    struct Panel {
        bus: Bus,
        news: watch::Sender<Player>,
        pressed: mpsc::UnboundedReceiver<Ask>,
        running: tokio::task::JoinHandle<io::Result<()>>,
    }

    async fn panel(daemon: &Daemon, player: Player) -> Panel {
        let bus = Bus::connect(&daemon.address).await.unwrap();
        let (news, heard) = watch::channel(player);
        let (keys, pressed) = mpsc::unbounded_channel();
        let running = tokio::spawn({
            let bus = bus.clone();
            async move { run(&bus, heard, keys).await }
        });
        Panel { bus, news, pressed, running }
    }

    async fn owner(bus: &Bus) -> Option<String> {
        let asked = bus.call(Message::call(dbus::BUS, "/org/freedesktop/DBus", dbus::BUS, "GetNameOwner", vec![Value::str(NAME)])).await;
        asked.ok().and_then(|a| a.first()?.as_str().map(String::from))
    }

    async fn until_owner(bus: &Bus, want: &str) {
        for _ in 0..250 {
            if owner(bus).await.as_deref() == Some(want) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{want} never got {NAME}; it is {:?}", owner(bus).await);
    }

    fn get(name: &str) -> Message {
        Message::call(NAME, PATH, PROPERTIES, "Get", vec![Value::str(PLAYER), Value::str(name)])
    }

    fn playing() -> Player {
        let track = Song {
            uri: "spotify:track:1".into(),
            title: "One".into(),
            artist: "Ann & Bob".into(),
            album: "Al".into(),
            cover: "https://i.scdn.co/image/ab".into(),
            ms: 200_000,
            ..Default::default()
        };
        Player {
            status: Status::Playing,
            track,
            position_ms: 1000,
            at_ms: crate::now_ms(),
            volume: 60,
            shuffle: true,
            repeat: "context".into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn the_desktop_reads_the_panel_and_its_keys_reach_the_player() {
        let Some(daemon) = Daemon::start("panel") else { return eprintln!("no dbus-daemon: skipped") };
        let mut panel = panel(&daemon, playing()).await;
        let desktop = Bus::connect(&daemon.address).await.unwrap();
        until_owner(&desktop, panel.bus.name()).await;
        let all = desktop.call(Message::call(NAME, PATH, PROPERTIES, "GetAll", vec![Value::str(PLAYER)])).await.unwrap();
        let Value::Dict(_, _, all) = &all[0] else { panic!("{all:?}") };
        let read = |name: &str| all.iter().find(|(k, _)| k.as_str() == Some(name)).map(|(_, v)| v.inner().clone());
        assert_eq!(all.len(), 15);
        assert_eq!(
            (read("PlaybackStatus"), read("LoopStatus"), read("Shuffle"), read("Volume")),
            (Some(Value::str("Playing")), Some(Value::str("Playlist")), Some(Value::Bool(true)), Some(Value::F64(0.6)))
        );
        assert_eq!((read("CanSeek"), read("CanControl"), read("Rate")), (Some(Value::Bool(true)), Some(Value::Bool(true)), Some(Value::F64(1.0))));
        let Some(Value::Dict(_, _, about)) = read("Metadata") else { panic!() };
        let about: Vec<(&str, Value)> = about.iter().map(|(k, v)| (k.as_str().unwrap(), v.inner().clone())).collect();
        assert!(
            about.contains(&("xesam:title", Value::str("One")))
                && about.contains(&("mpris:length", Value::I64(200_000_000)))
                && about.contains(&("mpris:artUrl", Value::str("https://i.scdn.co/image/ab")))
        );
        assert!(about.contains(&("xesam:artist", Value::Array("s".into(), vec![Value::str("Ann & Bob")]))));
        // The song plays on while nothing is reported.
        let Value::I64(position) = desktop.call(get("Position")).await.unwrap()[0].inner().clone() else { panic!() };
        assert!((1_000_000..2_000_000).contains(&position), "{position}");
        let root = desktop.call(Message::call(NAME, PATH, PROPERTIES, "GetAll", vec![Value::str(ROOT)])).await.unwrap();
        let Value::Dict(_, _, root) = &root[0] else { panic!() };
        assert!(root.contains(&(Value::str("Identity"), Value::variant(Value::str("Sanguine")))) && root.len() == 9);
        let xml = desktop.call(Message::call(NAME, PATH, INTROSPECTABLE, "Introspect", vec![])).await.unwrap();
        assert!(xml[0].as_str().unwrap().contains("<interface name=\"org.mpris.MediaPlayer2.Player\">"));
        let parent = desktop.call(Message::call(NAME, "/org/mpris", INTROSPECTABLE, "Introspect", vec![])).await.unwrap();
        assert!(parent[0].as_str().unwrap().contains("<node name=\"MediaPlayer2\"/>"));

        // Every key, as a desktop sends it.
        let call = |member: &str, body: Vec<Value>| Message::call(NAME, PATH, PLAYER, member, body);
        for (member, body, pressed) in [
            ("PlayPause", vec![], Ask::Pause),
            ("Play", vec![], Ask::Resume),
            ("Pause", vec![], Ask::Pause),
            ("Stop", vec![], Ask::Pause),
            ("Next", vec![], Ask::Next),
            ("Previous", vec![], Ask::Previous),
            ("SetPosition", vec![Value::Path("/org/mpris/MediaPlayer2/TrackList/NoTrack".into()), Value::I64(90_500_000)], Ask::Seek { ms: 90_500 }),
            ("SetPosition", vec![Value::Path("/a".into()), Value::I64(-5)], Ask::Seek { ms: 0 }),
            ("Seek", vec![Value::I64(-600_000_000)], Ask::Seek { ms: 0 }),
            ("Seek", vec![Value::I64(600_000_000)], Ask::Seek { ms: 200_000 }),
        ] {
            desktop.call(call(member, body)).await.unwrap();
            assert_eq!(panel.pressed.recv().await.unwrap(), pressed, "{member}");
        }
        let set = |name: &str, v: Value| Message::call(NAME, PATH, PROPERTIES, "Set", vec![Value::str(PLAYER), Value::str(name), Value::variant(v)]);
        desktop.call(set("Volume", Value::F64(0.333))).await.unwrap();
        assert_eq!(panel.pressed.recv().await.unwrap(), Ask::Volume { percent: 33 });
        desktop.call(set("Volume", Value::F64(7.0))).await.unwrap();
        assert_eq!(panel.pressed.recv().await.unwrap(), Ask::Volume { percent: 100 });
        desktop.call(set("Shuffle", Value::Bool(false))).await.unwrap();
        assert_eq!(panel.pressed.recv().await.unwrap(), Ask::Shuffle { on: false });
        desktop.call(set("LoopStatus", Value::str("Track"))).await.unwrap();
        desktop.call(Message::call(NAME, PATH, ROOT, "Raise", vec![])).await.unwrap();
        desktop.call(call("OpenUri", vec![Value::str("spotify:track:x")])).await.unwrap();
        assert!(panel.pressed.try_recv().is_err(), "nothing is done for those");
        for (wrong, error) in [
            (set("Identity", Value::str("x")), "PropertyReadOnly"),
            (set("Volume", Value::str("loud")), "InvalidArgs"),
            (set("Nothing", Value::Bool(true)), "UnknownProperty"),
            (call("Seek", vec![Value::I32(1)]), "InvalidArgs"),
            (call("Dance", vec![]), "UnknownMethod"),
            (get("Nothing"), "UnknownProperty"),
            (Message::call(NAME, PATH, PROPERTIES, "GetAll", vec![Value::str("org.example")]), "UnknownInterface"),
        ] {
            let e = desktop.call(wrong).await.unwrap_err().to_string();
            assert!(e.contains(error), "{e}");
        }

        // Changes are told, all at once, and only what changed.
        let rule = format!("type='signal',sender='{NAME}',interface='{PROPERTIES}',member='PropertiesChanged',path='{PATH}'");
        let mut told = desktop.listen(Some(&rule), |m| m.is(PROPERTIES, "PropertiesChanged")).await.unwrap();
        panel.news.send_modify(|p| (p.status, p.volume) = (Status::Paused, 20));
        let change = tokio::time::timeout(Duration::from_secs(5), told.recv()).await.unwrap().unwrap();
        assert_eq!(change.signature(), "sa{sv}as");
        assert_eq!(change.body[1], Value::properties(vec![("Volume", Value::F64(0.2)), ("PlaybackStatus", Value::str("Paused"))]));
        desktop.call(Message::call(NAME, PATH, PLAYER, "PlayPause", vec![])).await.unwrap();
        assert_eq!(panel.pressed.recv().await.unwrap(), Ask::Resume);
        panel.news.send_modify(|p| p.track.title = "One, at last".into());
        let change = tokio::time::timeout(Duration::from_secs(5), told.recv()).await.unwrap().unwrap();
        let Value::Dict(_, _, changed) = &change.body[1] else { panic!() };
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].0, Value::str("Metadata"));
        drop(panel.news);
        assert!(panel.running.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn a_second_sanguine_waits_for_the_keys_and_gets_them_when_the_first_closes() {
        let Some(daemon) = Daemon::start("queue") else { return eprintln!("no dbus-daemon: skipped") };
        let desktop = Bus::connect(&daemon.address).await.unwrap();
        let first = panel(&daemon, playing()).await;
        until_owner(&desktop, first.bus.name()).await;
        let rule = format!("type='signal',interface='{PROPERTIES}',member='PropertiesChanged',path='{PATH}'");
        let mut told = desktop.listen(Some(&rule), |m| m.is(PROPERTIES, "PropertiesChanged")).await.unwrap();
        let mut second = panel(&daemon, Player::default()).await;
        // In line, and never taking the name from the first.
        let mut queued = Vec::new();
        for _ in 0..50 {
            queued = desktop.call(Message::call(dbus::BUS, "/org/freedesktop/DBus", dbus::BUS, "ListQueuedOwners", vec![Value::str(NAME)])).await.unwrap();
            if matches!(&queued[0], Value::Array(_, names) if names.len() == 2) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(queued[0], Value::Array("s".into(), vec![Value::str(first.bus.name()), Value::str(second.bus.name())]));
        assert_eq!(owner(&desktop).await.as_deref(), Some(first.bus.name()));
        // The second says nothing while it waits; the keys still go to the first.
        second.news.send_modify(|p| p.volume = 5);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(told.try_recv().is_err());
        desktop.call(Message::call(NAME, PATH, PLAYER, "Next", vec![])).await.unwrap();
        assert!(second.pressed.try_recv().is_err());

        // The first closes: the second has the keys without asking again.
        first.running.abort();
        first.bus.close();
        drop(first.bus);
        until_owner(&desktop, second.bus.name()).await;
        desktop.call(Message::call(NAME, PATH, PLAYER, "Next", vec![])).await.unwrap();
        assert_eq!(second.pressed.recv().await.unwrap(), Ask::Next);
        second.news.send_modify(|p| p.volume = 6);
        let change = tokio::time::timeout(Duration::from_secs(5), told.recv()).await.unwrap().unwrap();
        assert_eq!((change.sender.as_deref(), &change.body[1]), (Some(second.bus.name()), &Value::properties(vec![("Volume", Value::F64(0.06))])));
    }

    /// Run by systemd's and by D-Bus's own tools, as a desktop's would, given the bus's address and never the
    /// one in the environment.
    async fn outside(program: &str, args: &[&str]) -> Option<String> {
        let out = tokio::process::Command::new(program).args(args).env_remove("DBUS_SESSION_BUS_ADDRESS").output().await.ok()?;
        assert!(out.status.success(), "{program} {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[tokio::test]
    async fn other_programs_read_and_drive_the_panel() {
        let Some(daemon) = Daemon::start("tools") else { return eprintln!("no dbus-daemon: skipped") };
        let mut panel = panel(&daemon, playing()).await;
        let desktop = Bus::connect(&daemon.address).await.unwrap();
        until_owner(&desktop, panel.bus.name()).await;
        let address = format!("--address={}", daemon.address);
        if let Some(all) = outside("busctl", &[&address, "--json=short", "call", NAME, PATH, PROPERTIES, "GetAll", "s", PLAYER]).await {
            for part in [
                r#""PlaybackStatus":{"type":"s","data":"Playing"}"#,
                r#""Volume":{"type":"d","data":5.99999"#,
                r#""xesam:artist":{"type":"as","data":["Ann & Bob"]}"#,
                r#""mpris:length":{"type":"x","data":200000000}"#,
            ] {
                assert!(all.contains(part), "{part} in {all}");
            }
            assert_eq!(outside("busctl", &[&address, "get-property", NAME, PATH, ROOT, "Identity"]).await.unwrap().trim(), r#"s "Sanguine""#);
            outside("busctl", &[&address, "set-property", NAME, PATH, PLAYER, "Volume", "d", "0.5"]).await;
            assert_eq!(panel.pressed.recv().await.unwrap(), Ask::Volume { percent: 50 });
            let tree = outside("busctl", &[&address, "tree", NAME]).await.unwrap();
            assert!(tree.contains("/org/mpris/MediaPlayer2"), "{tree}");
            let methods = outside("busctl", &[&address, "introspect", NAME, PATH, PLAYER]).await.unwrap();
            assert!(methods.contains(".SetPosition") && methods.contains(".CanSeek"), "{methods}");
        }
        let bus = format!("--bus={}", daemon.address);
        if outside("dbus-send", &[&bus, "--print-reply", &format!("--dest={NAME}"), PATH, "org.mpris.MediaPlayer2.Player.Next"]).await.is_some() {
            assert_eq!(panel.pressed.recv().await.unwrap(), Ask::Next);
            outside(
                "dbus-send",
                &[&bus, "--print-reply", &format!("--dest={NAME}"), PATH, "org.mpris.MediaPlayer2.Player.SetPosition", "objpath:/a", "int64:3000000"],
            )
            .await;
            assert_eq!(panel.pressed.recv().await.unwrap(), Ask::Seek { ms: 3000 });
            let shuffle = outside(
                "dbus-send",
                &[&bus, "--print-reply", &format!("--dest={NAME}"), PATH, "org.freedesktop.DBus.Properties.Get", &format!("string:{PLAYER}"), "string:Shuffle"],
            )
            .await
            .unwrap();
            assert!(shuffle.contains("boolean true"), "{shuffle}");
        }
    }

    #[test]
    fn the_panel_shows_what_plays_the_way_it_always_did() {
        let mut p = Player::default();
        assert_eq!((playback_status(&p), loop_status(&p)), ("Stopped", "None"));
        assert_eq!(metadata(&p.track), Value::properties(vec![]));
        p.repeat = "track".into();
        p.status = Status::Loading;
        assert_eq!((playback_status(&p), loop_status(&p)), ("Playing", "Track"));
        // Known by its address alone, it still has a title, empty.
        p.track.uri = "spotify:track:1".into();
        let Value::Dict(_, _, about) = metadata(&p.track) else { panic!() };
        assert_eq!(about.len(), 4);
        assert!(changed_properties(&p, &p).is_empty());
    }
}
