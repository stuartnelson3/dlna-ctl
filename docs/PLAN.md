# Implementation plan

Each milestone has a goal, tasks and an exit criterion that you can check. Tick a task (`[x]`) in the commit that completes it. If the design changes, change this file in the same commit.

M0 and M1 are done. M2 is in detail. M3 to M5 are outlines, because the M2 gate decides whether they happen.

`docs/DESIGN.md` says how the player works. `docs/THREAT_MODEL.md` says what each security control is.

---

## M0: Skeleton

**Goal:** a workspace that builds, lints and has CI, before any protocol code exists.

- [x] Licenses, `MIT OR Apache-2.0`
- [x] `CLAUDE.md`, `docs/PLAN.md`, `docs/DESIGN.md`, `docs/THREAT_MODEL.md`
- [x] Workspace with `crates/dlna-ctl-upnp`, `crates/dlna-ctl-core` and `crates/dlna-ctl`. Edition 2024, `rust-version = "1.90"`, shared package fields and lints in the root `Cargo.toml`
- [x] `#![forbid(unsafe_code)]` in all three crates
- [x] In `dlna-ctl-upnp`, clippy rejects `unwrap`, `expect` and indexing outside tests
- [x] Add each dependency in the commit that first uses it, not now
- [x] `deny.toml` from dlna-rs, without its `RUSTSEC-2024-0436` exception
- [x] `.github/workflows/ci.yml` from dlna-rs: build and test on stable, build on 1.90, `fmt`, `clippy -D warnings`, `cargo audit`, `cargo deny`
- [x] `scripts/check-crate-boundaries.sh`, run by a CI job, fails if `cargo tree -p dlna-ctl-core -e normal` contains `ratatui` or `crossterm`
- [x] The same script fails if `cargo tree -p dlna-ctl-upnp -e normal` contains `toml`, `ratatui` or `crossterm`
- [x] CI also compiles the two library crates for Windows. It built and tested on macOS too, until 2026-12-28: GitHub often had no machine for it
- [x] A weekly `cargo audit` and `.github/dependabot.yml`, as in dlna-rs

No fuzz job yet. There is nothing to fuzz until M2.

**Exit criterion:** `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test` and `cargo deny check` pass locally, on stable and on 1.90. CI passes after the first push, which needs a go-ahead.

---

## M1: Gapless probe

**Goal:** find out whether the SA2 plays without gaps over UPnP. This is the main risk of the project.

All of this is real code in `dlna-ctl-upnp`. Later milestones use it.

### Build

Each step is at least one commit with its tests.

- [x] **Address policy.** A value, passed in. Tests: public address, hostname, IPv6, link-local, loopback, a different host in `LOCATION` and in a control URL
- [x] **HTTP client.** Hyper's low-level HTTP/1 connection API, with the byte limits and timeouts. Tests against a local server: too large, wrong `Content-Length`, too slow, redirect not followed
- [x] **XML text and SOAP.** One builder that escapes every value, and a reply parser that returns faults with their code. Port `find_body`, `read_text_until_end` and `resolve_general_ref` from `src/core/soap.rs` in dlna-rs, with credit. Tests: `&amp;` between words, all five entities, character references, `DOCTYPE` rejected
- [x] **Display text.** The function that removes control characters. Test it with `&#27;`
- [x] **Device description.** Name, services, control URLs. Test with and without `URLBase`
- [x] **Discovery.** `M-SEARCH`, reply parser, 64-device limit, choice of interface
- [x] **ContentDirectory `Browse`.** One page. DIDL containers and items, with IDs kept byte for byte. Tests: DIDL escaped twice, a title with `&`, `<` and quotes, an unplayable URL
- [x] **Resource attributes.** `duration`, `sampleFrequency` and `bitsPerSample` as optional values. Tests: 24-bit/192 kHz, MP3 without a bit depth, no attributes, zero, text, a number too large for the type
- [x] **File type and bitrate.** The type comes from the MIME type in `protocolInfo`, as a fixed list. `bitrate` is in bytes per second in UPnP, so convert it to bits. A server that sends bits by mistake shows a value eight times too high
- [x] **DIDL builder** for the metadata that goes to the amp. `protocolInfo` stays unchanged
- [x] **AVTransport.** `SetAVTransportURI`, `SetNextAVTransportURI`, `Play`, `Pause`, `Stop`, `Seek`, `GetTransportInfo`, `GetPositionInfo`, `GetMediaInfo` (the source of `NextURI`)
- [x] **ConnectionManager.** `GetProtocolInfo` only
- [x] **`examples/gapless_probe.rs`**. M2 removed it, together with `SetNextAVTransportURI` and `GetMediaInfo`. They are in the git history, up to `66b1a4e`

