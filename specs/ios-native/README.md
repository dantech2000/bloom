# Bloom for iOS, native: the spec

Status, 2026-12-04: the app is built (`ios/app`, `ffi/`, `ios/BloomCore`;
`dev/ios-next` and `dev/ios-core` build it). One milestone is open: M1,
the switch of Daniel's phone and the end of the GPUI port
([plan.md](plan.md)). This file keeps what the code does not say: the
rules, the decisions with their reasons, the migration, and the notes
from the work. The drafts, the review, the inventory, the research notes
and the spike reports are in git history of this folder.

| File | What it holds |
|---|---|
| README.md (this file) | Rules, scope, decisions, migration, safety, working notes |
| [plan.md](plan.md) | The rules for every step and milestone M1 |

---

## The Mac app is not touched

This work is the iOS app only. Daniel, 2026-11-13: "the desktop isn't
being touched this is just the IOS app". So:

- **No file of the Mac app changes**: `src/`, `vendor/gpui-pre-apple`,
  `vendor/gpui-pre-macos` and the other Mac crates, the Mac's dev scripts.
- **Core changes are additive**: new modules, or code behind the `ffi`
  feature or `cfg(target_os = "ios")`. Nothing the Mac build compiles
  changes behaviour. Core functions the Mac calls keep their signatures.
- Logic the iOS app needs that lives in `src/` is **copied** (into core or
  `ffi/`, or written in Swift), not moved. The doc comment of a copy names
  its source file, so a fix in one reaches the other. Whether the Mac
  ever adopts the copies is a separate, later decision.
- The Mac build never compiles UniFFI (`cargo tree -p bloom` shows none).
- Every step checks it: `cargo build --release -p bloom` has no new
  warnings, and `dev/test` and `dev/lint` stay green.

## Scope

- **Daniel's own devices.** Development signing (team T46QDHL88N), no App
  Store, no TestFlight. So the store's requirements do not apply, and the
  licence question does not arise. If public distribution ever comes up,
  the licence is the first question: Bloom is AGPL-3.0, which conflicts
  with the store's terms, and MPVUI's mpv build is GPL.
- **Minimum iOS 27**, no `#available` forks: Daniel's iPhone Air runs
  iOS 27.3.
- **iPhone and iPad in one target.** The layout reads size classes and
  the view's size, never the idiom or the screen: iOS 27 resizes iPhone
  apps (iPhone Mirroring, an iPhone app on an iPad).
- Video only: no music, books or Live TV. No tvOS or visionOS.
- The goal, from PRODUCT.md: "A Mac app on the Mac, a phone app on the
  phone". System navigation, fields, sheets, menus and glass; the look
  stays Bloom's (dark, one ink, colour only for state, the hero).

---

## Decisions

Daniel, 2026-11-14: "Go with what you think and we can refine later I just
want to get this in a working state". Every question took the
recommendation; each can be revisited. Code comments cite the Q numbers.

| # | Question | Decision, and why |
|---|---|---|
| Q2 | Type | SF through text styles, so Dynamic Type works; Google Sans for display titles |
| Q3 | Who drives mpv | Swift (`Mpv`, `ios/app/Bloom/Mpv.swift`). The Mac's worker rule holds there: nothing on mpv's thread waits for the network |
| Q5 | Server discovery | Not built: UDP 7359 needs the multicast entitlement |
| Q6 | Library paging | Infinite scroll, 100 at a time. Random keeps one fixed page: the server shuffles again per page, which repeats titles |
| Q8 | Dashboard | The sections with lists and actions are native; the JSON config editors open in Jellyfin Web |
| Q9 | Tabs | Fixed: Home, Library, Downloads, Search. Per-library tabs left Playlists and a fourth library with no way in, and the HIG says not to hide tab bar buttons |
| Q11 | Cellular | A cellular streaming limit (default Original); "Download over cellular" off by default; Low Data Mode honoured; no link speed test on cellular |
| Q12 | Background while playing; Back | Automatic Picture in Picture, else pause. Back stops the player |
| Q13 | Player glass over a bright picture | `.regular`: `.clear` loses the ink controls over white. Daniel rejected a dark scrim over glass |
| Q14 | Motion | The system's push, pop, zoom and sheet motion. So three rules of DESIGN.md end on iOS: "going back fades", "no spring", "nothing over 200 ms". Bloom's own motion (hero, toast, skip button, splash) keeps DESIGN.md's curve and stops under Reduce Motion |
| Q16 | Engines | mpv plays everything on the device ("Play the file as it is"); AVPlayer only when the route is AirPlay |
| Q18 | Strong-password offer | Yes, on New user and Change password |
| Q19 | Spotlight and widgets | Off by default: a family shares the phone. Never a hidden title |
| — | The ink as the tint | Accepted: no system blue anywhere. A presentation does not take the page's tint, so each sheet and the player set it |
| — | Glass | The system's, with no background behind bars and sheets. Custom glass only on the player's controls and the toast. The Mac's shader tuning stays on the Mac |

