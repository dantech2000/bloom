<p align="center">
  <img src="assets/icon/bloom.png" width="128" height="128" alt="The Bloom icon">
</p>

<h1 align="center">Bloom</h1>

<p align="center">
  <a href="https://github.com/dantech2000/bloom/actions/workflows/ci.yml"><img src="https://github.com/dantech2000/bloom/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/dantech2000/bloom/releases/latest"><img src="https://img.shields.io/github/v/release/dantech2000/bloom?label=release" alt="Latest release"></a>
</p>

A native [Jellyfin](https://jellyfin.org) client for macOS, written in Rust. The
interface is drawn with [GPUI](https://www.gpui.rs/) and video plays inside the
window through an embedded [libmpv](https://mpv.io).

The repository also holds a native iOS app (`ios/app`, SwiftUI over the Rust
core, built with `dev/ios-next`). It is for the owner's own devices: it has no
store release, and this README does not cover it.

Bloom started as a fork of [jellyui](https://github.com/iamd3vil/jellyui) by
iamd3vil. The first four commits of this repository are that project's.

## What it does

- **Browse.** Home with Continue Watching, Next Up and recent items, libraries
  with sort and filter, series, seasons and episodes, collections, playlists,
  and a search with a local title index.
- **Play.** Direct play of the original file by default. Resume, chapters,
  preview images on the seek bar, intro and credit skip, audio and subtitle
  choice with a timing offset, playback speed, picture in picture, and frame
  pacing locked to the display.
- **Quality.** A Quality menu with a bitrate limit and server transcoding when
  you ask for it. Nothing lowers the quality unless you turn it on.
- **Watch together.** SyncPlay groups with other Jellyfin clients, with drift
  correction.
- **Play on another device.** Other Jellyfin sessions, Chromecast and AirPlay.
  Other clients can also control Bloom.
- **Offline.** Downloads with resume, and playback of downloaded files without
  the server.
- **Server dashboard** for administrators: users and their access, libraries,
  devices, activity, scheduled tasks, plugins and their settings, logs, API
  keys, and the server settings pages.
- **Your account.** Profile picture, password, Quick Connect, playback,
  subtitle, home and display settings.
- **Jellyfin Enhanced** features when the server has that plugin: quality tags,
  bookmarks, hidden content, requests through Jellyseerr.
- **macOS.** Media keys and the Now Playing tile, no display sleep during
  playback, and a layered app icon that follows the system's icon style.

## Requirements

| Dependency | Notes |
| --- | --- |
| macOS | The Mac app has only been built and run on macOS |
| Rust 1.97.1 | Pinned in `rust-toolchain.toml`; `rustup` installs it on the first build |
| Xcode | For the Metal toolchain, `actool` for the app icon, and clang, swiftc and make for libmpv |
| Python 3, git | `dev/build-mpv` builds libmpv from source into `vendor/mpv`; meson, ninja, cmake and pkgconf go into a venv there |
| ffmpeg (optional) | The playback tests encode short clips with it |
| [just](https://github.com/casey/just) (optional) | Runs the recipes in `justfile` |

## Build and run

```sh
dev/build-mpv           # once: builds libmpv into vendor/mpv (about 5 minutes; the build folder is a cache)
cargo build --release
dev/run                 # starts the app with the debug channel on
```

At the first start, enter the address of your server and sign in, or use Quick
Connect. To get `Bloom.app`, run `dev/bundle`; `dev/install` builds it and
copies it to `/Applications`.

### Updates

A release build updates itself with [Sparkle](https://sparkle-project.org). It
reads a feed from the newest GitHub release, checks the signature of the
download, and asks before it installs.

A release is made by GitHub Actions: a commit `Release x.y.z` on `main`, one
command to start the workflow, and an approval before the update is signed.
[docs/RELEASING.md](docs/RELEASING.md) is the procedure, with the one-time
set-up of the signing key, the dry run and the roll-back. The notes of each
release are in [docs/releases](docs/releases).

A build with no public key, and a build started with `dev/run`, has no updater.

Servers, profiles, access tokens and downloads are in
`~/Library/Application Support/bloom`. Cached images are in
`~/Library/Caches/bloom`.

## Development

| Command | Purpose |
| --- | --- |
| `dev/test` | All tests |
| `dev/smoke` | Opens every page in a test instance and checks the frame cost |
| `dev/pacing-check` | Plays a clip in a muted test instance and fails when a frame is shown late; needs a quiet machine |
| `dev/paint-check` | Checks on a screenshot that a red poster of the mock server is red in the window |
| `dev/run-test` | A second, muted instance for tests, labelled "TEST INSTANCE" |
| `dev/jctl <command>` | Drives an instance through its debug socket (`dev/jctl state`) |
| `dev/shot <file>` | Captures the window of an instance |
| `dev/jctl perf`, `dev/jctl pacing` | Frame cost, and how evenly video frames reach the screen |
| `cargo test --release -p bloom-core` | The tests of the crate with no window alone: a few seconds, no player |
| `dev/vendor-crates check` | Says whether the vendored crates are the published ones with the patches of `vendor/patches`; `diff` and `upgrade` are in [vendor/README.md](vendor/README.md) |

### The server of a test instance

`dev/run-test` and `dev/smoke` take the server from `BLOOM_TEST_SERVER`:

| Value | Server | For |
| --- | --- | --- |
| `live` (default) | The server of your config, read-only | How pages load and paint with a real library |
| `mock` | `dev/mock-jellyfin`: a fixed library on this Mac, no network, no media files, no dashboard | A check with no server at all; needs `python3` |
| `container` | `dev/jellyfin-local`: a Jellyfin in a container, with clips that ffmpeg makes | A test that writes to the server, or plays; needs a container engine that answers `docker` |

`dev/jellyfin-local up`, `down` and `reset` start, stop and remove the
container; its data is in `target/jellyfin-local-<image tag>`.

### Layout

| Path | Purpose |
| --- | --- |
| `src/app.rs` | The root view: session, navigation, player state |
| `src/views/` | Screens: sign-in, shell, home, library, detail, player |
| `src/player/`, `src/pacing.rs`, `src/video_surface.rs` | The libmpv worker, the render thread and display sync |
| `src/stream.rs`, `src/adaptive.rs` | Playback negotiation, quality, transcoding |
| `src/syncplay/` | SyncPlay: the session with the player, and the panel |
| `src/cast/`, `src/chromecast/`, `src/airplay/` | Playing on other devices |
| `src/downloads/` | Offline downloads |
| `src/admin/`, `src/settings/`, `src/metadata/` | Dashboard, user settings, metadata editor |
| `core/` | The crate with no window: REST client (`jellyfin.rs`), the server socket, the config, and the state machines of SyncPlay, Cast and the connection |
| `src/ui/` | Components from the gpuicn registry, as editable source |
| `core/src/brand.rs` | The name of the app, in one place |
| `src/debug.rs` | The debug channel |
| `dev/` | Scripts |
| `vendor/` | libmpv, Sparkle, and the GPUI crates with local changes ([vendor/README.md](vendor/README.md)) |
| `ios/app`, `ffi/` | The native iOS app, and the bridge from Swift to `core/` |

## License

Bloom is free software under the
[GNU Affero General Public License v3.0 or later](LICENSE), as is jellyui.

Third-party parts keep their own licenses. [CREDITS.md](CREDITS.md) lists the
projects Bloom is made with, what each is used for, and its license. The same
list is in the app, in Settings > About.
