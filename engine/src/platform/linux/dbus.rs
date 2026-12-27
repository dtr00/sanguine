//! A D-Bus client of our own: the wire format (version 1), signing in to the session bus, and one shared
//! connection for the media keys, the desktop's look and its notifications. It runs on the engine's one thread.
//!
//! Only what Sanguine uses is here: method calls and their answers, signals, and objects others call. No file
//! descriptors are passed, and no services are started.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex, Weak};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::{Notify, mpsc, oneshot};

use crate::lock;

/// Nothing Sanguine is sent comes near this; the bus itself allows 128 MB.
const BIGGEST: usize = 16 << 20;
/// How deep values may nest, as the specification allows.
const DEEPEST: u32 = 64;

pub const BUS: &str = "org.freedesktop.DBus";
pub const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
pub const INTROSPECTABLE: &str = "org.freedesktop.DBus.Introspectable";
const PEER: &str = "org.freedesktop.DBus.Peer";

/// One value as D-Bus carries it.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Byte(u8),
    Bool(bool),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(String),
    Path(String),
    Sig(String),
    Variant(Box<Value>),
    /// The signature of each element, and the elements.
    Array(String, Vec<Value>),
    /// The signatures of the keys and of the values, and the pairs.
    Dict(String, String, Vec<(Value, Value)>),
    Struct(Vec<Value>),
}

impl Value {
    pub fn signature(&self) -> String {
        match self {
            Value::Byte(_) => "y".into(),
            Value::Bool(_) => "b".into(),
            Value::I16(_) => "n".into(),
            Value::U16(_) => "q".into(),
            Value::I32(_) => "i".into(),
            Value::U32(_) => "u".into(),
            Value::I64(_) => "x".into(),
            Value::U64(_) => "t".into(),
            Value::F64(_) => "d".into(),
            Value::Str(_) => "s".into(),
            Value::Path(_) => "o".into(),
            Value::Sig(_) => "g".into(),
            Value::Variant(_) => "v".into(),
            Value::Array(of, _) => format!("a{of}"),
            Value::Dict(k, v, _) => format!("a{{{k}{v}}}"),
            Value::Struct(fields) => format!("({})", fields.iter().map(Value::signature).collect::<String>()),
        }
    }

    pub fn str(text: &str) -> Value {
        Value::Str(text.into())
    }

    pub fn variant(v: Value) -> Value {
        Value::Variant(Box::new(v))
    }

    /// A dictionary of names and values of any kind, as properties and hints are given.
    pub fn properties(pairs: Vec<(&str, Value)>) -> Value {
        Value::Dict("s".into(), "v".into(), pairs.into_iter().map(|(k, v)| (Value::str(k), Value::variant(v))).collect())
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) | Value::Path(s) | Value::Sig(s) => Some(s),
            _ => None,
        }
    }

    /// What is inside, however many variants deep.
    pub fn inner(&self) -> &Value {
        match self {
            Value::Variant(v) => v.inner(),
            v => v,
        }
    }
}

/// How each kind of value is lined up: at a multiple of this many bytes from the start of the message.
fn alignment(code: u8) -> usize {
    match code {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 4,
    }
}

fn bad<T>(why: &str) -> io::Result<T> {
    Err(io::Error::new(io::ErrorKind::InvalidData, format!("D-Bus: {why}")))
}

/// Writes values in D-Bus's little-endian form. Its first byte must be at a multiple of 8 in the message.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    fn align(&mut self, to: usize) {
        while !self.bytes.len().is_multiple_of(to) {
            self.bytes.push(0);
        }
    }

    fn raw<const N: usize>(&mut self, bytes: [u8; N]) {
        self.align(N);
        self.bytes.extend_from_slice(&bytes);
    }

    fn put(&mut self, v: &Value) {
        match v {
            Value::Byte(b) => self.bytes.push(*b),
            Value::Bool(b) => self.raw(u32::from(*b).to_le_bytes()),
            Value::I16(n) => self.raw(n.to_le_bytes()),
            Value::U16(n) => self.raw(n.to_le_bytes()),
            Value::I32(n) => self.raw(n.to_le_bytes()),
            Value::U32(n) => self.raw(n.to_le_bytes()),
            Value::I64(n) => self.raw(n.to_le_bytes()),
            Value::U64(n) => self.raw(n.to_le_bytes()),
            Value::F64(n) => self.raw(n.to_le_bytes()),
            Value::Str(s) | Value::Path(s) => {
                self.raw((s.len() as u32).to_le_bytes());
                self.bytes.extend_from_slice(s.as_bytes());
                self.bytes.push(0);
            }
            Value::Sig(s) => {
                self.bytes.push(s.len() as u8);
                self.bytes.extend_from_slice(s.as_bytes());
                self.bytes.push(0);
            }
            Value::Variant(inner) => {
                self.put(&Value::Sig(inner.signature()));
                self.put(inner);
            }
            Value::Array(of, items) => self.array(alignment(of.as_bytes().first().copied().unwrap_or(b'y')), |w| items.iter().for_each(|i| w.put(i))),
            Value::Dict(_, _, pairs) => self.array(8, |w| {
                for (k, v) in pairs {
                    w.align(8);
                    w.put(k);
                    w.put(v);
                }
            }),
            Value::Struct(fields) => {
                self.align(8);
                fields.iter().for_each(|f| self.put(f));
            }
        }
    }

    /// An array's length, then its elements from their first alignment on. The length leaves that padding out.
    fn array(&mut self, align: usize, items: impl FnOnce(&mut Writer)) {
        self.raw(0u32.to_le_bytes());
        let length_at = self.bytes.len() - 4;
        self.align(align);
        let start = self.bytes.len();
        items(self);
        let length = (self.bytes.len() - start) as u32;
        self.bytes[length_at..length_at + 4].copy_from_slice(&length.to_le_bytes());
    }
}

