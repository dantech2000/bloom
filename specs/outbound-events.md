# Events for other programs

Status: proof of concept. Stage 1 is built (2026-10-08) and shipped; stage 2
is not. The format is version 0 and can still change.

## Purpose

Bloom tells other programs on this Mac what the player does, as it happens.
A program reads the events and does what its user wants: it dims the lights
when a film starts, sets a status, sends a notice to a phone.

Bloom only tells. It does not control lights, post to services or run
automations itself. The lights helper (`lights/`, the user's steps in
`docs/wiki/Lights-(experimental).md`) is a program of its own that reads the
stream as any reader does.

## Why the client, and not the server

The Jellyfin server has a Webhook plugin. It sends playback start, stop,
pause and a position about every 10 seconds, for every client, and it needs
administrator rights. It stays the right tool for things that must cover
every device (scrobbling, parental limits). It cannot tell what only the
client knows:

- the moment of a pause, a seek, a stall or a recovery;
- full screen and picture in picture;
- the moment the credits or an intro start;
- the colours of the picture.

## Settings

Settings > Automation, kept in the config file of the app. All off by
default.

| Setting | Config key | Meaning |
|---|---|---|
| Events for other programs | `events` | Opens the socket |
| Events name the title | `events_titles` | Adds `name`, `series`, `season`, `episode` and `year` to the item |
| Tell the colours of the picture | `events_colours` | Sends `frame.colours`, `detail.opened` and `detail.closed` |

## The stream

A Unix socket in the folder of the app:

    ~/Library/Application Support/bloom/events.sock

- Mode 0600. If the mode cannot be set, the stream stays off.
- Read-only. Bloom does not read what a reader sends.
- One line of JSON for each event, ended by a newline.
- A test instance uses `events-<BLOOM_TEST_NAME>.sock`.
- Read it with `dev/events`, or `nc -U <path>`.

The first two lines for each reader:

1. `hello`: the app, its version, the format version.
2. `state`: what plays now, so a reader that connects in the middle of a
   film can act at once.

Each reader has a queue of 256 lines. A reader that falls a whole queue
behind is closed. Its program sees the end of the stream and connects
again. Bloom never waits for a reader.

The end of the stream (Bloom quit, crashed, or the setting went off) counts
as "playback stopped" for a reader.

## The format

    {"v":0,"seq":412,"time":"2026-10-08T19:04:11.482Z","event":"playback.paused","instance":"default","data":{...}}

| Field | Meaning |
|---|---|
| `v` | Format version. 0 during the proof of concept. From 1 on, fields are added freely; a removed or changed field raises the number. |
| `seq` | Counts up by one for each event of this run of the app. A gap means events were lost. The two lines that greet a reader (`hello`, `state`) are no events: they carry the number of the last event and take none. |
| `time` | UTC time of the event. |
| `event` | The name, as in the lists below. |
| `instance` | `default`, or the name of a test instance. |
| `data` | The fields of the event. |

### The playback object

    {"session":3,"item":{"id":"...","type":"Movie"},"position":1840.2,"duration":7200.0,
     "paused":false,"buffering":false,"rate":1.0,"target":"local",
     "window":{"fullscreen":true,"pip":false}}

- `session` is the same for every event of one playback, and moves on at
  each start.
- `item` has `id` and `type`. With "Events name the title" on, it also has
  `name`, `series`, `season`, `episode`, `year`.
- `position` and `duration` are seconds. There is no event for the position
  alone: a reader works it out from `position`, `rate` and `time`.
- `target` is always `local` in stage 1.

### Events

| Event | Data | When |
|---|---|---|
| `hello` | `app`, `version`, `format` | First line for a reader |
| `state` | `playback` (the playback object, or null), `window` | Second line for a reader |
| `playback.started` | playback | An item is loaded and plays |
| `playback.paused`, `playback.resumed` | playback | |
| `playback.seeked` | playback, `from` (seconds) | The position went back, or forward by more than 2 seconds against the clock |
| `playback.stalled`, `playback.recovered` | playback | The player waits for data, and has it again |
| `playback.rate_changed` | playback | The speed changed |
| `playback.stopped` | playback, `reason`, `played_to_end` | `reason`: `ended`, `user`, `error`, `replaced` (the next item took its place; `playback.started` follows) |
| `segment.entered`, `segment.exited` | `session`, `kind`, `position` | `kind` is the server's name: `Intro`, `Outro` (the credits), `Recap`, `Preview`, `Commercial`, or `Unknown` for a kind a newer server sends |
| `artwork.colour` | `session`, `colour` (`[r, g, b]`) | A moment after `playback.started`: the strongest hue of the poster, at full strength. Not sent for artwork with no colour (greys), or when the artwork cannot be read (offline). |
| `window.changed` | `fullscreen`, `pip`, `player_open` | Only while the player is open (stage 1 limit). `player_open` is true only while an item plays or is paused: it is false while an item loads and after its end. |

