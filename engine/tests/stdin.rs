//! The engine program itself, signed out, reading the window's requests and ending when the window is gone.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn requests_written_together_are_all_answered_and_the_end_of_stdin_ends_it() {
    let dir = std::env::temp_dir().join(format!("sanguine-stdin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut engine = Command::new(env!("CARGO_BIN_EXE_sanguine-engine"))
        .env("HOME", &dir)
        .env("SANGUINE_DATA", dir.join("data"))
        .env("SANGUINE_NO_SOUND", "1")
        .env("SANGUINE_NO_MEDIA_KEYS", "1")
        // Never the session bus of whoever runs the tests.
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", dir.join("no-bus").display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(engine.stdout.take().unwrap()).lines();
    let mut until = |what: &str| loop {
        let line = said.next().expect("the engine ended early").unwrap();
        if line.contains(what) {
            return line;
        }
    };
    until(r#""state":"out""#);
    let mut stdin = engine.stdin.take().unwrap();
    // Two in one write, and a third in two pieces.
    stdin.write_all(b"{\"do\":\"home\"}\n{\"do\":\"home\"}\n{\"do\":").unwrap();
    stdin.flush().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    stdin.write_all(b"\"home\"}\n").unwrap();
    // The first look at the computer is said at the start, then once for each.
    for _ in 0..4 {
        until(r#""t":"computer""#);
    }
    #[cfg(target_os = "linux")]
    {
        let threads = || -> Vec<String> {
            let tasks = std::fs::read_dir(format!("/proc/{}/task", engine.id())).unwrap();
            tasks.map(|t| std::fs::read_to_string(t.unwrap().path().join("comm")).unwrap_or_default().trim().to_string()).collect()
        };
        // tokio's pool for blocking work lets a thread go after 10 s without any.
        let began = Instant::now();
        while threads().len() > 1 {
            assert!(began.elapsed() < Duration::from_secs(15), "the engine runs on one thread: {:?}", threads());
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    drop(stdin);
    let began = Instant::now();
    let ended = loop {
        if let Some(status) = engine.try_wait().unwrap() {
            break status;
        }
        assert!(began.elapsed() < Duration::from_secs(5), "the engine didn't end with its stdin");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(ended.success());
    let _ = std::fs::remove_dir_all(&dir);
}