/// Reads values written in either byte order. Alignment counts from the start of `bytes`, which is the start
/// of the message or of its body.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    big: bool,
}

impl Reader<'_> {
    fn align(&mut self, to: usize) -> io::Result<()> {
        let to = self.at.next_multiple_of(to);
        if to > self.bytes.len() {
            return bad("cut short");
        }
        self.at = to;
        Ok(())
    }

    /// `N` bytes lined up on `N`, in little-endian order whichever order they were written in.
    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        self.align(N)?;
        let Some(bytes) = self.bytes.get(self.at..self.at + N) else { return bad("cut short") };
        self.at += N;
        let mut out = [0; N];
        out.copy_from_slice(bytes);
        if self.big {
            out.reverse();
        }
        Ok(out)
    }

    fn u8(&mut self) -> io::Result<u8> {
        let Some(b) = self.bytes.get(self.at) else { return bad("cut short") };
        self.at += 1;
        Ok(*b)
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take()?))
    }

    fn text(&mut self, length: usize) -> io::Result<String> {
        let Some(bytes) = self.bytes.get(self.at..self.at.saturating_add(length).saturating_add(1)) else { return bad("cut short") };
        if bytes[length] != 0 {
            return bad("text without its end");
        }
        self.at += length + 1;
        String::from_utf8(bytes[..length].to_vec()).or_else(|_| bad("text that isn't UTF-8"))
    }

    fn signature(&mut self) -> io::Result<String> {
        let length = usize::from(self.u8()?);
        self.text(length)
    }

    /// One complete value of the type that starts at `sig[*at]`, moving `at` past that type.
    fn value(&mut self, sig: &[u8], at: &mut usize, depth: u32) -> io::Result<Value> {
        if depth > DEEPEST {
            return bad("nested too deep");
        }
        let Some(&code) = sig.get(*at) else { return bad("signature cut short") };
        *at += 1;
        Ok(match code {
            b'y' => Value::Byte(self.u8()?),
            b'b' => match self.u32()? {
                0 => Value::Bool(false),
                1 => Value::Bool(true),
                _ => return bad("a boolean that is neither"),
            },
            b'n' => Value::I16(i16::from_le_bytes(self.take()?)),
            b'q' => Value::U16(u16::from_le_bytes(self.take()?)),
            b'i' => Value::I32(i32::from_le_bytes(self.take()?)),
            b'u' => Value::U32(self.u32()?),
            b'x' => Value::I64(i64::from_le_bytes(self.take()?)),
            b't' => Value::U64(u64::from_le_bytes(self.take()?)),
            b'd' => Value::F64(f64::from_le_bytes(self.take()?)),
            b's' | b'o' => {
                let length = self.u32()? as usize;
                let text = self.text(length)?;
                if code == b's' { Value::Str(text) } else { Value::Path(text) }
            }
            b'g' => Value::Sig(self.signature()?),
            b'v' => {
                let inner = self.signature()?;
                let mut i = 0;
                let v = self.value(inner.as_bytes(), &mut i, depth + 1)?;
                if i != inner.len() {
                    return bad("a variant of more than one value");
                }
                Value::variant(v)
            }
            b'a' => {
                let length = self.u32()? as usize;
                let first = *at;
                let after = skip(sig, first, depth + 1)?;
                let of = &sig[first..after];
                self.align(alignment(of[0]))?;
                let end = self.at.checked_add(length).filter(|e| *e <= self.bytes.len() && length <= BIGGEST);
                let Some(end) = end else { return bad("an array longer than its message") };
                *at = after;
                if of[0] == b'{' {
                    let mut pairs = Vec::new();
                    while self.at < end {
                        self.align(8)?;
                        let mut i = 1;
                        let k = self.value(of, &mut i, depth + 1)?;
                        let v = self.value(of, &mut i, depth + 1)?;
                        pairs.push((k, v));
                    }
                    if self.at != end {
                        return bad("an array not as long as it says");
                    }
                    let key_end = skip(of, 1, depth + 1)?;
                    return Ok(Value::Dict(text_of(&of[1..key_end]), text_of(&of[key_end..of.len() - 1]), pairs));
                }
                let mut items = Vec::new();
                while self.at < end {
                    items.push(self.value(of, &mut 0, depth + 1)?);
                }
                if self.at != end {
                    return bad("an array not as long as it says");
                }
                Value::Array(text_of(of), items)
            }
            b'(' => {
                // Checked whole first, so a struct that is never closed is refused.
                skip(sig, *at - 1, depth)?;
                self.align(8)?;
                let mut fields = Vec::new();
                while sig.get(*at) != Some(&b')') {
                    fields.push(self.value(sig, at, depth + 1)?);
                }
                *at += 1;
                Value::Struct(fields)
            }
            _ => return bad("a type Sanguine doesn't know"),
        })
    }
}

fn text_of(sig: &[u8]) -> String {
    String::from_utf8_lossy(sig).into_owned()
}