With "Tell the colours of the picture" on:

| Event | Data | When |
|---|---|---|
| `frame.colours` | `session`, `colours`: 14 of `[r, g, b]`, from the top of the picture to its bottom | About 12 times a second while a film plays and a program reads (never closer than 75 ms). Each is the mean colour of one band of the picture; black bars are left out. Not sent during a pause. |
| `detail.opened` | `item` (`id`, `type`), `colours` as above, of the backdrop (the poster when there is no backdrop) | A detail page opened and its artwork is read. Not sent for a page with no artwork, or when the artwork cannot be read. From one detail page to the next there is no `detail.closed` between the two. |
| `detail.closed` | | The detail page that was told is left, or the next detail page has no artwork. Never without a `detail.opened` before it. |

`frame.colours` is the one event that comes many times a second. A reader
that does not want it leaves the setting off.

The test film of the lights (a development instance only, `dev/jctl stream
test`) sends playback events with `"test": true` in their data and the
session 0.

## What an event never has

- The access token, or any URL that carries it.
- The address or the name of the server.
- A path of a file on this Mac.
- The name or the id of the user.

The title of what plays is in an event only with "Events name the title"
on. A reader with titles can keep or send a watch history.

## Security

Any program that runs as the same macOS user can read the socket. That is
the same boundary as the debug channel, with less behind it: the stream
cannot drive the app. The two stay apart, so a user who turns the events on
does not turn on a channel that can write to the server.

Commands into the app (play, pause, seek) over this channel are not
planned. Three ways in exist already: the media keys, Jellyfin's remote
control of the session, and the debug channel.

## Stages

1. **Built.** The stream, the events above, the three settings, the debug
   verb (`dev/jctl stream ...`), the tail script (`dev/events`), and the
   lights helper. The code is `core/src/events/` (the socket, the events
   between two moments, the colours) and `src/events/` (the tap, the
   settings page, the helper's start and end).
2. **Not built.** The hook, the planned events below, and window events
   while the player is closed.
3. By demand: a built-in webhook, SyncPlay and quality events, a `bloom
   events` subcommand, a local WebSocket for browser tools.

Check before each stage ships: `dev/jctl perf` and `dev/jctl pacing` with
the stream on and a reader connected, against the stream off.

### The hook (stage 2)

One program, named in the settings, started for each event:

    <program> <event name>      with the JSON of the event on stdin

- Environment: `BLOOM_EVENT`, `BLOOM_EVENT_SEQ`, `BLOOM_SESSION`.
- One worker thread, a queue of 32 events, 10 seconds for each run.
- Not started for events that come many times a second (`frame.colours`).
- A test instance never runs the hook.

The hook is for one-shot things (a notice, a status). Anything that lasts
(a fade of the lights, a presence that must stay) needs the stream: two
hook processes for a pause and a resume would overlap and fight.

### Planned events

| Event | Stage | Note |
|---|---|---|
| `playback.settled` | 2 | The state did not change for 750 ms. For lights: a seek arrives as pause, seek, resume within a second, and must not flicker them. |
| `tracks.changed` | 2 | Audio and subtitle track: index, language, codec |
| `segment.skipped` | 2 | With `auto` for a skip by a setting |
| `download.queued`, `.finished`, `.failed`, `.removed` | 2 | Needs a comparison of the download entries |
| `cast.target_changed` | 2 | `local`, `jellyfin`, `chromecast`, `airplay` |
| `connection.offline`, `connection.online` | 2 | |
| `events.dropped` | 2 | For a reader that lost lines but was not closed |
| `syncplay.*`, `quality.changed`, `update.ready` | 3 | |

Fields to add to the playback object: the display the window is on, `muted`,
whether the window is visible.

## Open questions

1. Version 0 for how long? Proposal: until stage 2 has shipped in one
   release, then 1.
2. `artwork.colour` takes the poster. Is the backdrop the better picture?
3. A light with more or fewer than 14 colours: should the number of bands
   be a setting of Bloom, or does the reader fold 14 into what it has?
