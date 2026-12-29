# Threat model

Update this document in the same commit as any behaviour it describes.

**Status:** M1 to M5 and S1 to S4 are done, and every control has its tests. The commit that adds the test for a control changes its status to `done` and names the test.

## Trust boundary

The LAN is semi-trusted at best. Any device on it can answer a discovery request, claim to be the amp, or return hostile XML. Every byte from the network is untrusted, including bytes from a pinned device.

UPnP has no authentication and no encryption. This program cannot add them.

The config file and the command line are trusted. The person who runs the program controls both.

## What we protect

- **The computer that runs the program:** no code execution, no crash, no unbounded memory use, no control of the terminal.
- **Other hosts:** no device can make the program send requests to a host of its choice.
- **The speakers and the people near them:** no volume change that nobody asked for.
- **Privacy:** library titles and LAN addresses stay on the machine. The amp gets the title, artist and album of what plays.

## Controls

| Threat | Control | Milestone | Status |
|---|---|---|---|
| Remote connection to this program | One TCP port, and only from the start of a joined stream until the amp plays it. See "Listening port". The only other bound socket of a player is the temporary UDP socket for discovery. `dlna-ctl-web` has a port of its own, see "Web program" | M2 | done: tests in `stream_server.rs`, and `discovery.rs` closes its socket after each search. `step` asks for the close, and `playback.rs` tests the whole player. Check with `ss` in M5 |
| Hostile audio file | See "Audio data" | M2 | done: tests in `flac.rs`, `flac_joiner.rs`, `flac_track.rs` and `track_reader.rs`, and the fuzz target `flac` |
| A device sends us to another host | See "Address policy" | M1 | done: tests in `address.rs`, `description.rs` and `discovery.rs`, redirect test in `http.rs`. No code reads names or proxy settings |
| Hostile track URL, used by the amp or by this program | The URL must be `http` and on the media server's host. Otherwise the item is shown as unplayable | M1 | done: tests in `didl.rs` |
| Oversized or slow replies | See "Limits" | M1 | done: tests in `http.rs`, `track_reader.rs` and `discovery.rs` |
| Endless container | See "Limits". Stop at an empty page, whatever `TotalMatches` says | M2 | done: tests in `content_directory.rs` and `queue.rs` |
| XML attacks | Reject any `DOCTYPE`. Resolve only the five predefined entities and character references. No recursion on nesting depth. No comparison of each attribute with all others | M1 | done: tests in `xml.rs` |
| Terminal escape codes | See "Display text" | M1 | done: tests in `text.rs`, `soap.rs`, `description.rs`, `didl.rs` and `connection_manager.rs` |
| SOAP or DIDL injection | One function builds all SOAP and one builds all DIDL. Each escapes every text value. No other code writes XML. Never forward the server's DIDL to the amp | M1 | done: tests in `soap.rs`, `metadata.rs` and `av_transport.rs` |
| Panic on bad input | Parsers return `Result`. No `unwrap`, `expect` or unchecked indexing on network data. Clippy enforces this in `dlna-ctl-upnp` | M1 | done for each parser so far: the lint, and tests of bad input in each module |
| Bad numbers | Checked parsing for position, duration, volume, counts and source format. No arithmetic that can overflow | M1 | done: tests in `didl.rs`, `time.rs`, `av_transport.rs` and `rendering_control.rs` |
| Volume change that nobody asked for | See "Volume" | M3 | done: tests in `player/tests.rs` and `playback.rs`. The random tests check that each write follows one key press |
| Another user, or a broken client, uses the socket | See "Socket for clients" | After M5, S1 | done: tests in `socket.rs`, `service.rs` and `client.rs`, and the fuzz targets `to_player` and `to_client` |
| A website, a guest or a broken browser uses the web program | See "Web program" | After M5, S3 | done: tests in `rules.rs`, `server.rs`, `events.rs`, `config.rs` and `patient.rs`, and the fuzz target `to_player` |
| Another device takes the place of a pinned one | If a pinned device does not answer, search for it, and accept only a reply from the same address. The port can differ, because the SA2 changes it after a restart. Never use another device | M2 | done: tests in `pinned.rs` |
| Private data in logs | The terminal program logs only to `--log-file`, and `dlna-ctld` only to stderr. Log titles and addresses only at debug level. One exception is an error in the config file, which can show the wrong line. Remove control characters from logged text. Only the user can read the file, also if it was there before | M4, S1 | done: tests in `logging.rs`, and in `tests/daemon.rs` with the real program |
| Music that plays on after the program ends | A signal stops the music. The main thread waits for it, and not the thread of the screen, because `crossterm` can hang when the terminal closes | M4, S1 | done: tests in `main.rs`, `signals.rs` and `tests/daemon.rs`. Tried with a real terminal |
| Supply chain | Short dependency list, committed lockfile, `cargo-deny` and `cargo-audit` in CI, and a weekly `cargo-audit` | M0 | done: `ci.yml`, `scheduled.yml` |