/// Where the complete type that starts at `sig[at]` ends.
fn skip(sig: &[u8], at: usize, depth: u32) -> io::Result<usize> {
    if depth > DEEPEST {
        return bad("nested too deep");
    }
    match sig.get(at) {
        None => bad("signature cut short"),
        Some(b'a') => skip(sig, at + 1, depth + 1),
        Some(b'(') => {
            let mut i = at + 1;
            if sig.get(i) == Some(&b')') {
                return bad("an empty struct");
            }
            while sig.get(i) != Some(&b')') {
                i = skip(sig, i, depth + 1)?;
            }
            Ok(i + 1)
        }
        Some(b'{') => {
            let key = skip(sig, at + 1, depth + 1)?;
            let value = skip(sig, key, depth + 1)?;
            if sig.get(value) != Some(&b'}') {
                return bad("a dictionary entry of other than two");
            }
            Ok(value + 1)
        }
        Some(b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g' | b'v') => Ok(at + 1),
        Some(_) => bad("a type Sanguine doesn't know"),
    }
}

/// Every value of a body written to the signature `sig`.
fn values(bytes: &[u8], big: bool, sig: &str) -> io::Result<Vec<Value>> {
    let mut reader = Reader { bytes, at: 0, big };
    let (sig, mut at, mut out) = (sig.as_bytes(), 0, Vec::new());
    while at < sig.len() {
        out.push(reader.value(sig, &mut at, 0)?);
    }
    if reader.at != bytes.len() {
        return bad("more in the body than its signature says");
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Call = 1,
    Return = 2,
    Error = 3,
    Signal = 4,
}

pub const NO_REPLY: u8 = 0x1;

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub kind: Kind,
    pub flags: u8,
    pub serial: u32,
    pub path: Option<String>,
    pub interface: Option<String>,
    pub member: Option<String>,
    pub error: Option<String>,
    pub reply_to: Option<u32>,
    pub destination: Option<String>,
    pub sender: Option<String>,
    pub body: Vec<Value>,
}

impl Message {
    fn new(kind: Kind) -> Message {
        Message {
            kind,
            flags: 0,
            serial: 0,
            path: None,
            interface: None,
            member: None,
            error: None,
            reply_to: None,
            destination: None,
            sender: None,
            body: Vec::new(),
        }
    }

    pub fn call(destination: &str, path: &str, interface: &str, member: &str, body: Vec<Value>) -> Message {
        Message {
            destination: Some(destination.into()),
            path: Some(path.into()),
            interface: Some(interface.into()),
            member: Some(member.into()),
            body,
            ..Message::new(Kind::Call)
        }
    }

    pub fn signal(path: &str, interface: &str, member: &str, body: Vec<Value>) -> Message {
        Message { path: Some(path.into()), interface: Some(interface.into()), member: Some(member.into()), body, ..Message::new(Kind::Signal) }
    }

    fn answer(to: &Message, kind: Kind, error: Option<&str>, body: Vec<Value>) -> Message {
        Message { reply_to: Some(to.serial), destination: to.sender.clone(), error: error.map(String::from), flags: NO_REPLY, body, ..Message::new(kind) }
    }

    pub fn signature(&self) -> String {
        self.body.iter().map(Value::signature).collect()
    }

    pub fn is(&self, interface: &str, member: &str) -> bool {
        self.interface.as_deref() == Some(interface) && self.member.as_deref() == Some(member)
    }

    /// The `i`-th value of the body as text.
    pub fn text(&self, i: usize) -> Option<&str> {
        self.body.get(i)?.as_str()
    }

    pub fn wants_reply(&self) -> bool {
        self.kind == Kind::Call && self.flags & NO_REPLY == 0
    }

    pub fn encode(&self, serial: u32) -> Vec<u8> {
        let mut body = Writer::default();
        self.body.iter().for_each(|v| body.put(v));
        let mut fields = Vec::new();
        let mut field = |code: u8, v: Value| fields.push(Value::Struct(vec![Value::Byte(code), Value::variant(v)]));
        let texts = [(1, &self.path), (2, &self.interface), (3, &self.member), (4, &self.error), (6, &self.destination), (7, &self.sender)];
        for (code, text) in texts {
            if let Some(text) = text {
                field(code, if code == 1 { Value::Path(text.clone()) } else { Value::Str(text.clone()) });
            }
        }
        if let Some(to) = self.reply_to {
            field(5, Value::U32(to));
        }
        if !self.body.is_empty() {
            field(8, Value::Sig(self.signature()));
        }
        let mut head = Writer { bytes: vec![b'l', self.kind as u8, self.flags, 1] };
        head.raw((body.bytes.len() as u32).to_le_bytes());
        head.raw(serial.to_le_bytes());
        head.put(&Value::Array("(yv)".into(), fields));
        head.align(8);
        head.bytes.extend_from_slice(&body.bytes);
        head.bytes
    }

    /// How long the message at the start of `bytes` is, once enough of it is there to say.
    fn length(bytes: &[u8]) -> io::Result<Option<usize>> {
        if bytes.len() < 16 {
            return Ok(None);
        }
        let big = match bytes[0] {
            b'l' => false,
            b'B' => true,
            _ => return bad("unknown byte order"),
        };
        let number = |at: usize| {
            let four = [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]];
            if big { u32::from_be_bytes(four) } else { u32::from_le_bytes(four) }
        };
        let (body, fields) = (number(4) as usize, number(12) as usize);
        if body > BIGGEST || fields > BIGGEST {
            return bad("a message too big");
        }
        let whole = (16 + fields).next_multiple_of(8) + body;
        Ok((bytes.len() >= whole).then_some(whole))
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Message> {
        if bytes.len() < 16 {
            return bad("cut short");
        }
        let big = bytes[0] == b'B';
        let mut head = Reader { bytes, at: 3, big };
        if head.u8()? != 1 {
            return bad("a protocol version other than 1");
        }
        let body_length = head.u32()? as usize;
        let serial = head.u32()?;
        let kind = match bytes[1] {
            1 => Kind::Call,
            2 => Kind::Return,
            3 => Kind::Error,
            4 => Kind::Signal,
            _ => return bad("an unknown kind of message"),
        };
        let fields = head.value(b"a(yv)", &mut 0, 0)?;
        head.align(8)?;
        let mut m = Message { serial, flags: bytes[2], ..Message::new(kind) };
        let mut signature = String::new();
        if let Value::Array(_, fields) = fields {
            for field in fields {
                let Value::Struct(parts) = field else { continue };
                let (Some(Value::Byte(code)), Some(v)) = (parts.first(), parts.get(1)) else { continue };
                let v = v.inner();
                let text = v.as_str().map(String::from);
                match code {
                    1 => m.path = text,
                    2 => m.interface = text,
                    3 => m.member = text,
                    4 => m.error = text,
                    5 => m.reply_to = if let Value::U32(n) = v { Some(*n) } else { None },
                    6 => m.destination = text,
                    7 => m.sender = text,
                    8 => signature = text.unwrap_or_default(),
                    9 => return bad("file descriptors, which were never asked for"),
                    _ => {}
                }
            }
        }
        let Some(body) = bytes.get(head.at..head.at + body_length) else { return bad("cut short") };
        m.body = values(body, big, &signature)?;
        Ok(m)
    }
}

/// Where the session bus is: the address it gave, or the usual place.
fn session_address() -> String {
    match std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        Ok(a) if !a.is_empty() => a,
        // SAFETY: getuid can't fail.
        _ => format!("unix:path={}/bus", std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| format!("/run/user/{}", unsafe { libc::getuid() }))),
    }
}

