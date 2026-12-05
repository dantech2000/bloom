# Vendored code

What `vendor/` holds:

| Folder | What it is |
|---|---|
| `mpv/` | libmpv, built from pinned sources by `dev/build-mpv` |
| `sparkle/` | The updater framework |
| `gpui-pre-apple/`, `gpui-pre-macos/`, `gpui-pre-platform/` | Published GPUI crates (crates.io, 0.3.4, Apache-2.0, license file carried) with local changes |
| `taffy/` | The layout engine of GPUI (crates.io, 0.13.0, MIT) with one line changed |
| `gpui-pre-ios/` | The iOS platform of GPUI. Not a published crate, so it has no patch |
| `patches/` | The local change of each published crate, as one patch |

`[patch.crates-io]` in `Cargo.toml` wires the four published crates in.

## mpv

`mpv/lib` is one library. The versions, sources and checksums are in
`dev/build-mpv`; `mpv/build` is its cache. `mpv/patches/<component>/` holds
upstream commits not yet in a release, applied to the extracted source in
name order. Drop a patch when a version bump contains it.

The mpv patches of 2026-10-20:

- `0001`, `0002`: the fix of mpv-player/mpv#18274, a use after free of the
  CoreAudio hotplug listener when an audio output failed to initialize.
- `0003`: pull request #18637 (open when taken). It makes the CoreAudio
  output open at all on macOS 27 (mpv#18384: a channel map set with the
  wrong type, refused with -50, after which mpv fell back to AVFoundation
  for every file).

## The changes as patches

`vendor/patches/<crate>.patch` is the whole local change of a crate, and
`vendor/patches/crates.txt` names the version and the SHA-256 of the
published `.crate` it applies to. The patch file is the list of the
changes; this file says only what each patch is for. Most changes are
marked `Bloom` in the source.

| Crate | What its patch is for |
|---|---|
| `gpui-pre-apple` | The Metal renderer: the backdrop blur pass of the frosted glass, the liquid glass, BGRA surfaces (the frames of the player), the presented time of each draw (`present_trace.rs`), and the build for iOS |
| `gpui-pre-macos` | `wake_frame_sources()`, the frame step on demand for the player's frame pacing (`src/pacing.rs`), and `deprecated = "allow"`, since the published crate lost the workspace lints of Zed |
| `gpui-pre-platform` | An arm for `target_os = "ios"` that picks `gpui_ios::current_platform` |
| `taffy` | `unwrap_or_else` for `unwrap_or` in `determine_flex_base_size`. The published line measures every flex item at its smallest width and throws the result away. Measured on 2026-10-07: 19% less `frame_cpu` on the server dashboard, 5 to 9% on the settings and admin pages, the layout unchanged |

`dev/vendor-crates` keeps `vendor/`, the patches and the table in step:

- `dev/vendor-crates check` builds each crate again from crates.io and its
  patch and compares the result with `vendor/`. It changes nothing.
- `dev/vendor-crates diff` writes the patches again from `vendor/`. Run it
  after an edit of vendored code and commit the patch with the edit.
- `dev/vendor-crates upgrade <crate> <version>` fetches that version,
  checks it against the index of crates.io, applies the patch and puts the
  result in `vendor/<crate>`. A hunk that does not apply stops the run and
  leaves `vendor/` as it was; the `.rej` files in `target/vendor-crates`
  say what to redo by hand.

Tried on 2026-10-12, with nothing kept: against `gpui-pre-apple` 0.3.9, 14
of the 17 hunks of `metal_renderer.rs` apply and 4 hunks in all need a
hand; `gpui-pre-macos` 0.3.9 needs one. `taffy` 0.15.0 has the change of
the patch already, so the vendored `taffy` can go once GPUI builds with
that version.

## Liquid glass

The parameters of the liquid glass ride in fields of the quad that the blur
path does not draw: `border_color` and a linear-gradient background. The
comment on `liquid_glass` in `gpui-pre-apple/src/shaders.metal` says what
each field carries, and `encode` in `src/ui/glass.rs` writes them. A field
of their own would be in `Quad`, which is in `gpui-pre` itself: that crate
is not vendored, and it is not worth one more copy.

The lines of the blur pass and of the BGRA surface are not marked `Bloom`
in the source. Look for the names: `new_backdrop_blur_filters`,
`is_backdrop_blur_quad`, `BACKDROP_BLUR_*`, `surfaces_bgra_pipeline_state`,
`surface_bgra_fragment`.

## The iOS build (since 2026-10-21)

`gpui-pre-ios` is the iOS platform of GPUI, after `longbridge/gpui-mobile`
(commit 73ebf86, the last on gpui-pre 0.3.4; Apache-2.0 OR
GPL-3.0-or-later OR AGPL-3.0-or-later), with the Apple Metal renderer of
`gpui-pre-apple` in place of wgpu. `gpui-pre-platform` picks it for
`target_os = "ios"`, so `gpui_kit::platform::application()` and the app are
the same code on both. `ios/` is the static library and the Xcode host;
`dev/ios` builds and runs it.

On iOS the renderer draws no surfaces yet: the surface path
(`PaintSurface::image_buffer`, CoreVideo) is the Mac's.