Decisions that came from the spikes and still bind:

- **The bridge is a dynamic framework.** A dylib keeps its Rust runtime to
  itself. A static library clashed with the Rust runtime of mpv's Libdovi
  on `rust_eh_personality`, which the GPUI port solved with an `ld -r`
  prelink.
- **No blocking call reaches Swift's thread pool.** Core is blocking
  (`ureq`, threads); Swift's pool has about one thread per core. Each
  request runs on a Rust pool of 8 threads. Measured: 60 parallel 2 s
  calls took 16 s while a 50 ms stream kept its ticks.
- **No foreign-trait method waits for the main actor.** Rust calls
  `SecretStore` and the like from its own threads.
- **Core returns codes and values; Swift owns every sentence.**
- **The player is MPVUI, not MPVKit.** MPVUI renders into an
  `AVSampleBufferDisplayLayer`, which Picture in Picture needs. MPVKit's
  Metal output (through MoltenVK) has no PiP and does not follow a resize
  of its layer. The two packages cannot be in one project: both declare a
  `Libmpv-GPL` target, which SwiftPM refuses. So `ios/pipspike` is a
  project of its own.
- **Software decoding while mpv draws subtitles.** MPVUI 0.10.0 draws the
  overlay with Core Image and needs the frame's colour space. A
  hardware-decoded frame does not carry it, and the player stops with
  `nativeVideoOutputUnavailable("no color space for native CI overlay")`.
  Drop the switch when MPVUI tags the frame. Not measured yet: battery and
  heat of software decoding on a 4K HEVC film.
- **MPVUI's mpv has no `ytdl` option.** To set it stops mpv at its start
  ("option not found").
- **The small player.** iOS lets no app draw a window over other apps, and
  the system's Picture in Picture shows Apple's controls only. Daniel
  chose both: inside Bloom the app's own small player (`MiniPlayer`); on
  leaving Bloom the system's Picture in Picture takes the picture.
- **Orientation.** A request for portrait while landscape is still allowed
  leaves the scene in landscape. The pages allow portrait only on an
  iPhone; the player changes the mask first, then asks. The iPad keeps its
  orientation: the GPUI port's geometry request put the iPad app in a
  scaled window.
- **A library section in the tab bar** leaks into the phone's tab bar and
  pushes Search into "More", even with
  `defaultVisibility(.hidden, for: .tabBar)`. Build the section only in
  regular width.
- **A fill-scaled picture widens its parent** (the hero showed half of
  two slides). A backdrop sits in a frame the container sizes.
- **One window** (`UIApplicationSupportsMultipleScenes` is false): two
  windows would mean two players on one audio session.
- **ATS has `NSAllowsArbitraryLoads` alone.** With
  `NSAllowsLocalNetworking` beside it, iOS ignores the first key. ATS does
  not cover core's `rustls`.
- **No multicast entitlement.** `NWBrowser` with `NSBonjourServices`
  finds Chromecasts without it (Apple TN3179).
- **Downloads.** Every file of a season is enqueued at once: iOS delays a
  task started after a background relaunch more each time. A force quit
  cancels the transfers and iOS does not relaunch the app, so the entries
  show Paused with Resume.
- **Casting with the phone asleep.** The phone plays no audio, so iOS
  suspends the app and the Cast socket ends. The cast goes on; at return
  the app reconnects and reads the receiver's state. Known loss: the
  Default Media Receiver's progress reports stop meanwhile. Lock Screen
  control of a cast needs a push server.
- **Now Playing** is MediaPlayer's. Never mix it with the iOS 27 Now
  Playing framework: Apple calls the mix undefined behaviour.
- **SyncPlay is mpv only.** An AirPlay route in a group is refused with a
  sentence.
- **The device id and the tokens are in the Keychain**, this device only.
  A config restored from a backup gets a new device id. Open: a Keychain
  read that fails before the first unlock must mean locked, not absent
  (`errSecInteractionNotAllowed`); `Keychain.swift` does not tell the two
  apart yet. A profile must never be removed for it.

---

## Migration at M1