/// The sockets an address names, in order: whether each is an abstract name, and its path or name.
fn sockets(address: &str) -> Vec<(bool, Vec<u8>)> {
    let unescape = |v: &str| {
        let (mut out, b) = (Vec::new(), v.as_bytes());
        let mut i = 0;
        while i < b.len() {
            let escaped = (b[i] == b'%').then(|| u8::from_str_radix(std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?, 16).ok()).flatten();
            match escaped {
                Some(byte) => {
                    out.push(byte);
                    i += 3;
                }
                None => {
                    out.push(b[i]);
                    i += 1;
                }
            }
        }
        out
    };
    address
        .split(';')
        .filter_map(|one| {
            let rest = one.trim().strip_prefix("unix:")?;
            rest.split(',').find_map(|pair| match pair.split_once('=')? {
                ("path", v) => Some((false, unescape(v))),
                ("abstract", v) => Some((true, unescape(v))),
                _ => None,
            })
        })
        .collect()
}

async fn open(address: &str) -> io::Result<UnixStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, format!("no socket in the D-Bus address {address:?}"));
    for (abstract_name, name) in sockets(address) {
        let opened = if abstract_name {
            use std::os::linux::net::SocketAddrExt;
            // A local socket connects at once, so this doesn't hold the thread up.
            std::os::unix::net::SocketAddr::from_abstract_name(&name)
                .and_then(|a| std::os::unix::net::UnixStream::connect_addr(&a))
                .and_then(|s| s.set_nonblocking(true).map(|_| s))
                .and_then(UnixStream::from_std)
        } else {
            use std::os::unix::ffi::OsStrExt;
            UnixStream::connect(std::ffi::OsStr::from_bytes(&name)).await
        };
        match opened {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Signs in as this user, by the user id the bus sees on the socket. Answers what was read past the answer.
async fn sign_in(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    // SAFETY: getuid can't fail.
    let uid = unsafe { libc::getuid() }.to_string();
    let hex: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
    stream.write_all(format!("\0AUTH EXTERNAL {hex}\r\n").as_bytes()).await?;
    let mut held = Vec::new();
    let line = loop {
        if let Some(end) = held.windows(2).position(|w| w == b"\r\n") {
            let line = String::from_utf8_lossy(&held[..end]).into_owned();
            held.drain(..end + 2);
            break line;
        }
        if held.len() > 4096 || stream.read_buf(&mut held).await? == 0 {
            return Err(io::Error::new(io::ErrorKind::ConnectionRefused, "D-Bus closed while signing in"));
        }
    };
    if !line.starts_with("OK ") {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("D-Bus refused the sign-in: {line}")));
    }
    stream.write_all(b"BEGIN\r\n").await?;
    Ok(held)
}

type Wants = Box<dyn Fn(&Message) -> bool + Send>;

struct Inner {
    out: mpsc::UnboundedSender<Vec<u8>>,
    serial: AtomicU32,
    waiting: Mutex<HashMap<u32, oneshot::Sender<Message>>>,
    listeners: Mutex<Vec<(Wants, mpsc::UnboundedSender<Message>)>>,
    objects: Mutex<HashMap<String, mpsc::UnboundedSender<Message>>>,
    name: std::sync::OnceLock<String>,
    #[cfg_attr(not(test), allow(dead_code))]
    closing: Arc<Notify>,
}

/// One connection to a bus, shared by everything that uses it. It closes when the last copy is dropped.
#[derive(Clone)]
pub struct Bus(Arc<Inner>);

