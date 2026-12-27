//! A WebSocket client for Soloist's control socket, which listens on this computer only, and for Spotify's dealer,
//! which tells of changes: text messages of JSON. Written out here (RFC 6455) rather than taken from a library made
//! for every kind of socket, of which only this much was used.

use std::io;

use base64::Engine as _;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

/// Nothing Soloist or Spotify says comes near this.
const BIGGEST: usize = 16 << 20;
/// What is kept for reading while nothing big comes in.
const HELD: usize = 4096;
const ACCEPT_SALT: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// What the other end said.
#[derive(Debug, PartialEq)]
pub enum Frame {
    Text(String),
    /// Asks for a `pong` with the same bytes.
    Ping(Vec<u8>),
    /// Anything else, which is of no use here: bytes, or a pong.
    Other,
}

/// Opens the socket at `ws://127.0.0.1:<port>/`, and answers the way to hear from it and the way to talk to it.
pub async fn connect(port: u16) -> io::Result<(Heard, Talk)> {
    let stream = TcpStream::connect(("127.0.0.1", port)).await?;
    stream.set_nodelay(true)?;
    let (read, write) = stream.into_split();
    over(Box::new(read), Box::new(write), &format!("127.0.0.1:{port}"), "/").await
}

/// The same over a connection that is open already, to `host` (with its port) and at `path`.
pub async fn over(read: Box<dyn AsyncRead + Send + Unpin>, mut write: Box<dyn AsyncWrite + Send + Unpin>, host: &str, path: &str) -> io::Result<(Heard, Talk)> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(io::Error::other)?;
    let key = base64::engine::general_purpose::STANDARD.encode(nonce);
    let ask = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    );
    write.write_all(ask.as_bytes()).await?;
    write.flush().await?;
    let mut heard = Heard { read, held: Vec::with_capacity(HELD), message: Vec::new(), text: None };
    let head = heard.head().await?;
    upgraded(&head, &key)?;
    Ok((heard, Talk { write }))
}

/// Whether the answer to the opening request is the one RFC 6455 asks for.
fn upgraded(head: &str, key: &str) -> io::Result<()> {
    let refused = |why: &str| Err(io::Error::new(io::ErrorKind::ConnectionRefused, format!("not a WebSocket: {why}")));
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or_default();
    if status.split(' ').nth(1) != Some("101") {
        return refused(status);
    }
    use sha1::Digest as _;
    let want = base64::engine::general_purpose::STANDARD.encode(sha1::Sha1::new().chain_update(key.as_bytes()).chain_update(ACCEPT_SALT).finalize());
    let accept = lines.filter_map(|l| l.split_once(':')).find(|(name, _)| name.trim().eq_ignore_ascii_case("sec-websocket-accept"));
    match accept {
        Some((_, value)) if value.trim() == want => Ok(()),
        _ => refused("wrong Sec-WebSocket-Accept"),
    }
}

/// The half of the socket things are heard from.
pub struct Heard {
    read: Box<dyn AsyncRead + Send + Unpin>,
    /// Bytes read and not yet made sense of.
    held: Vec<u8>,
    /// A message coming in several frames, and whether it is text.
    message: Vec<u8>,
    text: Option<bool>,
}

