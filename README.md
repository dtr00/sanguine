<p align="center">
  <img src="./packaging/linux/sanguine.svg" width="96" height="96" alt="Sanguine's icon" />
</p>

<h1 align="center">Sanguine</h1>

<p align="center">A small, fast, native Spotify player for your desktop.</p>

<p align="center">
  <a href="#install"><strong>Install</strong></a> ·
  <a href="#build-from-source">Build</a> ·
  <a href="../../issues">Issues</a>
</p>

<p align="center">
  <img src="./.github/readme/sanguine.png" width="100%" alt="Sanguine playing a playlist, with the library on the left and the queue on the right" />
</p>

Sanguine plays your Spotify library in a native window, with no browser inside. The window is written in
[Blood](https://github.com/anomalyco/blood), and a small Rust engine talks to Spotify and runs the sound.

> [!IMPORTANT]
> Sanguine needs Spotify Premium. It is a personal project, not affiliated with or endorsed by Spotify, and it
> reaches Spotify in ways Spotify doesn't document or support. Use it at your own risk.

## Install

Get the file for your system from the [latest release](../../releases).

| System | File | Then |
|---|---|---|
| Linux, 64-bit | `sanguine-linux-x64.tar.gz` | Unpack it, run `./install` in its folder, and open Sanguine from your apps |
| macOS 15 or newer, Apple silicon | `sanguine-macos-arm64.zip` | Unpack it, drag Sanguine into Applications, and open it |
| Windows 10 or 11, 64-bit | `sanguine-windows-x64-setup.exe` | Open it, and Sanguine installs itself for you alone |

Log in with Spotify when Sanguine opens. It then helps you get the free key that Spotify's player needs for sound.

macOS and Windows warn about Sanguine because it isn't signed. To open it anyway:

- **macOS:** System Settings > Privacy & Security > Open Anyway
- **Windows:** More info > Run anyway

Sanguine says when a new version is out, and updates itself with one click.

To take Sanguine off again, run `./install --remove` on Linux, or uninstall it under Apps in the settings of Windows. Your
login stays, unless you tell Windows to delete it, too.

## Make it yours

In Settings > Themes, change the main colors, or point at any part of the window to change it. You can add pictures and words
of your own, write CSS, and share the result as one file. The [guide](./themes/README.md) lists every part, and has three
themes to start from.

## Your files

Your login, settings and saved library stay on your computer:

| System | Folder |
|---|---|
| Linux | `~/.local/share/sanguine` |
| macOS | `~/Library/Application Support/Sanguine` |
| Windows | `%LOCALAPPDATA%\Sanguine` |

## Build from source

You need Blood 0.0.23, Rust, Clang 19 or newer with LLD, and the development packages for Wayland, XCB,
xkbcommon, FreeType, HarfBuzz and Fontconfig.

```sh
scripts/build          # builds the window and the engine into build/
scripts/live --fake    # opens the window with made-up songs, no account needed
scripts/test           # runs every check
scripts/package        # makes the Linux download
```

The scripts run on Linux and macOS, except `scripts/package`, which is for Linux only. GitHub builds the downloads for
all three systems with [`build.yml`](./.github/workflows/build.yml).

### Where things are

| Folder | What is in it |
|---|---|
| [`app/`](./app) | The window, in Blood |
| [`engine/`](./engine) | The engine, in Rust: login, library, covers and sound |
| [`vendor/`](./vendor) | Blood's `ui` library, with [our changes](./vendor/README.md) |
| [`packaging/`](./packaging) | What each system's download is made from |
| [`scripts/`](./scripts) | Building, testing, packaging and a stand-in engine |

The window starts the engine, and the two talk in lines of JSON ([`protocol.rs`](./engine/src/protocol.rs)).
[AGENTS.md](./AGENTS.md) explains how to work on the code without interrupting your music.

## License

Sanguine is under the [MIT License](./LICENSE). It includes work by others under their own licenses:

- Blood's `ui` library ([MIT](./vendor/LICENSE-blood))
- The [Inter](https://rsms.me/inter/) typeface ([SIL Open Font License](./packaging/fonts/LICENSE-inter.txt))
- [Lucide](https://lucide.dev) icons ([ISC](./packaging/LICENSE-lucide.txt))

Spotify is a trademark of Spotify AB.