### Address policy

- A host must be an IPv4 literal in `10.0.0.0/8`, `172.16.0.0/12` or `192.168.0.0/16`. Link-local and loopback addresses are refused.
- The host in a discovery reply's `LOCATION` must equal the address that sent the reply.
- `URLBase`, control URLs and `SCPDURL` must stay on the host of the description. The port can differ. A `URLBase` that breaks this rule is ignored, and the location takes its place.
- No redirects, no DNS, no proxy environment variables.
- A URL is printable ASCII without spaces or backslashes. This stops a URL that adds lines to a request. A server that sends unescaped non-ASCII URLs gets unplayable items.

Tests need loopback addresses. They pass a different policy in as a value. The real binary has no flag and no environment variable that relaxes the policy.

### Listening port

The amp gets a joined stream from this program over HTTP. The port exists only for that.

- **When:** open it when a joined stream starts. Close it as soon as the amp plays. The amp keeps the connection that it has, and nobody can open another. The port also closes if the start fails.
- **Where:** bind to the one local IPv4 address that faces the amp. Never bind to all addresses.
- **Who:** close a connection at once if it does not come from the address of the amp. Do this before the program reads a byte.
- **What:** answer `GET` for the one path of the current stream. Everything else gets an empty error. The path has the time at which the stream started, so an old URL does not work. The program compares the path with one known text. It never uses it to find a file.

| Item | Limit |
|---|---|
| Open connections | 2, because the SA2 opens each URL twice. A third one ends the oldest |
| Request line and headers | 4 KB |
| Time to send the request | 5 s |

The check of the address is the main control. It does not stop a device that takes over the address of the amp. That device can hear the music. It cannot reach a file, a command or the rest of the library through this port.

The path is not a secret. The amp shows it to every device that asks.

### Audio data

For a joined stream, this program reads FLAC files from the media server. It finds the frames and writes new headers. It does not decode the audio.

The threat: someone uses this program on a network with a hostile media server, or with a device that pretends to be the server. They play a track, and the file is not music but data made to attack the reader. It tries to crash the program, to fill the memory, to keep the processor busy, or to run code.

- The reader is safe Rust with no `unwrap` and no unchecked index, and has a fuzz target.
- It keeps at most one frame in memory. A frame larger than 2 MB is an error.
- It passes over tags and pictures without a copy. More than 64 MB of them is an error.
- It tests each frame against its checksum. A frame with the wrong format is refused. So the amp gets only complete frames.
- The work grows with the size of the data, and no faster. A file full of false frame headers must not take longer.
- A search for a place in a file ends after ten guesses of 256 KB each, or after three seconds. In each, it tests at most eight places that look like a frame.
- It reads only as fast as the amp plays, so an endless file does not fill the memory. The user can skip it.

A decoder fault in the amp can still be triggered by a hostile file. That is also true when the amp gets the file by itself.

### Limits

Count the bytes that arrive. Do not trust `Content-Length`.

| Item | Limit |
|---|---|
| Discovery reply | 2 KB |
| Device or service description | 64 KB |
| URL | 2 KB |
| Status line and headers of a reply | 16 KB |
| Browse page | 4 MB |
| All pages of one container | 64 MB, and as many objects as the caller asks for |
| Any other SOAP reply | 64 KB |
| Connect timeout | 3 s |
| Total time for a request, except for audio | 10 s |
| Wait for the next bytes of audio | 10 s, then up to three retries in a row |
| Wait for a media server that is away | 2 minutes, with a new try 2 s after each failure. The port for the amp can be open in that time, and still answers only the amp |
| Discovered devices | 64 |
| Queue entries | 10,000 |

A real page of 200 albums is under 60 KB, so the browse limit leaves much room. The queue limit is new in this document: without it, a hostile server could send pages until memory runs out. The program shows a message when an add reaches it.

### Display text

Titles, artists, albums, device names, fault descriptions and the amp's `Sink` value are untrusted. `dlna-ctl-upnp` removes control characters (C0, DEL, C1) and bidirectional overrides from them. A line break or a tab becomes a space, so that words stay apart.

- Do this **after** character references are resolved. `&#27;` is an escape character too.
- Do it in the protocol crate, so every frontend is safe.
- Never do it to an ID or a URL. Send those back unchanged, and never display an ID. The commands for scripts print an ID, but with `%XX` for each byte that is not a letter, a digit, `.`, `_` or `-`. So it cannot contain an escape code, and a shell does not change it.

### Volume

The amp drives speakers directly. A wrong value can hurt ears and damage speakers.