impl Heard {
    /// The opening answer's head. What follows it stays held, for the frames.
    async fn head(&mut self) -> io::Result<String> {
        loop {
            if let Some(end) = self.held.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&self.held[..end]).into_owned();
                self.held.drain(..end + 4);
                return Ok(head);
            }
            if self.held.len() > 16 << 10 || self.read.read_buf(&mut self.held).await? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
    }

    /// The next message, or nothing once the socket is closed. Nothing is lost when this is given up waiting
    /// partway, as in a `select!`: what was read is kept for the next call.
    pub async fn next(&mut self) -> Option<io::Result<Frame>> {
        loop {
            match self.take() {
                Ok(Some(Taken::Frame(frame))) => return Some(Ok(frame)),
                Ok(Some(Taken::Closed)) => return None,
                Ok(Some(Taken::Part)) => continue,
                Ok(None) => {}
                Err(e) => return Some(Err(e)),
            }
            match self.read.read_buf(&mut self.held).await {
                Ok(0) => return None,
                Ok(_) => {}
                Err(e) => return Some(Err(e)),
            }
        }
    }

    /// Makes sense of one whole frame from what is held, if one is there.
    fn take(&mut self) -> io::Result<Option<Taken>> {
        let bad = |why: &str| Err(io::Error::new(io::ErrorKind::InvalidData, why.to_string()));
        let held = &self.held;
        if held.len() < 2 {
            return Ok(None);
        }
        let (last, code, masked) = (held[0] & 0x80 != 0, held[0] & 0x0f, held[1] & 0x80 != 0);
        let (length, mut at) = match held[1] & 0x7f {
            126 if held.len() >= 4 => (u64::from(u16::from_be_bytes([held[2], held[3]])), 4),
            127 if held.len() >= 10 => (u64::from_be_bytes(held[2..10].try_into().unwrap_or_default()), 10),
            126 | 127 => return Ok(None),
            n => (u64::from(n), 2),
        };
        if length > BIGGEST as u64 {
            return bad("frame too big");
        }
        let mask = if masked {
            let Some(key) = held.get(at..at + 4) else { return Ok(None) };
            at += 4;
            Some([key[0], key[1], key[2], key[3]])
        } else {
            None
        };
        let end = at + length as usize;
        if held.len() < end {
            return Ok(None);
        }
        let mut body: Vec<u8> = held[at..end].to_vec();
        self.held.drain(..end);
        // A big message leaves room for another behind it, for as long as the socket is open.
        if self.held.capacity() > 4 * HELD && self.held.len() <= HELD {
            self.held.shrink_to(HELD);
        }
        if let Some(key) = mask {
            body.iter_mut().enumerate().for_each(|(i, b)| *b ^= key[i % 4]);
        }
        Ok(Some(match code {
            0x8 => Taken::Closed,
            0x9 => Taken::Frame(Frame::Ping(body)),
            0xa => Taken::Frame(Frame::Other),
            0x0..=0x2 => {
                match (code, self.text) {
                    (0x0, None) => return bad("a continuation of nothing"),
                    (0x1 | 0x2, Some(_)) => return bad("a new message inside another"),
                    (0x0, Some(_)) => {}
                    _ => self.text = Some(code == 0x1),
                }
                if self.message.len() + body.len() > BIGGEST {
                    return bad("message too big");
                }
                self.message.extend_from_slice(&body);
                if !last {
                    return Ok(Some(Taken::Part));
                }
                let whole = std::mem::take(&mut self.message);
                match self.text.take() {
                    Some(true) => {
                        Taken::Frame(Frame::Text(String::from_utf8(whole).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "text that isn't UTF-8"))?))
                    }
                    _ => Taken::Frame(Frame::Other),
                }
            }
            _ => return bad("unknown frame"),
        }))
    }
}

enum Taken {
    Frame(Frame),
    /// Part of a message in several frames.
    Part,
    Closed,
}

/// The half of the socket things are said on.
pub struct Talk {
    write: Box<dyn AsyncWrite + Send + Unpin>,
}

impl Talk {
    pub async fn text(&mut self, text: &str) -> io::Result<()> {
        self.send(0x1, text.as_bytes()).await
    }

    pub async fn pong(&mut self, body: &[u8]) -> io::Result<()> {
        self.send(0xa, body).await
    }

    /// Asks the other end to answer, which it does with a pong.
    pub async fn ping(&mut self) -> io::Result<()> {
        self.send(0x9, &[]).await
    }

    /// Says that this end is done. The other answers in kind and closes the connection.
    pub async fn close(&mut self) -> io::Result<()> {
        self.send(0x8, &[]).await
    }

    /// One whole frame, masked as a client's must be.
    async fn send(&mut self, code: u8, body: &[u8]) -> io::Result<()> {
        let mut key = [0u8; 4];
        getrandom::fill(&mut key).map_err(io::Error::other)?;
        self.write.write_all(&frame(code, body, key)).await?;
        // Over TLS what is written may wait to be sent.
        self.write.flush().await
    }
}

