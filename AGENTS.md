# For anyone, or any agent, changing this project

- `app/` is a Blood package. Run `blood guide` for syntax and laws, `blood guide std` for the standard
  library's signatures, and `blood guide list` for all topics.
- After any change run `scripts/test`. It runs `scripts/lint` first, then the window's tests, the engine's, the
  graphics-driver chooser's, and the checks of letters in every script and of scrolling to the pixel.
- While working, run less than that: `scripts/dev check` after each change, then only the tests it
  touches, by file (`scripts/dev test app/tests/menu_tests.blood`) or by words in their names
  (`scripts/dev test app -k "the hand"`). `scripts/dev test app --skip-tag slow` runs all but the four
  that press everywhere in the window, which take nine tenths of the time. The engine's tests are
  `cargo test` in `engine/`; `--release` is for what is shipped and takes many times as long to build.
  `scripts/test window` and `scripts/test engine` run one part's tests, without the linting. Run `scripts/test` before a commit.
- `scripts/lint` checks how everything is written: `blood check`, `blood lint`, Clippy, `cargo fmt`, `shellcheck`
  where it is installed, and spaces and indentation. `scripts/lint --fix` repairs what it can. A lint warning is an error, advice is
  not. GitHub runs the same on every pull request (`.github/workflows/checks.yml`), and starts the tests only if it passes.
- `scripts/shots <folder> 1x menu card-` draws only the pictures with one of those parts in their names,
  as a 1x screen shows them, in a second instead of half a minute.
- `scripts/check-devices <Sanguine's folder>` looks at the devices of a real account without changing anything, and says only kinds
  and numbers. With `--move <n>` it moves the music to one and back. With `--queue`, and the music paused
  on another device, it takes one song out of that queue and puts it back. Only the owner runs it.
- `scripts/check-cover <Sanguine's folder>` tries a playlist's cover on a real account: it makes a private playlist for that and takes it
  away again. Only the owner runs it.
- `scripts/check-nearby` searches the real home network for 6 seconds and says only kinds and counts. Only the owner runs it. To try
  the search and the logins, use `scripts/tests/nearby`, which makes a network of its own with stand-ins on it.
- `scripts/build` puts both programs in `build/`; `scripts/package` makes the Linux download.
- While working on the window, run `scripts/live` (`--fake` for made-up songs) instead of building and
  reopening: it swaps each saved change into the open window in about 2 seconds and keeps the music
  going. Keep whatever must last between turns in `Live` (`app/main.blood`).
- Sanguine is meant to run on Linux, macOS and Windows. Keep anything that differs between them in
  `engine/src/platform/` and `app/platform.blood`, never scattered. The only proof for macOS and
  Windows is the GitHub build (`.github/workflows/build.yml`); it is free, as the repository is public,
  but takes 10 minutes, so run it for one part and one system when that is enough.
- On Windows nothing may open a terminal, not even for a moment. Both programs are of the windowed kind, which
  `scripts/tests/windows-programs` checks in that build, and the engine starts others only by `platform::quiet`.
- The same build installs, updates and removes Sanguine on a real Windows with `scripts/tests/windows-installer.ps1`. Never run
  that on a computer where someone uses Sanguine: it replaces the one that is installed.
- A change that people notice gets a line under `## Unreleased` in `CHANGELOG.md`, in the same pull request: what they can do or
  what is better now, in their words, 80 characters at most. The settings, the update button and the releases show it.
  `scripts/tests/changelog` checks the form.
- A release is a tag `v*` on `main`, made only by the owner: `release.yml` builds, waits until they allow the signing, and
  publishes. Its pull request before that sets the version in `engine/Cargo.toml` and `app/package.blood`, turns
  `## Unreleased` into that version with its day, and looks through the known limits in `scripts/release`. "Run workflow" of
  `Release` tries it all without publishing. Every installed Sanguine updates to what is published.
- `vendor/` is someone else's library with a short list of our changes (`vendor/README.md`). Keep that
  list true when you change anything there.
- The sound is Spotify's Soloist, started and signed in by the engine. Playing through librespot or
  the web player was tried and does not work on newer accounts; don't go back to them.

## Trying things without interrupting music that is playing

Every test copy of the window or the engine, however it is started, gets all of these:

- `HOME=$(mktemp -d)`. Both programs find their files through `HOME`; `XDG_*` and `SANGUINE_DATA` are not
  enough. Without it a test reads and writes the real `~/.local/share/sanguine`.
- `SANGUINE_ENGINE=scripts/fake-engine` for the window. When the real engine must run: both
  `SANGUINE_NO_SOUND=1` and `SANGUINE_NO_MEDIA_KEYS=1`, and `dbus-run-session --` in front, which keeps it off
  the desktop's own bus and its media keys.
- Never start a file in `target/*/deps/` picked by date (`ls -t ... | head -1`): the engine itself sits there
  beside its test program. Run tests with `cargo test <name>`, or ask `cargo test --no-run` which file the test
  program is.
- Stop only what you started, by its process id. Never `pkill`, `killall` or `kill $(pgrep ...)` on
  `sanguine`, `sanguine-engine` or `soloist`.

These settings choose what a copy does:

| Setting | Effect |
|---|---|
| `SANGUINE_ENGINE=scripts/fake-engine` | The window runs on a stand-in engine with made-up songs: no account, no network |
| `SANGUINE_NO_SOUND=1` | The real library, but no player is started and no media keys are taken |
| `SANGUINE_NO_MEDIA_KEYS=1` | Leaves the media keys to the copy that has them |
| `SANGUINE_DATA=<folder>` | Keeps the engine's files somewhere else, and the player's inside them |
| `SANGUINE_SOLOIST=<folder>`, `SANGUINE_DEVICE_NAME=<name>` | A second player in its own folder under its own name |
| `SANGUINE_REHEARSE=1` | Sleeping and waking are gone through without starting any sound |
| `SANGUINE_SLEEP_AFTER=<seconds>` | How long nothing may play before the player sleeps (600; 0 is never) |
| `SANGUINE_REMOTE_DEVICE=<id>` | Play requests go to a player that is already running |

A second player signed in to the same account takes the music over when it is told to play, so use
the rehearsal setting beside a copy that is playing. To run the window where nobody sees it:
`env -u WAYLAND_DISPLAY HOME=$(mktemp -d) SANGUINE_ENGINE=scripts/fake-engine dbus-run-session -- gamescope --backend headless -W 1232 -H 814 -- build/sanguine`.