- Four things cause a volume write: a request of the user, the first sound, an outage, and a long silence. A track change never does.
- **While nothing of ours is on the amp, only a request of the user writes a volume.** Someone can listen to a record then.
- The media controls of the desktop and a script ask for a volume, and not for a step. The volume goes down at once, but up by at most 5 for each request, and never above `max_volume`. A program that sends many requests can still reach `max_volume`, so set it.
- The first sound gets `start_volume`, 20 by default. After an outage, the volume can only go down, to the value from before. After 6 hours without our music, it can only go down, to `start_volume`. Nothing plays before this is done.
- One press is one step of 2. Presses made while a change is in flight are ignored.
- The program reads the volume first. If the read fails, it does not write.
- The value stays inside the amp's range and under `max_volume`.
- If the amp goes offline, a waiting press is dropped.

A hostile device that claims to be the amp can lie about the current volume. It cannot use that to make the real amp loud, because the write goes back to the same device.

### Media controls of the desktop

On Linux, the program puts itself on the session D-Bus, with the MPRIS interface.

- Every program of the same user can read the title, artist, album and position, and can send play, pause, stop, next, previous, seek and a volume. Some desktops show the title on the lock screen.
- They can change the volume, with the limits above. There is no way to play a URL or to quit the program. No other property can be written.
- A request for a position must name the current track, and be inside its length.
- When another app controls the amp, only a stop is accepted, and that does nothing. The program does not show what the other app plays.
- Text goes to D-Bus after the control characters are removed.
- The program passes on the address of the cover, and never loads the picture. The address must be on the media server, by the rule for the music files. The widget of the desktop then loads it. So a hostile server can give that widget a bad picture, or a redirect to another host. This program cannot prevent that.
- Without a D-Bus, the program works as before.

### Socket for clients

The program opens a Unix socket in `XDG_RUNTIME_DIR`. The same program, started with a command, is a client of it. Both sides speak the protocol in `docs/DESIGN.md`.

- Only the user can open it. Its mode is 0600, and the program refuses a directory that other users can enter. Nothing is on the network.
- Every program of the same user can do what the keys do, which includes the queue. It cannot quit the program, change the config or play a URL. The volume has the limits above.
- **Each side limits a message before it is in memory.** A message to the player has at most 64 KB and 1,000 IDs, and one to a client has at most 32 MB. A line that is too long, or that makes no sense, ends the connection.
- At most 16 clients are connected, and the next one hears that. A client must say hello within 5 s. It loses its connection if it takes nothing for 10 s.
- One client has at most 8 requests for the library in progress, and at most 64 commands and 64 additions. So it cannot fill the memory with replies that it does not read.
- A request that names an entry of the queue also names the run of the player. After a restart, an old number does nothing, and cannot remove another track.
- A search has at most 10 words with 300 bytes. Their quotes and backslashes are escaped, so a word cannot change the rest of the criteria for the media server.
- **A lock on `dlna-ctl.lock` decides which program is the player.** A program takes it before it sends anything to the amp, and any other program can only be its client, or ends with a message. So two programs that start together after a crash cannot both play. The system frees the lock when a program ends.
- **A player on another computer is reached only through SSH**, which encrypts and asks for a key. `ssh` makes its end of the tunnel with the mode 0600. With `--socket` or the key `socket`, the program is only a client, and never starts a player that would fight with the other one.
- The unit for `dlna-ctld` allows only IPv4, local and netlink sockets, and only the usual system calls. It also makes all files read-only except the directory of the queue and `XDG_RUNTIME_DIR`, but **not on every system**: Ubuntu 24.04 forbids user namespaces, and then that part has no effect. Tried on 2026-12-29.
- `dlna-ctld` does not start without `max_volume`, because everyone who can use a client can turn the volume up.
- The program with the lock replaces an old file only if it is a socket. A program without a lock, from version 0.4.0 or before, keeps its socket while it answers. At the end, the program removes only its own file.
- **A client removes control characters from each text that it reads.** So it is also safe with a player on another computer that is broken or hostile. The text output has only the tab and the line break that separate the fields, so a title cannot add a field.
- An error about a message says the place in it, and never repeats its content.
- **An agent that reads titles reads text from the media server.** A hostile title can contain words that look like orders. The program cannot prevent that. The README says to treat titles as data.
- Without `XDG_RUNTIME_DIR`, and on Windows, there is no socket, and the program works as before.

### Web program

`dlna-ctl-web` shows the player to every browser in the local network. It has the only permanent port, and it is a program of its own. The player never has one. There is no password: everyone in the network can already control the amp over UPnP, and without HTTPS a password could be read there. **It is never for the internet.**

The main threat is not a guest. It is a website on the internet that someone at home opens. The browser at home can reach the private address, and the website can try to use that.