impl Bus {
    /// Connects to the bus at `address`, signs in and says hello.
    pub async fn connect(address: &str) -> io::Result<Bus> {
        let mut stream = open(address).await?;
        let held = sign_in(&mut stream).await?;
        let (out, outgoing) = mpsc::unbounded_channel();
        let closing = Arc::new(Notify::new());
        let inner = Arc::new(Inner {
            out,
            serial: AtomicU32::new(1),
            waiting: Mutex::default(),
            listeners: Mutex::default(),
            objects: Mutex::default(),
            name: std::sync::OnceLock::new(),
            closing: closing.clone(),
        });
        tokio::spawn(drive(stream, held, outgoing, Arc::downgrade(&inner), closing));
        let bus = Bus(inner);
        let hello = bus.call(Message::call(BUS, "/org/freedesktop/DBus", BUS, "Hello", Vec::new())).await?;
        let name = hello.first().and_then(Value::as_str).unwrap_or_default().to_string();
        let _ = bus.0.name.set(name);
        Ok(bus)
    }

    /// The name the bus gave this connection.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn name(&self) -> &str {
        self.0.name.get().map_or("", String::as_str)
    }

    pub fn is_closed(&self) -> bool {
        self.0.out.is_closed()
    }

    /// Closes the connection now, rather than when the last copy goes.
    #[cfg(test)]
    pub fn close(&self) {
        self.0.closing.notify_one();
    }

    /// Sends a message as it is, with the next serial number.
    pub fn send(&self, m: &Message) -> io::Result<()> {
        let serial = self.0.serial.fetch_add(1, SeqCst);
        self.0.out.send(m.encode(serial)).map_err(|_| closed())
    }

    /// Calls a method and waits for its answer: what it returned, or the error it gave as an error.
    pub async fn call(&self, m: Message) -> io::Result<Vec<Value>> {
        let (tell, answer) = oneshot::channel();
        let serial = self.0.serial.fetch_add(1, SeqCst);
        lock(&self.0.waiting).insert(serial, tell);
        // Taken out again whatever happens, given up waiting included.
        struct Forget<'a>(&'a Inner, u32);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                lock(&self.0.waiting).remove(&self.1);
            }
        }
        let _forget = Forget(&self.0, serial);
        self.0.out.send(m.encode(serial)).map_err(|_| closed())?;
        let reply = answer.await.map_err(|_| closed())?;
        if reply.kind == Kind::Error {
            let why = reply.text(0).unwrap_or_default();
            return Err(io::Error::other(format!("{}: {why}", reply.error.as_deref().unwrap_or("error"))));
        }
        Ok(reply.body)
    }

    /// Hears the signals `wants` picks out, once the bus has been asked to pass on those `rule` names.
    /// Signals sent to this connection alone need no rule.
    pub async fn listen(&self, rule: Option<&str>, wants: impl Fn(&Message) -> bool + Send + 'static) -> io::Result<mpsc::UnboundedReceiver<Message>> {
        let (tell, heard) = mpsc::unbounded_channel();
        lock(&self.0.listeners).push((Box::new(wants), tell));
        if let Some(rule) = rule {
            self.call(Message::call(BUS, "/org/freedesktop/DBus", BUS, "AddMatch", vec![Value::str(rule)])).await?;
        }
        Ok(heard)
    }

    /// Hears the method calls made on the object at `path`, which are to be answered with `reply` or `error`.
    pub fn serve(&self, path: &str) -> mpsc::UnboundedReceiver<Message> {
        let (tell, heard) = mpsc::unbounded_channel();
        lock(&self.0.objects).insert(path.into(), tell);
        heard
    }

    pub fn reply(&self, to: &Message, body: Vec<Value>) {
        if to.wants_reply() {
            let _ = self.send(&Message::answer(to, Kind::Return, None, body));
        }
    }

    pub fn error(&self, to: &Message, name: &str, why: &str) {
        if to.wants_reply() {
            let _ = self.send(&Message::answer(to, Kind::Error, Some(name), vec![Value::str(why)]));
        }
    }

    /// Asks for a well-known name with the bus's `flags`, and answers what it said: 1 when it is ours now, 2 when
    /// this connection waits in line for it, 3 when it is taken and the flags said not to wait, 4 when it was ours already.
    pub async fn request_name(&self, name: &str, flags: u32) -> io::Result<u32> {
        let answer = self.call(Message::call(BUS, "/org/freedesktop/DBus", BUS, "RequestName", vec![Value::str(name), Value::U32(flags)])).await?;
        match answer.first() {
            Some(Value::U32(n)) => Ok(*n),
            _ => bad("RequestName answered something else"),
        }
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the D-Bus connection closed")
}

/// Reads and writes the socket until it closes or every copy of the connection is gone.
async fn drive(stream: UnixStream, mut held: Vec<u8>, mut outgoing: mpsc::UnboundedReceiver<Vec<u8>>, inner: Weak<Inner>, closing: Arc<Notify>) {
    let (mut read, mut write) = stream.into_split();
    let ended: io::Result<()> = async {
        loop {
            while let Some(length) = Message::length(&held)? {
                let m = Message::decode(&held[..length]);
                held.drain(..length);
                let Some(inner) = inner.upgrade() else { return Ok(()) };
                hand_out(&inner, m?);
            }
            tokio::select! {
                bytes = outgoing.recv() => match bytes {
                    Some(bytes) => write.write_all(&bytes).await?,
                    None => return Ok(()),
                },
                got = read.read_buf(&mut held) => if got? == 0 { return Ok(()) },
                _ = closing.notified() => return Ok(()),
            }
        }
    }
    .await;
    if let Err(e) = ended {
        log::warn!("D-Bus connection ended: {e}");
    }
    // Closed before anyone is told, so that whatever they do next finds it closed.
    drop((read, write, outgoing));
    if let Some(inner) = inner.upgrade() {
        lock(&inner.waiting).clear();
        lock(&inner.listeners).clear();
        lock(&inner.objects).clear();
    }
}

