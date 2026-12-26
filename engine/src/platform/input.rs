//! The window's requests, read from stdin.
//!
//! tokio reads stdin on a thread of its own, which keeps a stack and an allocator pool. On Unix stdin is a pipe
//! from the window, which can be waited on like a socket, so the engine's one thread reads it. Nobody else shares
//! this pipe: every program the engine starts gets its own stdin or none.

use tokio::io::AsyncRead;

/// Stdin, read without a thread of its own where that can be done.
pub fn stdin() -> Box<dyn AsyncRead + Unpin> {
    #[cfg(unix)]
    if let Some(pipe) = unix::Pipe::open(0) {
        return Box::new(pipe);
    }
    Box::new(tokio::io::stdin())
}

#[cfg(unix)]
mod unix {
    use std::io;
    use std::os::fd::{AsRawFd, RawFd};
    use std::pin::Pin;
    use std::task::{Context, Poll, ready};

    use tokio::io::unix::AsyncFd;
    use tokio::io::{AsyncRead, Interest, ReadBuf};

    struct Fd(RawFd);

    impl AsRawFd for Fd {
        fn as_raw_fd(&self) -> RawFd {
            self.0
        }
    }

    /// A pipe or socket read as the runtime finds it ready. It is never closed here.
    pub struct Pipe(AsyncFd<Fd>);

    impl Pipe {
        /// Nothing for a terminal, which would be left non-blocking for the shell after this program, or for
        /// what can't be waited on: a file, or `/dev/null`.
        pub fn open(fd: RawFd) -> Option<Pipe> {
            // SAFETY: plain calls on a file descriptor number, which fail harmlessly when it isn't open. The
            // descriptor is never closed while it is read here: stdin stays open for as long as the program runs.
            unsafe {
                if libc::isatty(fd) == 1 {
                    return None;
                }
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                    return None;
                }
                match AsyncFd::register_with_interest(Fd(fd), Interest::READABLE) {
                    Ok(ready) => Some(Pipe(ready)),
                    Err(_) => {
                        libc::fcntl(fd, libc::F_SETFL, flags);
                        None
                    }
                }
            }
        }
    }

    impl AsyncRead for Pipe {
        fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
            loop {
                let mut guard = ready!(self.0.poll_read_ready(cx))?;
                let room = buf.initialize_unfilled();
                let read = guard.try_io(|fd| {
                    // SAFETY: `room` is valid for writing `room.len()` bytes.
                    let n = unsafe { libc::read(fd.as_raw_fd(), room.as_mut_ptr().cast(), room.len()) };
                    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
                });
                match read {
                    Ok(Ok(n)) => {
                        buf.advance(n);
                        return Poll::Ready(Ok(()));
                    }
                    Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
                    Ok(Err(e)) => return Poll::Ready(Err(e)),
                    // Not ready after all: the readiness was cleared, so wait again.
                    Err(_) => {}
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::Write;
        use std::os::fd::{FromRawFd, OwnedFd};
        use tokio::io::{AsyncBufReadExt, BufReader};

        fn pipe() -> (OwnedFd, std::fs::File) {
            let mut ends = [0; 2];
            assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0);
            // SAFETY: both were just opened, and each is owned once.
            unsafe { (OwnedFd::from_raw_fd(ends[0]), std::fs::File::from_raw_fd(ends[1])) }
        }

        #[tokio::test(flavor = "current_thread")]
        async fn lines_come_whole_however_they_are_written_and_the_end_is_heard() {
            let (read, mut write) = pipe();
            let mut lines = BufReader::new(Pipe::open(read.as_raw_fd()).unwrap()).lines();
            // Several in one write, and one in pieces with a wait between.
            write.write_all(b"{\"do\":\"home\"}\n{\"do\":\"connect\"}\n{\"do\":").unwrap();
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some(r#"{"do":"home"}"#));
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some(r#"{"do":"connect"}"#));
            // On a thread of its own: a long line fills the pipe, and the write waits for it to be read.
            let late = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(50));
                write.write_all(b"\"sign_out\"}\n").unwrap();
                let big = format!("{}\n", "x".repeat(200_000));
                write.write_all(big.as_bytes()).unwrap();
                // Dropped here: the window is gone.
            });
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some(r#"{"do":"sign_out"}"#));
            assert_eq!(lines.next_line().await.unwrap().map(|l| l.len()), Some(200_000));
            assert_eq!(lines.next_line().await.unwrap(), None);
            late.join().unwrap();
        }

        #[tokio::test(flavor = "current_thread")]
        async fn a_wait_that_is_given_up_loses_nothing() {
            let (read, mut write) = pipe();
            let mut lines = BufReader::new(Pipe::open(read.as_raw_fd()).unwrap()).lines();
            // As in the engine's own loop, where something else may come first.
            for _ in 0..3 {
                tokio::select! {
                    _ = lines.next_line() => panic!("nothing was written"),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
                }
            }
            write.write_all(b"a\nb").unwrap();
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("a"));
            drop(write);
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("b"));
            assert_eq!(lines.next_line().await.unwrap(), None);
        }

        #[tokio::test(flavor = "current_thread")]
        async fn what_cant_be_waited_on_is_read_the_usual_way() {
            let null = std::fs::File::open("/dev/null").unwrap();
            assert!(Pipe::open(null.as_raw_fd()).is_none());
            let file = std::fs::File::open(env!("CARGO_MANIFEST_DIR")).unwrap();
            assert!(Pipe::open(file.as_raw_fd()).is_none());
        }
    }
}
