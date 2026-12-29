//! The desktop's own dialogs for picking a file, by its portal, and by a small program of the desktop's where there is none.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use super::dbus::{self, Bus, Message, Value};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PLACE: &str = "/org/freedesktop/portal/desktop";
const CHOOSER: &str = "org.freedesktop.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.portal.Request";

/// Has the person pick a file whose name ends in one of `ends`. Nothing when they think better of it.
pub async fn open(title: &str, ends: &[&str]) -> io::Result<Option<PathBuf>> {
    let name = if ends.contains(&"png") { "Pictures" } else { "Themes" };
    let patterns =
        ends.iter().flat_map(|e| [format!("*.{e}"), format!("*.{}", e.to_uppercase())]).map(|p| Value::Struct(vec![Value::U32(0), Value::Str(p)])).collect();
    let filters = Value::Array("(sa(us))".into(), vec![Value::Struct(vec![Value::str(name), Value::Array("(us)".into(), patterns)])]);
    match dbus::session().await {
        Ok(bus) => match ask(&bus, "OpenFile", title, vec![("filters", filters)]).await {
            Err(e) => plainer(title, None, ends).await.map_err(|_| e),
            done => done,
        },
        Err(e) => plainer(title, None, ends).await.map_err(|_| e),
    }
}

/// Has the person say where a file goes, which is called `name` unless they say otherwise. It always ends in `end`.
pub async fn save(title: &str, name: &str, end: &str) -> io::Result<Option<PathBuf>> {
    let picked = match dbus::session().await {
        Ok(bus) => match ask(&bus, "SaveFile", title, vec![("current_name", Value::str(name))]).await {
            Err(e) => plainer(title, Some(name), &[]).await.map_err(|_| e),
            done => done,
        },
        Err(e) => plainer(title, Some(name), &[]).await.map_err(|_| e),
    };
    Ok(picked?.map(|p| super::super::dialog::ending(p, end)))
}

async fn ask(bus: &Bus, what: &str, title: &str, mut options: Vec<(&str, Value)>) -> io::Result<Option<PathBuf>> {
    static ASKED: AtomicU32 = AtomicU32::new(0);
    let token = format!("sanguine{}_{}", std::process::id(), ASKED.fetch_add(1, Relaxed));
    // Where the answer will come, known before asking so that a quick one isn't missed.
    let place = format!("{PLACE}/request/{}/{token}", bus.name().trim_start_matches(':').replace('.', "_"));
    let rule = format!("type='signal',interface='{REQUEST}',member='Response',path='{place}'");
    let at = place.clone();
    let mut answers = bus.listen(Some(&rule), move |m| m.is(REQUEST, "Response") && m.path.as_deref() == Some(at.as_str())).await?;
    options.push(("handle_token", Value::Str(token)));
    bus.call(Message::call(PORTAL, PLACE, CHOOSER, what, vec![Value::str(""), Value::str(title), Value::properties(options)])).await?;
    let answer = answers.recv().await.ok_or(io::ErrorKind::BrokenPipe)?;
    match (answer.body.first(), answer.body.get(1)) {
        (Some(Value::U32(0)), Some(Value::Dict(_, _, said))) => {
            let uris = said.iter().find(|(k, _)| k.as_str() == Some("uris")).map(|(_, v)| v.inner());
            let first = if let Some(Value::Array(_, all)) = uris { all.first().and_then(Value::as_str) } else { None };
            first.and_then(path_of).map(Some).ok_or_else(|| io::ErrorKind::InvalidData.into())
        }
        (Some(Value::U32(1)), _) => Ok(None),
        _ => Err(io::Error::other("the dialog ended by itself")),
    }
}

/// The path in `file:///a%20b`.
fn path_of(uri: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let rest = uri.strip_prefix("file://")?;
    let bytes = &rest.as_bytes()[rest.find('/')?..];
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(std::ffi::OsString::from_vec(out).into())
}

/// The same by kdialog or zenity, whichever is there.
async fn plainer(title: &str, save: Option<&str>, ends: &[&str]) -> io::Result<Option<PathBuf>> {
    let patterns = ends.iter().map(|e| format!("*.{e}")).collect::<Vec<_>>().join(" ");
    let zenity: Vec<String> = match save {
        Some(name) => vec!["--file-selection".into(), format!("--title={title}"), "--save".into(), format!("--filename={name}")],
        None => vec!["--file-selection".into(), format!("--title={title}"), format!("--file-filter={patterns}")],
    };
    let kdialog: Vec<String> = match save {
        Some(name) => vec!["--title".into(), title.into(), "--getsavefilename".into(), name.into()],
        None => vec!["--title".into(), title.into(), "--getopenfilename".into(), ".".into(), patterns],
    };
    for (program, args) in [("zenity", zenity), ("kdialog", kdialog)] {
        let mut command = tokio::process::Command::new(program);
        command.args(args).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        super::memory::as_set_by_the_computer(&mut command);
        let Ok(done) = command.output().await else { continue };
        let said = String::from_utf8_lossy(&done.stdout).trim_end_matches('\n').to_string();
        return Ok((done.status.success() && !said.is_empty()).then(|| said.into()));
    }
    Err(io::ErrorKind::NotFound.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_read_from_its_address() {
        assert_eq!(path_of("file:///home/me/My%20theme%C3%A9.css"), Some("/home/me/My themeé.css".into()));
        assert_eq!(path_of("file://host/a"), Some("/a".into()));
        for bad in ["http://a/b", "file://", "file:///a%2", "file:///a%zz"] {
            assert_eq!(path_of(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn the_portal_is_asked_and_its_answer_heard() {
        let Some(daemon) = dbus::private::Daemon::start("dialog") else { return };
        let desktop = Bus::connect(&daemon.address).await.unwrap();
        assert_eq!(desktop.request_name(PORTAL, 4).await.unwrap(), 1);
        let mut calls = desktop.serve(PLACE);
        let d = desktop.clone();
        tokio::spawn(async move {
            for answer in [0u32, 1, 2] {
                let call = calls.recv().await.unwrap();
                let Some(Value::Dict(_, _, options)) = call.body.get(2) else { panic!("no options") };
                let token = options.iter().find(|(k, _)| k.as_str() == Some("handle_token")).unwrap().1.inner().as_str().unwrap().to_string();
                let place = format!("{PLACE}/request/{}/{token}", call.sender.as_deref().unwrap().trim_start_matches(':').replace('.', "_"));
                d.reply(&call, vec![Value::Path(place.clone())]);
                let uris = Value::Array("s".into(), vec![Value::str("file:///tmp/a%20b.css")]);
                d.send(&Message::signal(&place, REQUEST, "Response", vec![Value::U32(answer), Value::properties(vec![("uris", uris)])])).unwrap();
            }
        });
        let bus = Bus::connect(&daemon.address).await.unwrap();
        assert_eq!(ask(&bus, "OpenFile", "t", vec![]).await.unwrap(), Some("/tmp/a b.css".into()));
        assert_eq!(ask(&bus, "OpenFile", "t", vec![]).await.unwrap(), None);
        assert!(ask(&bus, "SaveFile", "t", vec![]).await.is_err());
    }
}