### The probe

It takes the two description URLs and a container ID, and then does this:

1. Print the amp's `Sink` value.
2. Print the source format of both tracks. For run B, refuse to start unless both are 24-bit/192 kHz.
3. Play the first track and seek to 30 seconds before its end.
4. Arm the second track.
5. Print a line with the time whenever the transport state, `TrackURI` or `NextURI` changes, and when the position goes backwards.

A flag selects each variant: arm at once, no seek, and full, minimal or no metadata. The probe never changes the volume.

Without `--play`, it does steps 1 and 2 and makes no sound. It refuses to start if the amp is in use. It sends `Stop` at the end, after an error and after Ctrl-C. `--extra-checks` clears the next track and loads a track in play, to answer the questions below.

```
cargo run --release -p dlna-ctl-upnp --example gapless_probe -- SERVER RENDERER CONTAINER --first 1
```

The times are in UTC. To see when the amp asks for track 2, run `sudo TZ=UTC tcpdump -n host AMP and tcp port SERVER_PORT` on the server.

### Run

**Ask before each run. It plays sound in a home.** The listener sets the volume.

- [x] Discover the SA2 and read its descriptions. This is silent
- [x] Write the `Sink` value to `docs/SA2.md`. It lists what the amp says it accepts. It does not prove what the amp outputs
- [x] **Run A:** an album whose tracks run into each other, 16-bit/44.1 kHz. The amp stopped after the first track. See `docs/SA2.md`
- [x] **Run B:** not done. The amp never asks for the second track, so its format does not matter. M2 tests this format with the stream
- [x] During each run, watch on the server when the amp asks for track 2. It never does

If there is a gap, try these one at a time:

- [x] Arm right after `PLAYING`, and before `Play`: no change
- [x] Play the whole track, without the seek: no change
- [x] Full metadata, minimal metadata, no metadata: no change
- [x] Other tracks: a second pair from the same album, no change

### Record in `docs/SA2.md`

No addresses, device IDs or titles. The design of `step` depends on these answers:

- [x] Does the amp return our `TrackURI` byte for byte? Yes
- [x] Does `TrackURI` change at an advance? The amp never advances
- [x] After `Play` and `Seek`, how long does the amp report the old state? About 3 s after `Play`, and up to 0.4 s after a seek
- [x] Which actions return a fault, and with which code? 402 for empty metadata, 501 for `Next`

Two questions move to M2: whether the amp accepts `SetAVTransportURI` while it plays, and what it does on pause.

### Gate

**Stop here and report in every case.**

| Result | Next |
|---|---|
| Runs A and B are gapless | Go on to M2 after a go-ahead |
| Partial: A is gapless, B is not | Report. Stuart decides whether to go on |
| A gap in every variant | Do not build the rest. The likely alternative is one continuous stream per album from dlna-rs, which is a separate project |

**Result, 2026-12-27: a gap in every variant.** The amp accepts the next track and never plays it.

Experiments then showed that the amp plays one joined stream without a gap. Stuart decided that `dlna-ctl` joins the tracks, not dlna-rs. dlna-rs serves files as they are, and only the controller knows the queue. `docs/DESIGN.md` has the new design.

---

## M2: Stream and protocol crate

**Goal:** real code that plays an album on the SA2 as one stream. Then finish `dlna-ctl-upnp`.

The experiments used scripts and one minute of music. This milestone starts with the parts that can still fail.

### Part A: the stream

Each step is at least one commit with its tests.

- [x] **FLAC frames.** Read a file in pieces and find each frame. Tests use small files that the test code makes. Cases are in `docs/DESIGN.md`
- [x] **FLAC joiner.** One header, new sample numbers, new checksums. Test: the audio data of each frame does not change. By hand: compare the samples of real tracks with a decoder
- [x] **Audio from the media server.** Read a track in pieces, with a limit on the wait and not on the total. Continue with `Range` after a lost connection
- [x] **Stream server.** The rules in "Listening port". Tests: wrong address, wrong path, wrong method, slow request, third connection, two requests for one stream, closed port after the end
- [x] **Start inside a track.** Search with `Range` requests. By hand: the frames of real tracks are the same as in a read from the start
- [x] **How far ahead to send.** The limit as a pure function
- [x] **`examples/stream_probe.rs`**, in `dlna-ctl-core`. It plays a container as one stream. Like the first probe, it makes no sound without `--play`, and always sends `Stop` at the end
- [x] Remove what the stream replaces: `gapless_probe.rs`, `set_next_uri`, `clear_next_uri`, `media_info` and the metadata levels