/// Gives a message to whoever waits for it.
fn hand_out(inner: &Inner, m: Message) {
    match m.kind {
        Kind::Return | Kind::Error => {
            if let Some(tell) = m.reply_to.and_then(|s| lock(&inner.waiting).remove(&s)) {
                let _ = tell.send(m);
            }
        }
        Kind::Signal => lock(&inner.listeners).retain(|(wants, tell)| !wants(&m) || tell.send(m.clone()).is_ok()),
        Kind::Call => answer_call(inner, m),
    }
}

fn answer_call(inner: &Inner, m: Message) {
    let path = m.path.clone().unwrap_or_default();
    let reply = |kind, error: Option<&str>, body| {
        if m.wants_reply() {
            let _ = inner.out.send(Message::answer(&m, kind, error, body).encode(inner.serial.fetch_add(1, SeqCst)));
        }
    };
    if m.interface.as_deref() == Some(PEER) {
        return match m.member.as_deref() {
            Some("Ping") => reply(Kind::Return, None, Vec::new()),
            Some("GetMachineId") => {
                let id = std::fs::read_to_string("/etc/machine-id").or_else(|_| std::fs::read_to_string("/var/lib/dbus/machine-id")).unwrap_or_default();
                reply(Kind::Return, None, vec![Value::str(id.trim())])
            }
            _ => reply(Kind::Error, Some("org.freedesktop.DBus.Error.UnknownMethod"), vec![Value::str("No such method")]),
        };
    }
    let objects = lock(&inner.objects);
    if let Some(tell) = objects.get(&path) {
        let _ = tell.send(m);
        return;
    }
    // Every object's parents can be looked into, to find it.
    let under = if path == "/" { "/".to_string() } else { format!("{path}/") };
    let mut children: Vec<&str> = objects.keys().filter_map(|p| p.strip_prefix(&under)?.split('/').next()).collect();
    children.sort_unstable();
    children.dedup();
    if m.is(INTROSPECTABLE, "Introspect") && !children.is_empty() {
        let nodes: String = children.iter().map(|c| format!(" <node name=\"{c}\"/>\n")).collect();
        return reply(Kind::Return, None, vec![Value::Str(format!("{INTROSPECTION_HEAD}<node>\n{nodes}</node>\n"))]);
    }
    reply(Kind::Error, Some("org.freedesktop.DBus.Error.UnknownObject"), vec![Value::Str(format!("No object at {path}"))]);
}

pub const INTROSPECTION_HEAD: &str =
    "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\"\n \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n";

/// The session bus, connected the first time it is wanted and again after it closed. Everything shares it.
pub async fn session() -> io::Result<Bus> {
    static SESSION: tokio::sync::Mutex<Option<Bus>> = tokio::sync::Mutex::const_new(None);
    let mut kept = SESSION.lock().await;
    if let Some(bus) = kept.as_ref().filter(|b| !b.is_closed()) {
        return Ok(bus.clone());
    }
    let bus = Bus::connect(&session_address()).await?;
    *kept = Some(bus.clone());
    Ok(bus)
}

/// The computer's own bus, where the network and the logins are.
pub async fn system() -> io::Result<Bus> {
    let given = std::env::var("DBUS_SYSTEM_BUS_ADDRESS").ok().filter(|a| !a.is_empty());
    Bus::connect(given.as_deref().unwrap_or("unix:path=/run/dbus/system_bus_socket")).await
}

/// A bus of its own for a test, so that nothing a test does reaches the bus of whoever runs the tests.
#[cfg(test)]
pub mod private {
    pub struct Daemon {
        pub address: String,
        child: std::process::Child,
        dir: std::path::PathBuf,
    }