Not built. Until M1 the native app is `dev.bloom.ios.next` ("Bloom
Next"), with its own container, config and device id, so the GPUI app on
Daniel's phone works beside it. At M1:

- The native build takes `dev.bloom.ios` and installs over the GPUI app.
- First launch: copy the GPUI build's `config.json` to `config.gpui.json`
  (kept until the first successful session). Move each token through
  `SecretStore` into the Keychain. Move the device id into the Keychain
  (same id: the server sees the same device). Keep servers, profiles,
  cast pins and settings. Write the config back without tokens.
- Downloads: check the two index formats before relying on a read in
  place (the native index is Swift's, `ios/app/Bloom/Downloads.swift`).
- The GPUI iOS code is removed in the same milestone (plan.md).

---

## Safety

CLAUDE.md's rules ("Safety with Daniel's server") apply to every test.

- **Tests reach the mock or the container only.** The UI tests launch the
  app with `BLOOM_SERVER` (the mock), `BLOOM_CHROMECAST_MOCK`,
  `BLOOM_MUTED` and `BLOOM_NO_REPORT`. They never reach Daniel's server or
  a real cast device.
- **The random walk has a deny list** (`Monkey.deny`): labels it never
  taps, even on the mock. A new write action gets an entry.
- **Never in a test**: the dashboard on Daniel's live server (writes run
  on the container; Networking and Transcoding are never saved on the
  live server); a Seerr request; a cast device beyond discovery and
  status; a printed token.
- **Checks only Daniel runs**: an AirPlay hand-off to the Apple TV and a
  Chromecast load, with him present.
- **Not built** (searched 2026-12-04): the draft wanted the test mode
  enforced in core (`Client` refuses every host but loopback and the
  container) and a persisted "Safe mode" for debug builds on a device.
  The guards today are the launch variables above. A debug build opened
  from the phone's icon has none of them: it reports and plays sound.

---

## Working notes

| Path | What |
|---|---|
| `ffi/` | `bloom-ffi`: the Swift face of bloom-core (UniFFI, proc macros) |
| `dev/ios-core` | Builds `bloom-ffi` for device and simulator, the Swift bindings, and `ios/BloomCore` (a Swift package over the dynamic XCFramework) |
| `ios/app/` | The app (`project.yml` for xcodegen) |
| `ios/app/BloomShots/` | The UI tests (`Shots`), the random walk (`Monkey`), the performance tests (`Performance`) |
| `ios/pipspike/` | The bench for MPVUI and Picture in Picture, a project of its own |
| `dev/ios-next` | `build`, `test [name]`, `perf [name]`, `perf-device [id] [name]`, `monkey [steps] [seed]`, `device [id]` |
| `dev/mock-jellyfin` | Its extras are off unless a `BLOOM_MOCK_*` variable asks (clip, Quick Connect, session, socket, Enhanced, downloads, extra films) |

- `BLOOM_CONTROLS_STAY` keeps the player's controls up for a test.
- SyncPlay and the dashboard need a real server.
  `SHOT_SYNCPLAY=http://127.0.0.1:8097 dev/ios-next test` runs
  `testSyncPlay` and `testDashboard` against `dev/jellyfin-local` (account
  `bloom-test`, through `BLOOM_USER`/`BLOOM_PASSWORD`). Without the
  variable they skip.
- XCUITest waits for the app to go idle before each tap, and a playing
  video never does: a tap waits 60 s and then lands on a menu that moved.
  Pause first, then open a player menu.
- The player turns the interface to landscape while the simulated device
  stays portrait. A tap on a button works; a tap inside a submenu can land
  on Close. To pause first avoided it in every test so far.
- A lazy list keeps rows below the fold out of the accessibility tree. A
  row a sheet grew past (more saved profiles, a queue) needs a swipe first.
- `dev/ios-next test` does not make the bindings again. After a change to
  `ffi/`, run `dev/ios-next build` first. The first Xcode build after new
  bindings can stop with "exit code 0 but produced no further output";
  `build` tries once more.
- The simulator reports Picture in Picture as not supported. Test it on
  the phone.
- The largest accessibility text breaks a row of buttons and clips the
  cast accessory unless the layout stacks (`ViewThatFits`).

### Performance budget

The numbers are the `BUDGET` table of `dev/ios-next`, which is the source
of truth; the tests are `ios/app/BloomShots/Performance.swift`. This
budget replaces the Mac's `frame_cpu`.

Why these numbers:

- **Hitch time ratio under 5 ms/s** for a scroll: Apple calls under 5
  "good", 5 to 10 a "warning", over 10 "critical".
- **Cold launch 400 ms** to the first frame: the length of the launch
  animation.
- **No budget for the detail page and the player**: their clock holds
  XCUITest's own queries (0.1 to 0.3 s each). They are watched for a trend.

What to know:

- Only the phone's numbers count. A simulator records no hitch time
  ratio, and its launch took 2.3 s. `dev/ios-next perf` prints the
  simulator's numbers; `perf-device` fails a metric over its budget.
- No run on the iPhone Air is recorded yet.
- XCTest does not hand a measured value to the test. `dev/ios-next` reads
  the result bundle after the run (`xcresulttool get test-results
  metrics`). A baseline in Xcode is useful only for a regression under
  the budget: open `target/ios-next/perf-<port>.xcresult`, select the
  diamond of a measure, and choose "Set Baseline".
- For `perf-device`, put the phone on the house network. The app reaches
  the mock at the Mac's address (`ipconfig getifaddr en0`, or
  `BLOOM_PERF_HOST`). If macOS asks whether python3 may accept incoming
  connections, allow it.
- `dev/ios-next test` skips the class: it is slow (about 8 minutes) and
  noisy beside other work.