### Runs

**Ask before each run. It plays sound in a home.** Set the volume first, because the probe never changes it.

```
cargo run --release -p dlna-ctl-core --example stream_probe -- SERVER RENDERER CONTAINER
```

- [x] **A whole album** at 16-bit/44.1 kHz, without a gap or a dropout. Done with ten tracks, 19:28
- [x] **A very short frame between two tracks.** The last frame of a track can have fewer than 16 samples. FLAC allows that only at the end of a stream. Two decoders accept it in the middle, and so does the amp
- [x] **Two 24-bit/192 kHz tracks** in one stream. This has about six times the data
- [x] **Pause and resume.** The pause of the amp does not work with a joined stream, see `docs/SA2.md`. So a pause sends `Stop`, and a resume starts a new stream at the same place
- [x] **Pause of a direct track** for 30 seconds, with `Pause` and `Play` of the amp. It goes on after 3.5 s, at the same place
- [x] **Skip:** 4 to 6 s from the command to the sound, with or without `Stop` before `SetAVTransportURI`
- [x] **Seek** in a 24-bit/192 kHz track: 4.1 s, the same as a normal start
- [x] **A lost program:** the amp plays on for about 15 s after a forced kill

Write the results to `docs/SA2.md`.

### Gate

**Stop here and report in every case.**

| Result | Next |
|---|---|
| All runs work | Go on to part B after a go-ahead |
| 24-bit/192 kHz fails | Report. Stuart decides whether to go on without it |
| An album has gaps or dropouts | Find the cause first. Send more audio ahead, or use WAV, which needs a decoder and a new dependency |

### Part B: the rest

- [x] Pages of 200, with the stop at an empty page
- [x] RenderingControl: volume, and its range from the service description
- [x] A pinned device that changed its port
- [x] The remaining controls in the threat model
- [x] Fuzz targets `ssdp_response`, `description`, `soap_response`, `didl`, `flac` and `stream_request`, and a CI job for them

**Exit criterion:** every row in the threat model for M1 and M2 names a test.

## M3: Core crate

**Goal:** `step`, the driver, the controller API and the headless example.

- [x] Correct `docs/DESIGN.md` from the M2 runs first
- [x] Queue and cursor, segments and the place in a track
- [x] `step`: `observe`, then `next_effect`
- [x] Property tests and the `step` fuzz target
- [x] A fake server, and a fake renderer that gets the stream. Modes: normal, opens the URL twice, never opens it, stops in the middle, reports no position. Moved from M2, because the tests of the driver need them
- [x] Driver: runs effects, and returns exactly one result for each request
- [x] Feeder: gets, joins and sends the tracks, and asks `step` for the next one
- [x] Shutdown: stops the music and closes the port, within 2 seconds. Test it with a fake amp that never answers
- [x] Controller, snapshot with `SourceFormat`, config types
- [x] `examples/headless.rs`

**Exit criterion:** every case and every trap in `docs/DESIGN.md` has a test. The headless example plays an album on the SA2 without gaps.

## M4: Terminal UI

**Goal:** the `dlna-ctl` binary.

- [x] Config file, arguments, log file
- [x] Library, queue and status line, usable at 80x24. Test the layout with `TestBackend`
- [x] The current track: title, artist, album and length, with a progress bar. If the length is not known, show the position and no bar
- [x] Source format as `source: FLAC 24-bit / 192 kHz, 5204 kbps`, with only the known parts. No text calls it the output format
- [x] Decide the visual design: the layout of the brief, with the colours of the terminal. No colour is the only sign of something. The two extra keys are Page Up/Down with Home/End, and `r` to read a list again
- [x] Review desktop media controls
- [x] MPRIS on Linux, in a module of its own. It uses `zbus`, which adds 13 crates to 94. `mpris-server` adds 25, and its license is not on the list in `deny.toml`. The volume goes up only in small steps, because MPRIS lets a program set any volume at once
- [x] The cover in the media controls. The program passes on the address that the server gives. The widget loads the picture
- [x] In words: whether the next track follows without a gap, and if not, why
- [x] Key bindings
- [x] A filter for the list on the screen, by title and artist. It loads the whole list first. It does not match a letter with an accent to the same letter without one
- [x] Restore the terminal on exit, error and panic
- [x] Stop the music on `q`, `SIGTERM`, `SIGINT` and `SIGHUP`. Say so if the amp did not confirm it