    impl Daemon {
        /// Nothing where `dbus-daemon` isn't installed.
        pub fn start(name: &str) -> Option<Daemon> {
            use std::io::BufRead;
            let dir = std::env::temp_dir().join(format!("sanguine-bus-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).ok()?;
            let config = dir.join("bus.conf");
            let policy = "<policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy>";
            let text = format!(
                "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig><type>session</type><listen>unix:path={}/socket</listen><auth>EXTERNAL</auth>{policy}</busconfig>\n",
                dir.display()
            );
            std::fs::write(&config, text).ok()?;
            let mut child = std::process::Command::new("dbus-daemon")
                .args(["--nofork", "--print-address", "--config-file"])
                .arg(&config)
                .env_remove("DBUS_SESSION_BUS_ADDRESS")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok()?;
            let mut line = String::new();
            std::io::BufReader::new(child.stdout.take()?).read_line(&mut line).ok()?;
            let address = line.trim().to_string();
            assert!(address.contains(&dir.display().to_string()), "a bus of its own: {address}");
            Some(Daemon { address, child, dir })
        }
    }

    impl Drop for Daemon {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(v: &Value) -> Vec<u8> {
        let mut w = Writer::default();
        w.put(v);
        w.bytes
    }

    fn round_trip(values: Vec<Value>) {
        let mut w = Writer::default();
        values.iter().for_each(|v| w.put(v));
        let sig: String = values.iter().map(Value::signature).collect();
        assert_eq!(super::values(&w.bytes, false, &sig).unwrap(), values, "{sig}");
    }

    #[test]
    fn values_are_written_lined_up_as_the_specification_says() {
        assert_eq!(written(&Value::Str("ab".into())), [2, 0, 0, 0, b'a', b'b', 0]);
        assert_eq!(written(&Value::Sig("a{sv}".into())), [5, b'a', b'{', b's', b'v', b'}', 0]);
        assert_eq!(written(&Value::Bool(true)), [1, 0, 0, 0]);
        // A byte, then a 64-bit number at the next multiple of 8.
        assert_eq!(written(&Value::Struct(vec![Value::Byte(7), Value::I64(-2)])), [7, 0, 0, 0, 0, 0, 0, 0, 0xfe, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        // An array's length leaves out the padding before its first element.
        assert_eq!(written(&Value::Array("x".into(), vec![Value::I64(1)])), [8, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        // Even an empty one is padded to where its first element would be.
        assert_eq!(written(&Value::Array("x".into(), vec![])), [0; 8]);
        assert_eq!(written(&Value::Array("s".into(), vec![])), [0; 4]);
        // A variant: its signature, then its value.
        assert_eq!(written(&Value::variant(Value::U32(1))), [1, b'u', 0, 0, 1, 0, 0, 0]);
        // A dictionary entry starts at a multiple of 8, its value's signature right after its key.
        assert_eq!(
            written(&Value::properties(vec![("a", Value::Bool(false))])),
            [16, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, b'a', 0, 1, b'b', 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(written(&Value::I16(-1)), [0xff, 0xff]);
        assert_eq!(written(&Value::F64(1.0)), 1.0f64.to_le_bytes());
        assert_eq!(Value::properties(vec![]).signature(), "a{sv}");
        assert_eq!(Value::Struct(vec![Value::Byte(1), Value::Array("(yv)".into(), vec![])]).signature(), "(ya(yv))");
    }

    #[test]
    fn every_kind_of_value_comes_back_as_it_was() {
        round_trip(vec![
            Value::Byte(255),
            Value::Bool(false),
            Value::I16(-3),
            Value::U16(65535),
            Value::I32(i32::MIN),
            Value::U32(u32::MAX),
            Value::I64(i64::MIN),
            Value::U64(u64::MAX),
            Value::F64(0.25),
            Value::str("Sigur Rós 🎹"),
            Value::Path("/org/mpris/MediaPlayer2".into()),
            Value::Sig("a{sv}".into()),
        ]);
        let metadata = Value::properties(vec![
            ("xesam:title", Value::str("One")),
            ("xesam:artist", Value::Array("s".into(), vec![Value::str("A"), Value::str("B")])),
            ("mpris:length", Value::I64(320_357_000)),
            ("rate", Value::F64(1.0)),
            ("nested", Value::variant(Value::variant(Value::U32(1)))),
        ]);
        round_trip(vec![
            Value::Byte(1),
            metadata,
            Value::Array("s".into(), vec![]),
            Value::Byte(2),
            Value::Struct(vec![Value::Byte(1), Value::I64(5), Value::Array("(yv)".into(), vec![])]),
        ]);
        round_trip(vec![
            Value::Dict("u".into(), "as".into(), vec![(Value::U32(1), Value::Array("s".into(), vec![Value::str("x")]))]),
            Value::Array("ay".into(), vec![Value::Array("y".into(), vec![Value::Byte(9)])]),
        ]);
        // As read from the other byte order.
        let big = [0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        assert_eq!(super::values(&big, true, "ut").unwrap(), [Value::U32(5), Value::U64(1)]);
    }

    #[test]
    fn broken_values_are_refused_without_harm() {
        for (bytes, sig) in [
            (&[5, 0, 0, 0, b'a', 0][..], "s"),
            (&[1, 0, 0, 0, b'a', 1], "s"),
            (&[2, 0, 0, 0], "b"),
            (&[0xff, 0xff, 0xff, 0xff], "as"),
            (&[4, 0, 0, 0, 1, 0, 0, 0, 2], "ay"),
            (&[1, 0, 0, 0, 0xff, 0], "s"),
            (&[1, b'z', 0], "v"),
            (&[2, b'u', b'u', 0, 0, 0, 0, 0, 0, 0, 0, 0], "v"),
            (&[1, 0, 0, 0], "uu"),
            (&[0; 8], "(u"),
            (&[0, 0, 0, 0], "a{s}"),
            (&[0, 0, 0, 0], "()"),
            (&[1, 2, 3, 4, 5], "u"),
            (&[0xff, 0xff, 0xff, 0xff], "s"),
        ] {
            assert!(super::values(bytes, false, sig).is_err(), "{bytes:?} as {sig}");
        }
        // A variant inside a variant, deeper than allowed.
        let mut deep = Value::U32(1);
        for _ in 0..70 {
            deep = Value::variant(deep);
        }
        assert!(super::values(&written(&deep), false, "v").is_err());
        assert!(skip(&[b'a'; 100], 0, 0).is_err());
    }

    #[test]
    fn messages_come_back_as_they_were_sent() {
        let body = vec![
            Value::str("Sanguine"),
            Value::U32(0),
            Value::str("sanguine"),
            Value::str("One"),
            Value::str("A &amp; B"),
            Value::Array("s".into(), vec![]),
            Value::properties(vec![("transient", Value::Bool(true))]),
            Value::I32(5000),
        ];
        let mut call = Message::call("org.freedesktop.Notifications", "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "Notify", body);
        call.sender = Some(":1.7".into());
        let bytes = call.encode(42);
        assert_eq!(&bytes[..4], [b'l', 1, 0, 1]);
        assert_eq!(Message::length(&bytes).unwrap(), Some(bytes.len()));
        assert_eq!(Message::length(&bytes[..bytes.len() - 1]).unwrap(), None);
        let back = Message::decode(&bytes).unwrap();
        assert_eq!((back.serial, back.signature().as_str()), (42, "susssasa{sv}i"));
        assert_eq!(Message { serial: 0, ..back.clone() }, call);
        let answer = Message::answer(&back, Kind::Error, Some("org.example.Error"), vec![Value::str("no")]);
        let answer = Message::decode(&answer.encode(43)).unwrap();
        assert_eq!(
            (answer.kind, answer.reply_to, answer.destination.as_deref(), answer.error.as_deref(), answer.text(0)),
            (Kind::Error, Some(42), Some(":1.7"), Some("org.example.Error"), Some("no"))
        );
        assert!(!answer.wants_reply() && back.wants_reply());
        // A signal without a body.
        let signal = Message::signal("/a", "org.example", "Ping", vec![]);
        assert_eq!(Message::decode(&signal.encode(1)).unwrap(), Message { serial: 1, ..signal });
        assert!(Message::length(b"X234567890123456").is_err());
        let mut huge = bytes.clone();
        huge[4..8].copy_from_slice(&(1u32 << 30).to_le_bytes());
        assert!(Message::length(&huge).is_err());
        let mut later = bytes.clone();
        later[3] = 2;
        assert!(Message::decode(&later).is_err());
    }

    #[test]
    fn addresses_name_their_sockets() {
        assert_eq!(sockets("unix:path=/run/user/1000/bus"), [(false, b"/run/user/1000/bus".to_vec())]);
        assert_eq!(sockets("unix:abstract=/tmp/dbus-x,guid=abc;unix:path=/a%20b%"), [(true, b"/tmp/dbus-x".to_vec()), (false, b"/a b%".to_vec())]);
        assert!(sockets("tcp:host=localhost,port=1").is_empty());
    }

    #[tokio::test]
    async fn two_connections_call_and_signal_each_other_on_a_bus_of_their_own() {
        let Some(daemon) = private::Daemon::start("calls") else { return eprintln!("no dbus-daemon: skipped") };
        let (a, b) = (Bus::connect(&daemon.address).await.unwrap(), Bus::connect(&daemon.address).await.unwrap());
        assert!(a.name().starts_with(':') && a.name() != b.name());
        let mut calls = a.serve("/org/example");
        let answering = {
            let a = a.clone();
            tokio::spawn(async move {
                while let Some(call) = calls.recv().await {
                    match (call.member.as_deref(), call.body.first()) {
                        (Some("Twice"), Some(Value::I64(n))) => a.reply(&call, vec![Value::I64(n * 2)]),
                        _ => a.error(&call, "org.example.Unknown", "what?"),
                    }
                }
            })
        };
        let twice = |n| Message::call(a.name(), "/org/example", "org.example", "Twice", vec![Value::I64(n)]);
        assert_eq!(b.call(twice(21)).await.unwrap(), [Value::I64(42)]);
        let refused = b.call(Message::call(a.name(), "/org/example", "org.example", "Other", vec![])).await.unwrap_err();
        assert!(refused.to_string().contains("org.example.Unknown: what?"), "{refused}");
        let nobody = b.call(Message::call(a.name(), "/nowhere", "org.example", "Twice", vec![])).await.unwrap_err();
        assert!(nobody.to_string().contains("UnknownObject"), "{nobody}");
        // The parents of an object can be looked into, and the connection answers pings.
        let tree = b.call(Message::call(a.name(), "/", INTROSPECTABLE, "Introspect", vec![])).await.unwrap();
        assert!(tree[0].as_str().unwrap().contains("<node name=\"org\"/>"));
        assert!(b.call(Message::call(a.name(), "/", PEER, "Ping", vec![])).await.unwrap().is_empty());
        // Signals reach those who asked for them, and nobody else.
        let mut heard = b.listen(Some("type='signal',interface='org.example',member='News'"), |m| m.is("org.example", "News")).await.unwrap();
        let mut not = b.listen(None, |m| m.is("org.example", "Other")).await.unwrap();
        a.send(&Message::signal("/org/example", "org.example", "News", vec![Value::str("hi")])).unwrap();
        let news = heard.recv().await.unwrap();
        assert_eq!((news.text(0), news.sender.as_deref()), (Some("hi"), Some(a.name())));
        assert!(not.try_recv().is_err());
        // A name is asked for and found, and closing lets it go.
        assert_eq!(a.request_name("org.example.Sanguine", 4).await.unwrap(), 1);
        assert_eq!(b.request_name("org.example.Sanguine", 4).await.unwrap(), 3);
        a.close();
        answering.await.unwrap();
        assert!(a.is_closed() && a.call(twice(1)).await.is_err());
        let gone = tokio::time::timeout(std::time::Duration::from_secs(5), b.call(twice(1))).await;
        assert!(gone.is_err() || gone.unwrap().is_err());
        // The bus may take a moment to see the other end go.
        let mut took = 0;
        for _ in 0..100 {
            took = b.request_name("org.example.Sanguine", 4).await.unwrap();
            if took == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(took, 1);
    }
}
