# Image subtitles on Jellyfin 12.4

Status: built on the branch `image-subtitles-12.4` (2026-12-05), not
committed. "What was built" at the end says where the build went another
way. The measurements are from that day, on the live server (12.4.0) and
on a container of `jellyfin/jellyfin:12.4`.

The base is the work of 0.1.11 (`git show 1df9e9c:specs/graphical-subtitles.md`):
Bloom asks for a PGS or VobSub track as a file, mpv adds it on the side,
and a file that does not come is burned in after one reload.

## Purpose

The live server went from 12.1 to 12.4. This spec says what 12.4 does
with image subtitles, which parts of Bloom's path still hold, and the
three changes the tests ask for.

## What 12.4 does

Read in the source of the tag `v12.4` (`SubtitleController.GetSubtitle`,
`SubtitleEncoder.GetReadableFile`, `StreamBuilder.IsVobSubMksProfile`)
and measured on both servers.

| Track | 12.1 (the note of 2026-10) | 12.4 (measured) |
|---|---|---|
| PGS in the file | file | file, with range support |
| PGS sidecar (`.sup`) | file | file, with range support |
| VobSub in the file | 400, burned in | file (`.mks`), with range support |
| VobSub sidecar (`.mks`), no other subtitle in the file | not tried | file |
| VobSub sidecar (`.mks`), subtitles in the file too | 404, burned in | 400 on the first request, a file on the second |
| VobSub pair (`.idx/.sub`) | not tried | never a file; the server does not offer one and burns it in |

More facts of 12.4:

- `Stream.sup`, `Stream.pgssub` and `Stream.vobsub` all serve the same
  PGS file. `Stream.vobsub` and `Stream.mks` both serve a VobSub. Bloom's
  addresses need no change.
- An answer carries `Content-Length` and `Accept-Ranges: bytes`. A range
  request answers 206.
- The web client of 12.4 declares the same two profile entries as Bloom
  (`pgssub` External, and `vobsub` in `mks` External).

### The cause of the 400 for an `.mks` sidecar

It is a bug of the server, in 12.1, 12.4 and `master`.
`ExtractAllExtractableSubtitlesMKS` compares `subtitleStream.Path` with
the sidecar's path for every stream of its list. A stream in the media
file has no path, so the call throws a `NullReferenceException`. The
list holds the streams with no fresh cache file. So the first request
fails when the media file has subtitles of its own that are not in the
cache yet. That request still extracts them, and a second run of the
same request extracts the sidecar. The next request finds the file.

The log of the container shows the order: the extraction of the file's
tracks, the exception, the extraction of `0.mks`, then
`Unsupported file extension: mks` and the 400.

The older spec left this open ("the cause was not run down").

### The earlier "12.4" numbers were from 12.2.0

`dev/jellyfin-local` takes `jellyfin/jellyfin:latest` by default. Docker
does not pull a tag it has. The local `latest` was made on 2026-10-05
and its server reports 12.2.0. The table of 2026-10-29 called it 12.4.
Its results agree with the true 12.4 above, so no conclusion changes.

## Measured

Container, 12.4.0, the clip of `dev/make-sub-clip`, a cap of 1 Mbps so
the server transcodes, a test instance driven by `dev/jctl`:

| Pick | Result |
|---|---|
| PGS in the file | file, no reload |
| VobSub in the file | file, no reload |
| PGS sidecar | file, no reload |
| VobSub sidecar, warm cache | file, no reload |
| VobSub sidecar, cold cache (it is the clip's default track) | 400, one reload, burned in; 8 s with no picture |
| SubRip, then off | file, no reload |
| VobSub pair on a second film | burned in from the start; no failed request |

Live server, 12.4.0, "Is This Thing On?" (10.1 GB, one SubRip and three
PGS tracks, not played before), a cap of 4 Mbps, a muted test instance
with no reports:

| | |
|---|---|
| The first subtitle file of the film (the server extracts every track) | about 83 s |
| A PGS track after that | 1.3 s |
| A switch between tracks that are loaded, and off | 0.7 s |
| Reloads, burn-ins, failed files | 0 |

A direct request for the two PGS tracks of an episode of 1.8 GB took
16 s for the first and 0.5 s for the second (16.2 MB and 14.8 MB).

## What holds, with no change

- The profile entries in `core/src/playback.rs` (`device_profile`).
- The addresses, and the extension rule (`subtitle_extension`).
- The fetch of an image track when it is chosen.
- The burn-in after a file that does not come. It is still needed: a
  server before 12.2 answers 400 for every VobSub, and a network error
  can lose any file.
- The downloads engine: it asks for a PGS sidecar as `Stream.pgssub`,
  which every version serves.

## The changes

### 1. The last choice decides which subtitle shows

A bug in Bloom, found on the live server. A file that comes is shown
when it was chosen at any time. The choice made last does not count.

- Pick PGS track A on a film that plays for the first time. The menu
  says "Loading…" for up to 83 s.
- Pick track B, or the SubRip track, or "Off".
- When the server is done, both files come at once. The one that comes
  last is shown. In the live run, a pick of track 3 and then of track 4
  ended with track 3 on the picture.
- If file A fails after the user moved to B, Bloom loads the item again
  to burn A in.

The cause: `Fetch::select` (`src/player/mod.rs`) is set by a choice and
never cleared. `fetch_over` returns it for each file.

The fix, on the Mac:

- `Shared::fetching` becomes a struct with the list and
  `chosen: Option<(u64, Option<i64>)>`: the load generation and the
  server index the user chose last (`None` in the pair for "Off" or a
  track that is mpv's own).
- `Player::subtitle_chosen(index: Option<i64>)` writes it under the
  lock, with the current generation. No command goes to the worker, so
  a choice cannot be late against a file that comes.
- `stream_subtitle` (`src/stream.rs`) calls it first, for every valid
  index and for "Off". It is the one path of the menus, the keys and a
  remote control. The default track of a load does not go through it,
  so a file that starts shown still starts shown.
- `fetch_over` takes the choice into account: with a choice of this
  generation, the file is selected only when its index is the chosen
  one. With no choice, the `select` of the start holds.
- The same value decides `failed_subs`: a file that fails is reported
  only when it is still the chosen one.

The fix, on iOS (`ios/app/Bloom/PlayerModel.swift`), where the same
race is in `selectServerSubtitle`:

- `wantedSubtitle: Int64?` holds the last pick. `selectServerSubtitle`
  sets it to the file's index. `selectSubtitle` sets it to nil.
- `fetchingSubtitle` becomes a set, so the "Loading…" mark of one file
  is not cleared by the end of another. A pick of a file that is in the
  set changes `wantedSubtitle` and starts no second download.
- `Mpv.addSubtitle` gets `select: Bool`. A file that comes is added
  with `select` only when `wantedSubtitle` is its index, else `auto`.
- The burn-in after a failed file runs only when `wantedSubtitle` is
  still that file.

### 2. One more try after a 400 for an image file

The cold `.mks` sidecar above: the second request gets the file. So
`fetch_subtitles` (`src/player/subtitles.rs`) tries an image file once
more, at once, when the answer is `ureq::Error::StatusCode(400)`. Then
the old path runs: a second failure burns the track in.

- On 12.4 the track plays as a file. Today it costs a reload and 8 s
  with no picture, and the server encodes the video for the subtitle.
- On a server before 12.2 a VobSub costs one more request of a few
  milliseconds before the burn-in.
- The same in `selectServerSubtitle` on iOS, for a status of 400.

This case is rare: a VobSub sidecar in an `.mks` beside a file with
subtitles of its own. The library has none. The change is ten lines
and one test. Cut it if that is too much for the case.

### 3. The test server says its version

- The default image of `dev/jellyfin-local` becomes
  `jellyfin/jellyfin:12.4`, the version of the live server. A pinned
  tag cannot go stale as `latest` did.
- `up` reads `/System/Info/Public` and prints the version to stderr
  ("dev/jellyfin-local: server 12.4.0"), so a test log names what ran.
- A new subcommand `dev/jellyfin-local forget-subtitles` removes
  `/config/data/subtitles` in the container. The cold case is the one
  that fails, and a walk must be able to start cold.
- `dev/make-sub-clip` writes a second film, "Pair Clip (2026)", with a
  VobSub `.idx/.sub` pair, when `mkvextract` is in PATH. It skips the
  film with a line when the tool is missing (it is not installed here;
  the test of today took it from `nix shell nixpkgs#mkvtoolnix-cli`).

## What is not in this spec

- Removal of the burn-in path. See "What holds".
- Use of the range support. Bloom fetches a whole file on a thread of
  its own, and a film's PGS track comes in about a second from the
  cache. A fetch in pieces would add code for no measured gain.
- A percentage in "Loading…". The long part is the server's extraction
  (16 to 83 s), which has no progress to show. The transfer takes a
  second.
- A VobSub `.mks` sidecar in a download. No such file is in the
  library.
- The 83 s of the first subtitle of a large film. It is the server's
  extraction of every track. It was 36 s for a 9.3 GB film on 12.1; the
  two films differ, so this is not a measured regression.

## Tests

### Change 1

- A unit test beside `a_subtitle_file_on_its_way_is_not_fetched_again`
  (`src/player/tests.rs`), on `wanted_files` and `fetch_over`:
  - files 3 and 4 are chosen in that order: `fetch_over` says false for
    3 and true for 4;
  - a file is chosen and then "Off": false;
  - no choice: the file that starts shown says true;
  - a choice of the load before does not count in the next load.
- A test with the real player, after
  `image_subtitle_files_are_tracks_of_their_codec_and_map_by_file`: the
  local listener holds file A and serves file B at once. The test
  chooses A, then B, then lets A go. The selected track is B, and
  `failed_subs` stays empty when A is cut off instead.
- Both fail with the fix reverted. Run that check (CLAUDE.md, "A fix
  for a race").
- The test with the real player holds a file back, so it touches time:
  `dev/test-stress` on it, by the rules of `core/src/test_time.rs`.
- iOS: a unit test in the app's test target on the selection rule
  (which file is added with `select`), and `dev/ios-next` for the
  build and the tests.

### Change 2

- A unit test with a local listener that answers 400 and then the
  `.mks` of `dev/make-sub-clip` for `Stream.vobsub`: the file is a
  track, `failed_subs` is empty, the listener saw two requests.
- The same listener with 400 twice: `failed_subs` holds the index
  after two requests, not three.
- A text file that answers 400 gets no second request.

### The walk, on the container (`BLOOM_TEST_SERVER=container`)

After `dev/jellyfin-local forget-subtitles`, with a cap of 1 Mbps:

1. Play the clip. Its default track is the `.mks` sidecar. With change
   2: `dev/jctl tracks` shows `burned=None` and a `dvd_subtitle` track
   for index 0, and the log has no "burned in instead".
2. Pick 5, 6, 1, 4, off: no reload (the play session stays the same).
3. Pick 5 and at once 6 on a cold cache: 6 is selected when both are
   in `sids`.
4. Play "Pair Clip": `burned=Some(0)` from the start, no failed
   request in the log.

### The live server, by hand

One film with PGS that is not started, in a muted test instance
(`BLOOM_NO_SOCKET=1 BLOOM_TEST_NAME=subs dev/run-test`): pick one PGS
track and at once another while the first loads. The second one shows.
Stop the instance with `BLOOM_TEST_NAME=subs dev/run-test stop`.

## Order of work

1. Change 3. Then the walk on the code of today, as the baseline.
2. Change 1 on the Mac, with its two tests and the revert check.
3. Change 1 on iOS.
4. Change 2 on both, with its tests.
5. The walk, then the live check.
6. The notes: a line in the release notes; the comment of
   `subtitle_file_failed` names the cold `.mks` case beside "a server
   before 12.2".

## What was built (2026-12-05)

Every change, with these differences from the plan:

- A choice made before the load reaches the worker is void
  (`Cmd::Load` in `src/player/worker.rs` clears `Fetching::chosen`).
  The walk showed the case: a pick 0.3 s after "play" named a file
  that nobody fetched, and the choice then kept the default subtitle
  off the picture. The item now starts with its default subtitle, as
  it did before. The pick itself is still lost, as before.
- A pick whose command reaches the worker after the load stands again
  (`choice_stands`), and `Player::fetch_subtitle_file` records the
  choice itself. A review of the diff found the case: the load forgot
  a choice made a few milliseconds before the worker took it, and its
  file then raced the default one as before the fix.
- The key that cycles the subtitle on a direct play also counts as a
  choice (`subtitle_chosen(None)`), since mpv picks the track there.
- iOS has no unit test target (the tests of `ios/app` are UI tests
  against the mock). The iOS change is checked by the build
  (`dev/ios-next build`) and by reading; it has no test of its own.
- On iOS a file that comes while the player is not ready is added
  later by the restore path. `quietSubtitles` keeps the files that
  were not the choice, so the restore adds them without `select`.
- The tests wait through one helper, `status_when`, and the gates of
  the late-file test are a `Condvar`: the count of sleeps in tests
  stays at 104.

The tests, each checked to fail with its fix reverted:

| Test (`src/player/tests.rs`) | Proves |
|---|---|
| `the_last_subtitle_choice_decides_which_file_is_shown` | the rule, without a clock |
| `a_subtitle_file_that_comes_late_does_not_replace_the_last_choice` | the same with the real player, and no report of a file the user left |
| `a_choice_made_before_the_load_does_not_hide_the_subtitle_that_starts_shown` | the void choice |
| `a_fetched_choice_stands_unless_a_later_choice_is_on_record` | a pick right after the load counts; a later "Off" wins |
| `an_image_subtitle_refused_once_is_asked_for_again` | one more request after a 400, for an image file only |

The walk on the container (12.4.0, a cap of 1 Mbps, cold cache):

| Step | Before | After |
|---|---|---|
| Start; the default track is the `.mks` sidecar | 400, a reload, burned in, 8 s with no picture | refused once, asked for again, a file; no reload |
| Picks 5, 6, 1, 4, off | no reload | no reload; one load for the whole walk |
| Picks 5 and at once 6 while it plays | not tried | 6 is shown |
| Picks 5 and at once 6, at 0, 0.1, 0.3 and 1 s after "play" | not tried | 6 is shown each time |
| The pair clip | burned in from the start | the same |

## Open

- The server bug is not reported. A search of the issues of
  `jellyfin/jellyfin` for the function name and for "mks sidecar" found
  nothing. The fix is a null check in the inner loop of
  `ExtractAllExtractableSubtitlesMKS`. A report or a pull request is
  Daniel's call.
- Closed: Daniel restarted the live server on 2026-12-05. Intro Skipper
  12.0.8.0 and Jellyfin Enhanced 12.18.0.0 are `Active` (`GET /Plugins`),
  the detection task ran that day, and `GET /MediaSegments/{id}` gives
  intros and recaps again.