| Threat | Control |
|---|---|
| Another website sends a request | `POST /request` needs the content type `application/json`. A browser asks before it sends that to another site, and this program never says yes. It sends no CORS header. A request with an `Origin` that does not match the `Host` gets `403`, also for reads |
| A website gives its own name the address of this server (DNS rebinding) | The `Host` of every request must be the address with the port, or a name from `web.toml` with the port. Everything else gets `421`. A second `Host`, or another host in the first line, is refused too |
| A title that contains HTML | The page writes titles only as text, and a test looks for functions that make HTML. `scripts/page.mjs` plays a track with such a title in a real browser. The policy that comes with the page is the second line of defence: no inline script, no other host for scripts, and covers only from the media server |
| Access from outside | It listens on one private address. The config file cannot name all addresses, a public one or loopback. A peer that is not in a private range loses its connection before the program reads a byte |
| Another page shows this page in a frame | `frame-ancestors 'none'` |
| A path that names a file | The files are a part of the program. It compares the path with the known ones, and never opens a file |

| Item | Limit |
|---|---|
| Open connections | 64, and 32 of them for `/events`. One more connection is closed at once, and one more for events gets `503` |
| Request line and headers | 8 KB |
| Body of a request | 64 KB |
| Time to send the request | 5 s for the head, and 5 s for the body. An open connection without a request ends after this time too |
| Time in which a browser can take nothing of a reply | 10 s |
| Requests for the library at the same time | 8 for all browsers together. The next one gets an error at once. Commands do not count, so a slow library cannot block a pause |

The program reads each request with the types of the protocol, and passes on only what it understood. The rules of the player for the volume count here too: up by at most 5 for each request, and never above `max_volume`.

**The two programs are not a strong border.** `dlna-ctl-web` can send every request to the player. The border protects the player from a crash or an overload of the web program, and not from someone who controls it.

**Risks that remain.** Every device in the Wi-Fi can see what plays, see the library, and change or clear the queue. Someone who can read the traffic sees the same. A device in the network can use up all connections, and then the page does not work. A website can also hold some places for events, because a browser does not say where a plain read comes from. It cannot read them, and a browser opens only a few connections to one server. The music goes on in both cases.

### File with the queue

The program keeps the queue in `~/.local/state/dlna-ctl/queue`, or in a file that the user names.

- The file shows what someone listens to, and the address of the media server. Its mode is 0600, and a new directory gets 0700. `remember_queue = false` turns it off.
- **The file is input like any other.** It has at most 32 MB and 10,000 tracks, and a line that is not valid makes all of it invalid. The program sends nothing to the address in the file, and only compares it. The IDs go to the media server that the user chose, with every character escaped. The URL and the format of a track come only from the reply.
- A device can take the `UDN` of the media server. Then it gets the IDs of the queue. The user chose that device, so it can also show any library.
- The program never overwrites a file that does not start as a queue. It says so, and ends if the user named that file.

## Process hardening

- `#![forbid(unsafe_code)]` in every crate.
- The program never needs root or an extra capability. The README says to run it as a normal user.
- A player writes no file except the log, the queue, and the locks and the socket next to them. `dlna-ctl-web` writes none.

## Fuzz targets

| Target | Milestone | Last run |
|---|---|---|
| `ssdp_response` | M2 | 2026-12-29: 120 s, no crash |
| `description` | M2 | 2026-12-29: 120 s, no crash |
| `soap_response` | M2 | 2026-12-29: 120 s, no crash |
| `didl` | M2 | 2026-12-29: 120 s, no crash |
| `flac` | M2 | 2026-12-29: 120 s, no crash |
| `stream_request` | M2 | 2026-12-29: 120 s, no crash |
| `step` | M3 | 2026-12-29: 120 s, no crash |
| `to_player` | S1 | 2026-12-29: 120 s, no crash |
| `to_client` | S1 | 2026-12-29: 120 s, no crash |

CI runs each one for 60 seconds. `fuzz/seeds/` has a valid example for each. Before a release, each one runs for 120 seconds.

```
cargo +nightly fuzz run didl fuzz/corpus/didl fuzz/seeds/didl -- -max_total_time=120
```

## Risks that remain

No UPnP controller can prevent these:

- Any device on the LAN can control the amp directly. It does not need this program.
- An attacker who takes over the address of a pinned device can pretend to be that device.
- Anyone who can read LAN traffic can see and hear what plays.
- A device that takes over the address of the amp can get the current stream.
- During discovery, a hostile device can use the name of the real amp. Pin both devices in the config to avoid this.

- `dlna-ctl-web` has no password and no encryption, so everyone in the network can use it. See "Web program".

## Not in scope

- A hostile user on the same computer.
- A fault in the amp itself that a valid UPnP command triggers.
- What the amp does with a hostile audio file.
