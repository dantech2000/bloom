# Bloom for iOS, native: the plan

Phases S (spikes) to 11 are done; their steps and checks are in git
history of this file. One milestone is open: M1. The spec is
[README.md](README.md).

## Rules for every step

- **The Mac app is not touched**: no file in `src/` or the Mac's vendored
  crates changes; core changes are additive (new modules, the `ffi`
  feature, `cfg(target_os = "ios")`). Each step checks it: the Mac builds
  with no new warnings, and `dev/test`, `dev/lint` and CI stay green.
- Logic the iOS app needs from `src/` is copied into core with its tests,
  never moved.
- One step at a time, each shown in a build, each on a branch with a PR.
- Each step's checks include one pass on the iPad simulator and one
  resized window.
- No build goes to the phone before the simulator walk passes, the
  sign-in fields by hand included.
- The safety rules of README.md ("Safety") hold in every test.
- A step is done when its checks pass, not when its code is written.
- The GPUI iOS app is frozen (crash fixes only) until M1 retires it.

## Milestone M1: Daniel's phone switches (open)

**Gate**: every phone row of the parity table is done or dropped with a
reason (met); the device checklists passed; the random walk ran an hour
on the mock and 30 minutes on the container with no invariant broken.

1. The native app takes `dev.bloom.ios` (today `dev.bloom.ios.next`,
   `BLOOM_APP_ID` in `ios/app/project.yml`). The migration of README.md
   ("Migration at M1") runs on Daniel's phone, with `config.gpui.json`
   kept until the first good session.
2. The iOS build of the GPUI app is retired: the `ios/` Rust crate
   (`ios/src`, `ios/Cargo.toml`), `ios/host/`, `vendor/gpui-pre-ios` and
   the workspace's iOS-only dependency lines; `dev/ios-ui`'s a11y mode;
   the `ios-build` CI job, which runs `dev/ios --no-xcode`. `dev/ios`
   builds the native app. CLAUDE.md's iOS section is rewritten.
3. `src/` is not edited: its `cfg(target_os = "ios")` code stays dormant.
   To clean it is a Mac-side decision for later. Check that the Mac build
   is unchanged.

**Done when** Daniel uses the native app on his phone and a fresh clone
builds both apps with the documented commands.