**Exit criterion:** A user can find an album, play it without gaps, seek, change the volume and quit, without help. The music stops on quit and when the terminal closes.

## M5: Finish

**Goal:** something to install and keep.

- [x] Update the README: status, build, config and keys
- [x] Example config, in the README
- [x] Release build and dependency check. Done on 2026-12-28 at `339e2c4`: the program is 3.2 MB, and `cargo deny` and `cargo audit` find nothing. The release build played, skipped, paused and stopped on the fake amp
- [x] Each fuzz target runs for 120 seconds without a crash. Done again on 2026-12-28 at `339e2c4`. Repeat it before a release if the code changed
- [x] `ss -ltnp` shows one listening socket while a joined stream starts, and none at any other time. Done on 2026-12-27: it was open for 1.2 s

**Exit criterion:** section 12 of the brief is true. No tag, push or release without a go-ahead.

---

## The player as a service

The brief is `SPEC-SERVER.md`. It is local and not in git. It splits the program into a player that runs as a service, and clients: the terminal, the commands for scripts, and a web page.

### S1: Protocol and daemon

- [x] The player writes no volume while something else uses the amp
- [x] A command that was refused because the amp was offline causes a new try
- [x] A lock decides which program has the socket
- [x] `dlna-ctl-protocol`: messages, limits, clean texts, and two fuzz targets
- [x] Its connection and client
- [x] `dlna-ctl-server`: the config file, the saved queue, and the answers to clients
- [x] The commands for scripts use the protocol, and print the same as before. Compared on 2026-12-29: 55 commands with the fake devices
- [x] The restore of the queue does not give up
- [x] `dlna-ctld`, the player without a screen
- [x] A user unit for systemd. Each hardening line works alone and together on systemd 262, with the fake devices
- [x] The same unit on the server, with Ubuntu 24.04 and systemd 255. Four lines stopped the start and are gone. The lines that protect files have no effect there
- [x] Standby of the real amp. It sleeps although the service asks for its state, and `Play` wakes it. See `docs/SA2.md`
- [ ] On the real amp: a night, and a record that plays. Record it in `docs/SA2.md`

**Exit criterion:** the service ran overnight on the server, and a restart of it does not change the volume of a record. Stop here and report.

### S2: The terminal as a client

The terminal talks to a player only through the protocol. Without a service, it starts its own player.

- [x] The terminal and the media controls are clients of the player in the same program. Compared on 2026-12-29: 28 screens with the fake devices, the same as before
- [x] `dlna-ctl` connects to a player that runs already
- [x] `--socket` and the key `socket` in the config file
- [x] Both ways over SSH, tried on 2026-12-29 by reading only. The media controls showed the track of the server, and their keys worked with the fake devices
- [x] The user played music both ways on 2026-12-29. Through the tunnel, a skip, a seek and a move in the queue worked too
- [x] The media keys of the keyboard with music, through the tunnel

**Exit criterion:** the user notices no difference without a service, and both ways over SSH work from another computer. Stop here and report.

### S3: HTTP

`dlna-ctl-web`, with every control and limit, but no real page.

- [x] The program, its config file, the checks of each request, and the limits
- [x] `POST /request` and `GET /events`. Tried with `curl` and the fake devices on 2026-12-29: every request that the page will need, and a restart of each program while the music plays
- [x] Its unit. Each hardening line works on systemd 262, and on the server with Ubuntu 24.04. A restart of it did not change the player there
- [x] A restart of it during an album on the real amp. Three restarts on 2026-12-29: the position never jumped, and the user heard nothing

**Exit criterion:** `curl` can do everything that the page will need, and a restart of `dlna-ctl-web` during an album cannot be heard.

### S4: The page

For a phone first. Stop here and report.

- [x] The page. `scripts/page.mjs` tests it in Chromium with the fake devices, at 360, 740 and 1280 px, with two phones at once
- [x] The user tried it with the real amp, in the browsers of a phone and a laptop, on 2026-12-29

**Exit criterion:** two people use the page from their own phones at the same time, and both see each change. The user decided on 2026-12-29 that a phone and a laptop are enough.

### S5: Finish

Documents, the release of all three programs, and version 0.5.0.