fn frame(code: u8, body: &[u8], key: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 14);
    out.push(0x80 | code);
    match body.len() {
        n @ 0..=125 => out.push(0x80 | n as u8),
        n @ 126..=0xffff => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(&key);
    out.extend(body.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// A frame as a server writes it, masked or not, as the last of its message or not.
    fn server(code: u8, last: bool, body: &[u8], mask: Option<[u8; 4]>) -> Vec<u8> {
        let mut out = vec![if last { 0x80 } else { 0 } | code];
        let flag = if mask.is_some() { 0x80 } else { 0 };
        match body.len() {
            n @ 0..=125 => out.push(flag | n as u8),
            n @ 126..=0xffff => {
                out.push(flag | 126);
                out.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                out.push(flag | 127);
                out.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        match mask {
            Some(key) => {
                out.extend_from_slice(&key);
                out.extend(body.iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
            }
            None => out.extend_from_slice(body),
        }
        out
    }

    /// Reads one frame a client sent: its code and unmasked body. Clients must mask.
    async fn client_frame(stream: &mut (impl AsyncRead + Unpin)) -> (u8, Vec<u8>) {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).await.unwrap();
        assert!(head[0] & 0x80 != 0 && head[1] & 0x80 != 0, "whole and masked");
        let length = match head[1] & 0x7f {
            126 => usize::from(stream.read_u16().await.unwrap()),
            127 => stream.read_u64().await.unwrap() as usize,
            n => usize::from(n),
        };
        let mut key = [0u8; 4];
        stream.read_exact(&mut key).await.unwrap();
        let mut body = vec![0u8; length];
        stream.read_exact(&mut body).await.unwrap();
        body.iter_mut().enumerate().for_each(|(i, b)| *b ^= key[i % 4]);
        (head[0] & 0x0f, body)
    }

    /// A server that answers the opening request as RFC 6455 says, then hands its end to `then`. `extra` is sent
    /// in the same write as the answer.
    async fn serve<F: Future<Output = ()> + Send + 'static>(extra: Vec<u8>, then: impl FnOnce(TcpStream) -> F + Send + 'static) -> u16 {
        let door = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = door.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = door.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            let head = String::from_utf8(head).unwrap();
            assert!(
                head.starts_with("GET / HTTP/1.1\r\n") && head.contains("\r\nUpgrade: websocket\r\n") && head.contains("\r\nSec-WebSocket-Version: 13\r\n"),
                "{head}"
            );
            assert!(head.contains(&format!("\r\nHost: 127.0.0.1:{port}\r\n")));
            let key = head.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap();
            use sha1::Digest as _;
            let accept = base64::engine::general_purpose::STANDARD.encode(sha1::Sha1::new().chain_update(key).chain_update(ACCEPT_SALT).finalize());
            let mut answer =
                format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nsec-websocket-accept: {accept}\r\n\r\n").into_bytes();
            answer.extend(extra);
            stream.write_all(&answer).await.unwrap();
            then(stream).await
        });
        port
    }

    #[tokio::test]
    async fn every_size_and_shape_of_message_is_heard_whole() {
        let long = "é".repeat(150);
        let longer = "x".repeat(70_000);
        let (l, xl) = (long.clone(), longer.clone());
        let port = serve(server(1, true, br#"{"type":"auth_state"}"#, None), move |mut s| async move {
            let mut out = Vec::new();
            out.extend(server(1, true, l.as_bytes(), None));
            out.extend(server(1, true, xl.as_bytes(), None));
            // In three frames, with a ping between them.
            out.extend(server(1, false, b"one ", None));
            out.extend(server(9, true, b"are you there", None));
            out.extend(server(0, false, b"two ", Some([1, 2, 3, 4])));
            out.extend(server(0, true, "thrée".as_bytes(), None));
            out.extend(server(2, true, &[0, 1, 2], None));
            out.extend(server(10, true, b"", None));
            out.extend(server(1, true, b"masked", Some([9, 8, 7, 6])));
            out.extend(server(1, true, b"", None));
            // A byte at a time, as a slow socket might.
            for b in out {
                s.write_all(&[b]).await.unwrap();
            }
            s.write_all(&server(8, true, &[3, 232], None)).await.unwrap();
            let _ = s.read_u8().await;
        })
        .await;
        let (mut heard, _talk) = connect(port).await.unwrap();
        let mut next = async || heard.next().await.unwrap().unwrap();
        assert_eq!(next().await, Frame::Text(r#"{"type":"auth_state"}"#.into()));
        assert_eq!(next().await, Frame::Text(long));
        assert_eq!(next().await, Frame::Text(longer));
        assert_eq!(next().await, Frame::Ping(b"are you there".to_vec()));
        assert_eq!(next().await, Frame::Text("one two thrée".into()));
        assert_eq!(next().await, Frame::Other);
        assert_eq!(next().await, Frame::Other);
        assert_eq!(next().await, Frame::Text("masked".into()));
        assert_eq!(next().await, Frame::Text(String::new()));
        assert!(heard.next().await.is_none(), "closed");
    }

    #[tokio::test]
    async fn what_is_said_arrives_masked_and_whole_and_pings_are_answered() {
        let (told, mut hear) = tokio::sync::mpsc::unbounded_channel();
        let port = serve(Vec::new(), move |mut s| async move {
            for _ in 0..4 {
                told.send(client_frame(&mut s).await).unwrap();
            }
        })
        .await;
        let (_heard, mut talk) = connect(port).await.unwrap();
        let (mid, big) = ("m".repeat(300), "b".repeat(70_000));
        talk.text(r#"{"type":"command","command":"play"}"#).await.unwrap();
        talk.text(&mid).await.unwrap();
        talk.text(&big).await.unwrap();
        talk.pong(b"are you there").await.unwrap();
        assert_eq!(hear.recv().await.unwrap(), (1, br#"{"type":"command","command":"play"}"#.to_vec()));
        assert_eq!(hear.recv().await.unwrap(), (1, mid.into_bytes()));
        assert_eq!(hear.recv().await.unwrap(), (1, big.into_bytes()));
        assert_eq!(hear.recv().await.unwrap(), (10, b"are you there".to_vec()));
    }

    #[tokio::test]
    async fn a_wait_given_up_partway_loses_nothing() {
        let port = serve(Vec::new(), |mut s| async move {
            let frame = server(1, true, "x".repeat(1000).as_bytes(), None);
            s.write_all(&frame[..500]).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            s.write_all(&frame[500..]).await.unwrap();
            // The end of the socket without a closing frame.
        })
        .await;
        let (mut heard, _talk) = connect(port).await.unwrap();
        tokio::select! {
            _ = heard.next() => panic!("only half was sent"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
        }
        assert_eq!(heard.next().await.unwrap().unwrap(), Frame::Text("x".repeat(1000)));
        assert!(heard.next().await.is_none());
    }

    #[tokio::test]
    async fn what_isnt_a_websocket_is_refused() {
        assert!(upgraded("HTTP/1.1 200 OK\r\nContent-Length: 0", "k").is_err());
        assert!(upgraded("HTTP/1.1 101 Switching Protocols\r\nSec-WebSocket-Accept: wrong", "dGhlIHNhbXBsZSBub25jZQ==").is_err());
        // RFC 6455's own example.
        assert!(upgraded("HTTP/1.1 101 Switching Protocols\r\nSEC-WEBSOCKET-ACCEPT:  s3pPLMBiTxaQ9kYGzzhZRbK+xOo=", "dGhlIHNhbXBsZSBub25jZQ==").is_ok());
        let port = serve(server(0, true, b"stray", None), |s| async move {
            let _ = s;
        })
        .await;
        let (mut heard, _talk) = connect(port).await.unwrap();
        assert_eq!(heard.next().await.unwrap().unwrap_err().kind(), io::ErrorKind::InvalidData);
        let mut too_big = vec![0x81, 127];
        too_big.extend_from_slice(&(1u64 << 40).to_be_bytes());
        let port = serve(too_big, |s| async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            drop(s);
        })
        .await;
        let (mut heard, _talk) = connect(port).await.unwrap();
        assert!(heard.next().await.unwrap().is_err());
        // Bytes that aren't UTF-8 in a text frame.
        let port = serve(server(1, true, &[0xff, 0xfe], None), |s| async move {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            drop(s);
        })
        .await;
        let (mut heard, _talk) = connect(port).await.unwrap();
        assert!(heard.next().await.unwrap().is_err());
        assert_eq!(frame(1, b"hi", [0; 4]), [0x81, 0x82, 0, 0, 0, 0, b'h', b'i']);
    }

    /// Over a connection opened elsewhere, as Spotify's dealer is over TLS: its host and path are asked for, pings and the
    /// end are said, and a big message leaves no big room behind it.
    #[tokio::test]
    async fn a_line_opened_elsewhere_is_spoken_on_the_same() {
        let (ours, mut theirs) = tokio::io::duplex(1 << 20);
        let big = "x".repeat(70_000);
        let said = big.clone();
        let server = tokio::spawn(async move {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(theirs.read_u8().await.unwrap());
            }
            let head = String::from_utf8(head).unwrap();
            assert!(head.starts_with("GET /?access_token=t HTTP/1.1\r\n") && head.contains("\r\nHost: dealer.example:443\r\n"), "{head}");
            let key = head.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap();
            use sha1::Digest as _;
            let accept = base64::engine::general_purpose::STANDARD.encode(sha1::Sha1::new().chain_update(key).chain_update(ACCEPT_SALT).finalize());
            let mut answer = format!("HTTP/1.1 101 Switching Protocols\r\nsec-websocket-accept: {accept}\r\n\r\n").into_bytes();
            answer.extend(server(1, true, said.as_bytes(), None));
            answer.extend(server(1, true, b"small", None));
            theirs.write_all(&answer).await.unwrap();
            [client_frame(&mut theirs).await, client_frame(&mut theirs).await]
        });
        let (read, write) = tokio::io::split(ours);
        let (mut heard, mut talk) = over(Box::new(read), Box::new(write), "dealer.example:443", "/?access_token=t").await.unwrap();
        assert_eq!(heard.next().await.unwrap().unwrap(), Frame::Text(big));
        assert_eq!(heard.next().await.unwrap().unwrap(), Frame::Text("small".into()));
        assert!(heard.held.capacity() <= 4 * HELD, "{}", heard.held.capacity());
        talk.ping().await.unwrap();
        talk.close().await.unwrap();
        assert_eq!(server.await.unwrap(), [(9, Vec::new()), (8, Vec::new())]);
    }
}