- [x] README for the three programs, `docs/DESIGN.md`, the skill, and new pictures
- [x] The release workflow builds and packs the three programs and the units
- [x] Each fuzz target for 120 seconds, on 2026-12-29. No failure
- [ ] The release, when the user asks for it. `dlna-ctl-protocol`, `dlna-ctl-server` and `dlna-ctl-web` are new on crates.io

---

## Later

Ideas to consider. Not part of any milestone, and not a promise. Decide on each one before work starts.

- **MP3 and AAC without a gap.** This needs a decoder, to remove the silence at the ends of each track.
- **A shorter silence at resume.** A resume starts a new stream, and the sound begins 4 to 7 s after `Play`. Almost all of that time is in the amp. These ideas were tested, see `docs/SA2.md`:
  - The pause of the amp for a joined stream saves 0.5 to 1 s. But the amp drops the audio that it has. The player could send it again in the same stream. This makes the positions much harder to follow, so it is not built.
  - `SetAVTransportURI` during the pause saves nothing, because the amp reads only after `Play`.
  - More audio at the start saves nothing.
  - A pause inside the stream does not work, because the amp stops at a long silence.
- **A better way to skip forward.** `]` adds 30 s to the position at the key press. But the old audio plays on for about 5 s, so the user gains only about 25 s. `[` is right as it is, because the user wants to hear again what just played.
  - The first step: count from the place where the sound will be at the change. The reserve gives an estimate of it. A new stream has no such wait, so it must count from the key press, as now.
  - This also needs a rule for the end of a track. A press in the last seconds asks for the last second of the track. From the code, the next track then begins, and the sound goes back to that last second. This was not tried.
  - Two more ideas: move a marker along the progress bar, or type a time such as `3:20`, and then press enter. Both are one change to the right place.
- **Go on after a lost connection.** When the computer changes its Wi-Fi access point, the amp loses the stream. The player then shows `Stopped`, and the user must press play. It could go on by itself at the last place. But it must not do so after someone stopped the amp with another remote.
- **Go on with other files after a restart of the media server.** A joined stream waits for the server. The amp reads an MP3 file by itself, so that track stops, and the user must press play.
- **Maybe: album covers as ASCII art.** Show the cover of the current track in the terminal, drawn with characters. The server already gives the address of a cover. This needs a decoder for JPEG and PNG, which is a new dependency that reads untrusted data, and a place in a window of 80x24. Cover art in the terminal is on the "Not in v1" list.
- **Maybe: events of the amp as a nudge.** The SA2 accepts a subscription to `AVTransport` and `RenderingControl`, and at once sends its state and volume. Tried on 2026-12-28. When an event arrives, ignore its content and poll at once. So a poll still never predates a command. A change from another remote or at the amp then shows sooner than after two seconds. Polls must stay: the amp does not know the tracks inside a joined stream, and a subscription ends when the service of the amp restarts. The cost is a port that is open all the time, which changes the threat model. Event subscriptions are on the "Not in v1" list.
- **Add a whole artist to the queue.** An artist contains albums and no tracks, so "add container" finds nothing there. This needs a walk through the levels below, with a limit on depth and size, and a question before a very large add. Until then, the program says that the container has no tracks of its own.
- **Lists of tracks with a name.** A script can already keep a file of IDs and give them to `dlna-ctl replace`. In the terminal this needs a file for each list, and "saved playlists" is on the "Not in v1" list.
- **A mode without a screen.** The commands for scripts need a `dlna-ctl` in a terminal. To play without a window, use tmux.
- **An MCP server for agents.** An agent with a shell can use the commands today. One without a shell would need this.
- **Search in the whole library from the terminal.** `dlna-ctl search` does it from a script. In the terminal, `/` filters only the list on the screen. This needs a place for the results, and a message if the server cannot search.
- **A setting for the reserve.** The amp holds about 4 to 6 s of loud music. On a weak network, more would help, and a skip would then take longer. Wait until someone has this problem.
- **Try a second amplifier.** All times and limits come from one SA2. Another model can need more audio, or start faster. `stream_probe` can measure it.
- **A smaller `Object` in the library.** The enum is as wide as its largest variant, so an album of 80 bytes takes the 288 bytes of a track. Use `Item(Box<Item>)`: the enum then has a small fixed width, and the track is on the heap. Remove the `expect` for `clippy::large_enum_variant` in `didl.rs` with it. This makes long lists of albums about 70% smaller. A list of tracks gets one more allocation for each track, and no smaller. A full list needs only 3 MB today, so this is not urgent. The idea is under "Enum sizing" in <https://blog.cloudflare.com/dns-cache-memory-optimization-1111/>.
