# Design: the player

This document describes how the player gives the amp music without gaps, and how it decides what to do. The stream is in `dlna-ctl-upnp`. `step` is in `player.rs` of `dlna-ctl-core`. [The protocol](#the-protocol) and [the web program](#the-web-program) are at the end.

One program is the player: `dlna-ctl` alone in a terminal, or `dlna-ctld`. Everything else is a client of its socket, also the terminal UI and the media controls inside `dlna-ctl`. So all of them see the same queue, and none of them has a rule of its own.

```
browsers ── HTTP ── dlna-ctl-web ──┐
dlna-ctl, other terminals, SSH ────┼── socket ── player ── UPnP and one stream ── amp
dlna-ctl status, scripts, agents ──┘               └────── UPnP and files ─────── media server
```

## Why a stream

`SetNextAVTransportURI` does not work on the SA2. The amp accepts the next track and never plays it. `docs/SA2.md` has the eight runs.

The amp plays one long file without a problem. So the player joins the tracks itself, and sends them to the amp as one FLAC stream. The amp sees one track that has no known length. It decodes the audio, as it does for a file.

This needs a listening port, because the amp gets its audio over HTTP. `docs/THREAT_MODEL.md` has the rules for that port.

### Two ways to play a track

| | Joined | Direct |
|---|---|---|
| For | FLAC | Everything else |
| The amp gets the audio from | `dlna-ctl` | The media server |
| At the end | The next track follows without a gap, if its format matches | The amp stops. The next track starts after a gap |
| Skip and seek | The stream goes on at the new place, without silence | The amp's own `Seek`. A skip needs a new start |

A single FLAC track is also a joined stream, because a second track can follow later.

Two tracks match if their sample rate, bit depth and number of channels are the same. Tracks of one gapless album always match. If two tracks do not match, the stream ends after the first one.

MP3 and AAC files have some silence at both ends of each track. To remove it exactly, a program must decode the audio, and this one does not.

## Joining FLAC

The joiner is a pure part: bytes in, bytes out. It does not decode audio.

A FLAC file has a header and then frames. Each frame has its own small header with a number, a checksum of that header (CRC-8), and a checksum of the whole frame (CRC-16). Two files cannot simply follow each other. The reference decoder stops at the second header.

For each stream, the joiner writes one header. For each frame, it does this:

1. Find where the frame ends. A frame has no length field. It ends where its CRC-16 is correct and a header of the same file follows, or where the file ends. The header must have the same format or the next number.
2. Replace the frame number with the number of its first sample in the whole stream.
3. Mark the frame as one with a variable block size. The last frame of a track is shorter than the others, and only this form allows that in the middle of a stream.
4. Write both checksums again.

The audio data in the frame does not change. The new header gives no length and no MD5 value, because neither is known.

An experiment proved this on two real tracks. Two decoders gave exactly the samples of the original files, and the SA2 played the result.

Cases that need a test:

- A frame number that needs more bytes than before
- A last frame with fewer than 16 samples. FLAC allows it only at the end of a stream. The joiner keeps it, because a decoder would be needed to change it. The `flac` program, `ffmpeg` and the SA2 all play it correctly in the middle
- A file that already has variable block sizes
- Audio data that looks like a frame header
- Data after the last frame, such as an old tag or zeros: drop it. Other data of up to 1 KB is dropped too, if the file says how many samples it has, and the frame has the last one. A real file had 32 such bytes
- A frame whose format differs from the header of its file: refuse it
- A file that is cut off: keep each complete frame, then report the error
- A file that is not FLAC, whatever the server says: play it direct

## The stream

A **segment** is one track in a stream. It has the `EntryId`, a copy of the track, and the time in the stream at which it starts. The start comes from the samples that were sent, not from the length that the server gives.

The amp reports one position for the whole stream. A pure function turns that into a track and a position in the track:

```rust
fn place_at(&self, position: Duration) -> Option<Place>   // on Stream
```

So a track change needs no signal from the amp, and the same track twice in a row is not a special case.

### How far ahead to send

The SA2 takes audio as fast as it can: 53 seconds of it in 7 seconds. All of that would play before a change to the queue. So the player sends only what the amp needs soon. This is the reserve, and `pacing.rs` decides on it:

| When | Reserve |
|---|---|
| The amp plays | 4 s, and 8 bytes for each hertz of the sample rate |
| The stream starts | 6 s, and the same number of bytes |
| The amp does not play after 10 s | 15 s, because it can be waiting for more |
| An amp ran dry in the middle of a stream | 15 s, until the program ends |

- **The reserve has a size in bytes**, because the SA2 seems to count compressed data. In loud music, 4 to 5 s are enough. A quiet passage needs more, and silence gets the limit of 15 s.
- **The amp reports whole seconds.** So the player keeps the report that puts the sound furthest ahead, and moves on from there with the time. A report that is more than 1.5 s behind means that the sound stood still, and replaces it.
- **The estimate controls only the amount of audio.** It never moves the queue, and the snapshot does not show it. It also moves while the amp fills its buffer, because the SA2 then waits for new audio.
- **The price is less protection from a bad network.** A break of some seconds now interrupts the music, and the SA2 then needs about 4 s to go on.

### A change inside the stream

A new stream costs 4 to 7 seconds of silence on the SA2. So a jump, next, previous or seek stays in the running stream if it can. The old track plays on until the new one arrives. That takes as long as the reserve, and some tenths of a second to open the track.

1. `step` moves the cursor of the queue at once, and waits 300 ms for the next key press. The last one counts.
2. It gives the feeder a `GoOn` order with a number. No request goes to the amp.
3. The feeder opens the new track and reads its first frame. Meanwhile, the old track flows.
4. If the format matches, the new track follows at the next frame. The feeder answers `WentOn` with the segment. Without a match, it answers `CannotGoOn`.
5. The sound reaches the segment, and `place_at` finds the new track.

Until then, the snapshot shows the old track as the current one, and the new one as `coming`.

These cases need a new stream, as at a start:

- The new track is not FLAC, or has another format.
- The feeder cannot open the new track. The new stream then reports the reason.
- The stream was already sent to its end.
- More than 7 s of audio are on the amp. This happens in very quiet music, and after the amp ran dry once.
- The amp gives no position.
- The stream did not start to play yet.

### Pause and resume

A pause of a joined stream sends `Stop` and closes the stream. The player keeps the track and the last reported position in it. A resume starts a new stream at that place. A pause inside the stream is not possible, because the SA2 stops at a long silence.

The SA2 drops the audio that it has when it pauses. A joined stream would then go on 14 s later in the music. See `docs/SA2.md`. A new stream also makes a long pause the same as a short one, because no connection stays open.

- Resume takes as long as any start, 4 to 8 seconds on the SA2.
- The amp reports whole seconds, so up to two seconds of the music can play again. Nothing is left out.

A direct track uses `Pause` and `Play` of the amp. The amp reads it from the media server and can ask for the rest of the file. The SA2 went on after 3.5 s.

### When to choose the next track

The feeder is the part that gets a track from the media server, joins it and sends it. When it has sent the last frame of a track, it asks `step` for the next one. That is one reserve before the change, often 4 to 5 seconds. Until then, every change to the queue is free.

`step` answers with the next track, or with the end of the stream. If the feeder finds that a track does not match, it says so, and the stream ends there.

### Requests from the amp

- **The SA2 opens each URL twice.** It drops the first connection after a moment. Each request gets the stream from its start, and the newest one wins.
- **The port is open only in the phase `Starting`.** A later request would start the music again from the beginning. Until the port closes, keep all audio of the stream, because a second request needs its start.
- **The stream has no length.** The reply uses HTTP 1.0, where the end of the connection is the end of the stream. The other way is to send it in chunks. No test showed that the SA2 accepts that.

### Requests to the media server

The feeder reads a track only as fast as it sends it, so a connection can stay open for minutes. If the connection breaks, ask for the rest with a `Range` header, after one second. Do this at most three times in a row without new data. A limit for the whole track would be wrong, because a server can close each slow connection after a while.

If the server cannot send only the rest, or if the length of the file changed, report an error.

### The media server is away

A short restart of the media server makes no gap. The retries above get the rest of the track while the amp plays its reserve. A longer one makes a gap, but the music can go on by itself after it. These errors count as an outage: no connection after the retries above, and the status 503. `dlna-rs` answers 503 until its first scan ends. All other errors are final.

1. The stream ends at the last frame that arrived, and the amp plays to that place.
2. The player sends `Stop`. The phase is `Starting` at that place, with an `outage`. The snapshot shows `Waiting`.
3. Every 2 s, the feeder tries to open the track there. It tells the URL of the port only when it has the first audio. So the amp gets no request during the wait.
4. The server is back, and the start goes on like any other.

- **The wait ends after 2 minutes**, with the error of the last outage. Music that begins much later would be a surprise. Each new outage gets its own 2 minutes.
- **The user can end it.** Stop, pause and a choice of another track work as in any `Starting`. Another track gets its own try at once.
- **The polls go on.** If another app plays in the meantime, the phase becomes `Detached`. If the amp does not answer, it becomes `Paused` at the same place.
- **A start waits too**, and so does the next track of a stream.
- **Only joined streams wait.** The amp reads a direct track by itself, so nobody knows why it stopped.
- The player does not keep the old stream open instead. Nobody measured how long the SA2 waits for audio, and a new stream works on every amp.

To start inside a track, `flac_track.rs` searches for the place. FLAC does not have the same number of bytes for each second, but each frame has a number.

1. Guess the byte from the size and the length of the file. Aim two seconds before the target.
2. Read 256 KB there with a `Range` request, and find the first whole frame. Its two checksums must be right, and the header of the next frame must follow.
3. If the frame is after the target, or more than four seconds before it, guess again. After three guesses, take the middle of what is left. Stop after ten guesses or three seconds.
4. Read from the best frame before the target, and drop the frames up to it.

If there is no such frame, read the file from its start. This is also the way for the first ten seconds, for a server without `Range`, and for a file that does not give its length.

On the test server, a start at 5 minutes in a 24-bit/192 kHz track took about 0.4 s. From the start of the file, it took 1.9 s.

## `step`

```rust
fn step(state: PlayerState, now: Duration, input: Input) -> (PlayerState, Vec<Effect>) {
    let state = observe(state, input);   // what do we now know and want?
    next_effect(state)                   // what follows, if anything?
}
```

`now` is the time since the program started. `step` does no I/O, reads no clock and is not async. A driver runs each effect and feeds its result back in as an `Input`.

| Input | Content |
|---|---|
| `Tick` | Only the time changed. The driver sends one every 250 ms |
| `Command` | One user action |
| `Done` | The result of one request to the amp: what it said, a UPnP fault with its code, or no usable reply. A poll gives the transport state, `TrackURI`, position and duration, each optional |
| `Stream` | News from the feeder: the amp opened the stream, a track is sent, a track does not match, a change is in the stream or is not possible, or the media server failed |

### One request to the amp at a time

`next_effect` sends no request to the amp while one is in flight. Three things follow:

- Effects reach the amp in order.
- Two polls never overlap.
- A poll result never predates a command that was sent after it.

Browse requests and the stream use their own connections. The library and the music never wait for a poll.

Every request returns exactly one result, including on timeout. Each stream has a generation number, and each effect and each `Stream` input carries it. A result from an old generation frees the request slot and has no other effect. **It must still free the slot, or the player hangs.**

When the slot is free, `next_effect` picks the first of these that applies:

1. Stop
2. Start a stream: `Stop` if the amp plays, then the check of the volume, then `SetUri`, then `Play`
3. Pause or resume, for a direct track. For a joined stream, a pause is a stop and a resume is a start
4. Seek, for a direct track
5. Volume
6. Poll, if one is due

A poll is due one second after the last one while a track plays or starts, and two seconds after it otherwise.

### State

Each field holds one fact. No field can be worked out from the others.

| Field | Meaning |
|---|---|
| `now` | The time of this step |
| `queue` | The entries, each with its own `EntryId`, and a cursor |
| `stream` | The segments, whether it is joined or direct, and whether it is complete. Or nothing |
| `phase` | `Idle`, `Starting`, `Following`, `Stopping`, `Paused`, `Stopped` or `Detached`. It holds what only that phase needs, such as the stream |
| `transport` | What the amp does: its last report, or a command that it accepted since then. If it plays, a new start sends `Stop` first |
| `link` | `Online` or `Offline { retry_at }` |
| `last_position` | The last real position in the stream, and when it arrived. Never an estimate |
| `wanted` | The user action that waits for the request slot |
| `in_flight` | The current request |
| `generation` | The count of streams |

The current track is not a field. `place_at` finds it from `stream` and `last_position`. A change inside the stream belongs to the phase `Following`. The number of a change plays the same part as the generation of a stream: an old answer has no effect on a newer wish.

| Phase | Meaning |
|---|---|
| `Idle` | We have put nothing on the amp |
| `Starting` | We sent a stream and wait for the first `PLAYING`. With an `outage`, it first waits for the media server |
| `Following` | Our stream plays, or our direct track is on pause |
| `Stopping` | The amp must stop, and then another phase follows |
| `Paused` | We stopped our joined stream, and know where to go on |
| `Stopped` | Our track is known but does not play |
| `Detached` | Another app uses the amp |

`link` is separate from `phase` because the amp can go away in any phase. When it returns, the phase still says what we expected of it.

The port is open only in `Starting`, and only for a joined stream. The connection of the amp stays open in `Following`.

### The queue

The cursor has two forms:

- `At(i)`: entry `i` is the current track. The next track is `i + 1`. Invariant: `i < len`.
- `Before(i)`: the current track is not in the queue. The next track is `i`. Invariant: `i <= len`.

A segment shares its track with the queue, so the queue can change without an effect on the sound:

- **Remove the playing track:** the next one starts, with a new stream. If there is none, the music stops.
- **Remove the track that is on pause:** the next one becomes the current one, and nothing plays before the user says so.
- **Play next:** the new tracks go directly after the current track, so the last key press plays first. During a skip, the current track is the one that comes.
- **Move a track:** it changes places with the one above or below. If it is the current track, the cursor moves with it.
- **Clear the queue:** the music stops.
- **When the amp does not answer**, the player refuses to remove the playing track or to clear the queue while music plays. Otherwise the list and the sound would not agree. It removes the other tracks as usual.
- **When another app has the amp**, the queue changes, and the player sends nothing.

The frontend removes, moves and jumps by `EntryId`, not by index. The track can change between a key press and the command, and an index would then name the wrong track. The selection in the queue also belongs to an `EntryId`, so it stays on a track that moves.

**When the next track is already sent**, a change to the queue cannot take it back. The current track then plays to its end. When the amp reaches the wrong track, start a new stream with the right one, or stop if there is none. Up to one second of the wrong track can be heard.

### How to read a poll

In `Following`, use the first rule that applies:

1. **`TrackURI` is present and is not the URL of our stream.** Another app took over. Go to `Detached`. This is the first rule, so that nothing we send stops the music of that app.
2. **The stream is over.** This is so if all of these are true:
   - The stream is complete.
   - The state is not `PLAYING`.
   - The last position was near the end.
   - Since that position, the rest of the audio had time to play, and one second more.

   Start a stream with the next track. If there is none, send `Stop` and go to `Idle`. A long stream never gives `STOPPED` on the SA2, so do not wait for it.
3. **The state is `STOPPED`.**
   - If the stream is complete and the last position was near its end, wait for rule 2.
   - Otherwise someone stopped the amp. Go to `Stopped`.
4. **The state is `TRANSITIONING`.** Decide nothing.
5. **The state is `PAUSED_PLAYBACK` and the stream is joined.** Another remote paused it, or the amp gave up after it got no audio. The amp cannot go on by itself. Send `Stop`, close the stream and go to `Paused`.
6. **Anything else.** Note whether the amp plays or is paused. Store the position only if it plays, because the SA2 reports a wrong one at the end. If `place_at` gives a new track, move the cursor.

**Send no request at a track change inside a stream.** The one exception is a wrong track, as described above.

In the other phases:

- **`Starting`:** ignore the poll until the state is `PLAYING` and `TrackURI` is ours or missing. After 20 s without that, report an error and go to `Stopped`. But if another app plays then, go to `Detached` and send nothing. If the amp never opened the stream, the error says so and names the firewall, because that is the likely cause.
- **`Stopping`:** if another app took over, go to `Detached` and send nothing.
- **`Stopped`:** if the amp plays the URL of our direct track, go to `Following`. If it plays an unknown URL, go to `Detached`.
- **`Paused`:** change nothing, also if another app plays. Our place in the track is worth more than that news, and nothing goes to the amp until the user wants it.
- **`Idle` and `Detached`:** show what the amp reports. Change nothing.

### Constants

`docs/SA2.md` has the measured values. Change them there first.

| Constant | Value | Reason |
|---|---|---|
| Reserve | See "How far ahead to send" | The SA2 ran dry with 2.6 s at 44.1 kHz, and with 4 s at 192 kHz |
| Near the end | 7 s | The SA2 leaves `PLAYING` up to 3.6 s before the end. The rest is for a position in whole seconds, and for two slow polls |
| Settle time | 3 s | How long the amp may report an old state |
| Start limit | 20 s | Longest wait for the first `PLAYING`. The SA2 needed 3.8 to 9.5 s |

The end of a joined stream comes from the samples that were sent. The end of a direct track comes from the amp, or from the DIDL if the amp reports none.

## Traps

Each of these is a way for a simpler design to fail. Each one needs a test.

- **The amp reports an old state after a command.** For the settle time after `Stop`, `Pause` or `Play`, ignore a transport state that disagrees with the command.
- **The amp waits for audio, and the player waits for `PLAYING`.** The limit must move in `TRANSITIONING` too, or both wait forever.
- **An old position belongs to an old stream.** Each new stream starts at zero. Clear `last_position` at each start, or `place_at` names the wrong track.
- **An old key press arrives late.** When the amp goes offline, drop every user action that waits. A volume press must not take effect minutes later.
- **The amp is offline, but the music plays.** Polls can fail while the stream works. Continue to send.
- **A track cannot be read any further.** The stream is then complete, but too short. In an outage, wait for the media server. After every other fault, go to `Stopped` with an error. Do not start the next track, because the fault would then run through the whole queue. A FLAC file without any audio counts as such a fault.
- **An old result keeps the slot.** See "One request to the amp at a time".

## Cases

| Case | Result |
|---|---|
| The next track matches | It joins the stream. No request to the amp |
| The next track does not match, or is not FLAC | The stream ends. The next track starts after a gap. The snapshot says this before it happens |
| Same track twice in a row | Two segments with their own `EntryId` |
| The queue changes before the next track is sent | The change is free |
| The queue changes after the next track is sent | The current track plays to its end, then a new stream starts |
| A track is added after the last one is sent | The stream already ended, so there is a gap |
| Jump, next, previous, or seek in a joined stream | The stream goes on there. See "A change inside the stream" for the cases that need a new one |
| The stream ends, or a track fails, while a change is on its way | A new stream at the place that the user wants |
| The next track of the stream begins while a change is on its way | It plays until the change arrives. The cursor does not move |
| The amp opens the stream twice | Each request gets the stream from its start. The newest one wins |
| The amp never opens the stream | An error that names the firewall. It also says to try again in two minutes, because the SA2 can refuse a stream after a lost connection |
| This computer loses the network | The amp plays the reserve, often 4 to 5 seconds. Then rule 3 or 5 applies, and a resume starts a new stream |
| The media server closes the connection | Ask for the rest. After three retries in a row without new data, the player waits for the server |
| The media server restarts | The amp plays what arrived. The music goes on at the same place when the server is back, for up to 2 minutes |
| Unknown `TrackURI` | Rule 1. Close the stream. Slow polls continue |
| Stop in the middle of a track | Rule 3. Close the stream |
| Another remote pauses a joined stream | Rule 5. Only our resume can go on |
| Fault 701 or 705 after `SetUri`, `Play` or `Pause` | Three retries, 500 ms apart, then an error in the snapshot |
| Amp is unreachable | `Offline`. Poll again after 1, 2, 4, and so on up to 30 s. The next good poll goes through the rules above |
| The user wants something while the amp is unreachable | The player refuses it, and polls at once, but not more than once a second. The waits then begin again with 1 s, because an amp that was just switched on needs a moment. The refused command is not sent later |
| Missing, `NOT_IMPLEMENTED` or zero duration | `None`. For a direct track, rule 2 then cannot find an end |

A zero position is a real value at the start of a stream. Only a zero duration becomes `None`.

## User actions

- **Any other fault on `SetUri`:** report it and go to `Stopped`. Do not skip to the next track.
- **A stop in the middle that we did not ask for:** go to `Stopped`, and say that the amp stopped early. A lost connection and another remote look the same.
- **Pause and play a direct track in quick succession:** the second command waits until 2.5 s after the first. The screen shows the last wish at once. The SA2 accepts an earlier one and does nothing. See `docs/SA2.md`.
- **Stop just after a `Play`** waits until 0.5 s after it, also at a quit. The SA2 accepts an earlier one, and then plays anyway. See `docs/SA2.md`.
- **Stop after a `Stop` that failed:** send it again, also if we show `Stopped`. The amp can still play a direct track. The same is true for a quit.
- **Add a track while an album is on its way:** the track waits for the album, so that the order is that of the key presses. A clear also drops what is still on its way. So does "play now", because it replaces the queue. If it finds no track, the queue stays as it is, but what was on its way is gone. A saved queue then tries again.
- **Add several objects by their IDs** (`Handle::add_objects`): an ID does not say whether it is a track, so the player asks the server about each one. All of them go in as one change, or none if one cannot be read. The caller gets the result, and the screen shows no error.
- **Next on the last track:** stop. The queue is then over.
- **A skip or a seek in a joined stream** waits 300 ms for the next press, so that a held key is one change and not ten. If the presses are further apart, a short piece of each track can play.
- **Remove the current track, or replace the queue:** the same as a skip. So the old track plays on for some seconds.
- **Pause before a change arrives:** the resume starts at the new place.
- **A seek past the end of a joined track** goes to the next track. This can happen only if the media server gives no duration.
- **A seek in a direct track that did not start yet** does nothing, also after a pause. The amp always starts it at the beginning.
- **Pause while `Starting`:** go to `Paused` at the place where the stream was to start.
- **Play while `Paused`:** start a new stream at that place. A change to the queue in the meantime is free. The paused track goes on also if it is no longer in the queue.
- **Play while `Stopped`:** start the current track again from its beginning.
- **While `Detached`:** play, jump, next, previous and replace take the amp back. Volume works. Stop, pause and seek do nothing, because they would act on another app's music.
- **While offline:** changes to the queue work. Everything else is refused, with a reason in the snapshot.
- **Several seeks before the sound arrives:** each adds to the last target.

### Quit

Quit stops the music.

1. `Shutdown` drops every waiting user action. `step` accepts no command after it, and does not poll.
2. If the phase is `Starting` or `Following`, send `Stop`. In `Paused`, the amp already stopped, so send nothing. The phase becomes `Paused` only when the amp accepts the `Stop`.
3. Close the stream and the port.
4. Report that the player is done. The driver then ends its thread.

- **In `Detached`, send nothing.** The music belongs to another app.
- **When offline, try once.** The amp may be back.
- **The driver allows 2 seconds in total.** It drops a poll that is in flight, because a poll changes nothing. It lets any other request finish first, so that a late `Play` cannot follow the `Stop`.
- **The result is a typed value:** stopped, nothing to stop, or not confirmed. The frontend shows the last one after it restores the terminal.

A crash or a forced kill sends nothing, but it also ends the stream. The amp then plays the audio that it already has, at most 15 seconds and often 4 to 5. A direct track plays to its end.

The frontend calls this for the quit key, and for `SIGTERM`, `SIGINT` and `SIGHUP`. A closed terminal sends `SIGHUP`.

### Volume

The amp drives speakers directly, so a wrong value is loud.

- One key press sends one read, then one write. Presses made during that pair are ignored. A held key cannot build up a jump.
- `+` never lowers the volume. It does nothing at or above the limit.
- The media controls of a desktop ask for a volume and not for a step. The player goes down at once, and up by at most 5 for each request. If several come during a change, the last one counts, because that is where a slider stopped.
- The amp's own range comes from its service description. If there is none, there is no write. If it only did not arrive, the amp counts as offline, and the player tries again. Without this, one lost reply would turn off the check at the start.
- The player also reads the volume every two seconds, because someone can change it at the amp.
- For one second after a change, the player uses its own value, because the SA2 still reports the old one. Without this, a `+` just after a large step down would jump back up.
- If the read fails, there is no write. A failed write is not sent again.

The player also checks the volume by itself. **The check waits until our next sound**, because someone can listen to a record on the same amp. It then comes after a `Stop` and before each other request, so nothing plays at a wrong volume. A renderer without a volume plays as usual.

| Reason for a check | The volume before our next sound |
|---|---|
| The start of the program | `start_volume`, which is 20 if the user says nothing. Never above `max_volume` |
| An outage of the amp | Not louder than before. The SA2 came back with 40 in place of 12, see `docs/SA2.md`. A person can also make it louder during the outage, and then this undoes it |
| 6 hours without our music | Not louder than `start_volume`. A program can run for weeks, and nobody remembers how loud it was the evening before |

- **If our stream is on the amp**, the check comes at once. This is so after an outage in the middle of the music. A direct track on pause counts as ours.
- **If another app plays**, its music stops before the check. Otherwise the check could make that app louder.
- **If two checks wait**, the lower volume counts.
- **A change by the user cancels the check**, and starts the 6 hours again. The user saw the value and chose. A change at the amp itself does not count.
- The 6 hours do not pass while the computer sleeps.

### The queue from the last time

`memory.rs` in `dlna-ctl-server` keeps the queue in a file. It has its own `Handle`, like the service for clients. `saved.rs` in the core has the rules, without I/O.

1. **Write.** It looks at the snapshot once a second, and writes the file if the queue or its cursor changed. A new position alone is written every 30 s. A quit writes the exact position, before the `Stop`.
2. **Read.** At the next start, `Handle::restore` goes into the line of additions, so everything that the user adds comes after it. A clear ends it.
3. **Check the server.** The file has the `UDN` and the address of the media server. One of them must be the same. The `UDN` stays when a server moves, and the address stays when a server makes a new `UDN` at each start. A hash would say nothing more than the `UDN`.
4. **Check each track.** The server must know the ID, and the title or the length must be the same. So a corrected tag does no harm, but an ID that names another file does not count. The format comes from the server, and never from the file.
5. **Go on.** The phase becomes `Paused` at the old place, so nothing goes to the amp before the user says so. A file that is not FLAC starts at its beginning.

- **If the server does not answer or has none of the tracks**, the file stays, and the player tries again. `dlna-rs` is empty until its first scan ends. The tries come every 10 s for 10 minutes, and then each minute. They never end, because a service can wait for a media server that someone repairs.
- **A pause is at least 20 times as long as the try before it.** A try asks for each track. If a server lost a queue of 10,000 tracks, one try needs 10 minutes, and without this rule the server would never rest.
- **A clear or a new track ends the wait**, also between two tries. `Snapshot::clears` shows the clear. Otherwise the old queue could come back hours after someone cleared it.
- **An empty queue does not replace the file**, unless the queue had something or the user cleared it. So a start with another server does not lose the queue. A new queue on the other server does replace it, because there is only one file.
- **One request at a time.** `dlna-rs` needs about 60 ms for one track in a library of 1,000 albums. Two requests at the same time were not faster, and with four the whole took twice as long. Measured on 2026-12-28.
- A lock on `queue.lock` gives the file to one program. A new file takes the place of the old one in one step, so a crash leaves one of them.

## What the snapshot says about the next track

The snapshot has one value for the change to the next track, and the frontend turns it into words:

- It follows without a gap.
- There will be a gap, with the reason: another format, not FLAC, or changed too late.
- There is no next track.

## Source format

`SourceFormat` holds the file type, the bitrate, the sample rate and the bit depth from the DIDL `<res>` element. Each is optional. The bitrate is in bits per second. UPnP sends bytes per second, and the protocol crate converts it. It travels with the track into the snapshot.

It describes the file on the server. The amp may resample, so no name and no text may call it the output format.

`step` uses only the file type, to choose between joined and direct. The feeder compares formats from the FLAC data itself, because the DIDL can be wrong.

## Where the parts are

| Part | Crate | Reason |
|---|---|---|
| FLAC joiner | `dlna-ctl-upnp` | It reads untrusted bytes, and this crate has the lints and the fuzz targets for that |
| Stream server | `dlna-ctl-upnp` | It uses `hyper`, and the core has no HTTP types |
| Segments, `place_at`, the limit, `step` | `dlna-ctl-core` | These are playback decisions |
| Feeder | `dlna-ctl-core` | It gets, joins and sends the tracks of one stream, and asks `step` for the next one |
| Driver | `dlna-ctl-core` | It runs the effects of `step` on its own thread, and sends the results back. It decides nothing |
| `Controller` and `Handle` | `dlna-ctl-core` | The controller starts and ends the player. A handle sends commands and reads snapshots |

A `Handle` is cheap to clone. Two parts of a player have one: the service for all clients (`service.rs`), and the file with the queue (`memory.rs`).

`dlna-ctl` and `dlna-ctld` start and stop a player in `running.rs`, so the order is the same. First the program takes the lock, then the player starts. At the end, the socket closes, then the queue is saved, and then the music stops. The lock goes last, so that the next player finds the file with the queue free. If the player of `dlna-ctld` ends by itself, which only a fault can cause, the program ends with an error. Then the service manager can start it again.

A reply on the socket must tell the truth. So it uses `Handle::settled()`, which gives the snapshot after the player handled all earlier commands of that handle. The amp can still refuse the command after that, and then `status` has the error. A change of the volume waits up to 1 s for the new value, because the amp is the one who knows it.

## The protocol

`dlna-ctl-protocol` has the messages between a player and its clients. Everything that a user sees is a client: the terminal, the media controls of the desktop, and the commands for scripts. See S1 and S2 in `docs/PLAN.md`.

- **One JSON object on each line**, on a connection that stays open. The first message of each side is a hello with the number of the protocol.
- **The core types do not appear in a message.** So the core can change, and old clients still work.
- **A queue comes before the first state that belongs to it**, also when the client asks only once. A client needs only this one rule to show both together. A state has the current track and the next one in full, so most clients do not need the queue.
- **Only the current track has a cover.** A queue of 10,000 entries with the longest texts then fits into 32 MB. A test checks this.
- **Each start of the player is a run with its own name.** The numbers of the entries begin again at 0, so a request that names an entry also names the run.
- **An error is a finished text.** Everything else is typed, and each client chooses its own words. The error of an object also has its ID, because a shell needs another spelling of the ID than a browser.
- **Only one kind of request can take long:** one that needs the library. Everything else must get an answer within the same 30 seconds, so a script does not wait for a dead tunnel.
- **`Text` removes control characters when it reads a message.** So a client is also safe with a broken player.

`Client` is the side of a client. It works over any stream, such as a socket or a pipe in memory.

- A request leaves in the moment of the call, so two calls keep their order. The replies can come in another order.
- **A client that watches must hear something every 30 seconds**, because a dead SSH tunnel looks like a quiet player. The player sends a state every 10 seconds for this. Each piece of a long message counts, so a slow network is no silence.
- A line that is too long ends the connection while it still arrives.
- **`dlna-ctl` up to 0.4.0 never says hello.** It waits 5 seconds for the end of the request, and closes. So a client that gets no hello says that the player is too old.

`Link` in `dlna-ctl` keeps a `Client` for the terminal and the media controls.

- **The player in the same program is no special case.** `standalone.rs` starts it, and the link talks to it through a pipe in memory. Only this module and the question for the devices know the crates of the player. `scripts/check-crate-boundaries.sh` checks this.
- **The user names a socket, or the lock decides.** With a name, the program is only a client. Without one, it tries to take the lock. If it gets the lock, it starts a player. If not, it connects to the one who has it.
- **Everybody reads one value.** It has the last state, the name of the run, and the reason if there is no connection.
- **Without a connection, the link tries again each second.** It never starts a player. The last state stays on the screen, but its position stops. An order from that time has no effect, because the player can be another one after it.
- **An error of an order can be only in its reply.** The terminal shows it until the next order. If the state has the same error, the state decides how long it stays.

`Service` in `dlna-ctl-server` is the side of the player. It has a `Handle`.

- **Requests reach the player in the order in which they arrive.** Then each one waits for its answer on its own, so a slow media server does not hold up a pause.
- **At most 8 requests for the library are in progress for one client.** The next one gets an error at once. At most 64 commands wait for a reply, and the next one stays in the socket.
- **At most 64 additions wait**, and the next one gets an error at once. They have their own places, so a slow media server does not hold up a pause.
- **A reply has the state at the time of writing**, not at the time of the request. So a slow client never gets an old one, and a client that watches misses the states in between.
- All clients share the newest queue as one finished line. Its number counts for the whole player.
- A client that takes nothing for 10 seconds loses its connection.

## The web program

`dlna-ctl-web` is a client of the socket, and has no state of its own. A new version of the page needs a restart of this program only, and the music goes on.

- **One connection to the player is enough for all browsers.** It watches, and it also carries the requests. If it breaks, the program tries again after 1, 2, 4, 8 and then each 10 seconds.
- **`POST /request` has one request of the protocol, without a number.** The reply is the answer of the protocol. An error of the player is an answer too, with the status 200. Other errors have the same form and another status, so the page needs one way to show them.
- **`GET /events` sends `player`, `queue`, `state` and `away`.** The queue comes before the first state that belongs to it. A browser that connects gets everything first, so a connection that breaks loses nothing.
- **A slow browser gets the newest state**, and misses those in between.
- **The page shows what the player says**, and never what someone pressed. All its decisions are pure functions in `files/rules.js`. There is no framework and no build step.
- **The address after `#` names the view**, so the back button works, also after the phone loaded the page again.
- **The arrow goes up, and the back button of the browser goes back.** After a look at the queue, these are different places. Each list knows the lists that someone came through, and the history of the browser keeps them.
- **Additions leave one after the other, and at most two lists are on their way.** A browser has only about six connections to one server, and a pause needs one. The additions that still wait leave when the page closes.
- **A drag on the progress bar belongs to one track.** If the next one starts, the drag does nothing.
- **Only the rows on the screen are in the page**, because a list can have 10,000.
- **A page that nobody sees has no connection.** A browser opens only about six to one server, and a phone stops the page when it sleeps. The page connects again when someone looks at it.
- **The policy of the page names the media server.** If the player was away when the page loaded, the browser blocks the first cover, and the page loads itself again, once.
- **All browsers share the text of one queue.** The state is written for each browser at the moment of sending, because its position moves on.

## Assumptions

Each of these is a choice. Correct it here if it is wrong.

- **The amp reports a position during a stream.** The SA2 does. Without it, the player cannot tell which track plays, and the snapshot shows the first one of the stream.
- **At the end of a stream, every track of it played.** No poll sees a last track that is shorter than the time between two polls.
- **An amp needs a moment to start.** If the first poll after `Play` already says `PLAYING`, this can be the music before ours. `step` believes it after 3 s.
- **A direct track with no known length:** `step` cannot tell an ended track from a stopped one, so it treats the stop as a user stop. The queue halts there. The brief forbids a guess.
- **Someone stops the amp with another remote in the last 7 s of a stream:** `step` starts the next one.
- **Previous** always goes to the previous track. On the first track, it restarts that track.
- **Play after the queue ended** starts the first track that did not play yet. If there is none, it starts the queue again.
- **Add to an empty queue** does not start playback.
- **Play-Fi and AirPlay can use the amp while it reports `STOPPED`.** The player then cannot know, and a new stream can end their music.
- **Another app takes over less than a second before a quit:** `step` does not know yet, so `Stop` stops that app's music.
- **The computer stays awake.** If it sleeps, the music stops.

## Tests

- One test for each case, one for each trap, and one for each phase at quit.
- For the joiner: each case in its section, and a comparison with the samples that a decoder gives.
- Property tests and fuzz targets for `step` and for the joiner.

The random tests of `step` check these invariants:

- `step` never panics.
- The cursor is valid.
- At most one request to the amp is in flight.
- At a change to the wanted track inside a stream, `step` sends nothing to the amp.
- Each volume write has one reason: a key press, the start, an outage, or a long silence.
- While nothing of ours is on the amp, each volume write follows a key press.
- After a start and after an outage, `Play` comes only after a look at the volume.
- While `Detached`, only a user action causes an effect other than a poll.
- The port is open only in `Starting`.
- There is no stream in `Idle`, `Stopped` and `Detached`.
- After `Shutdown`, the only request to the amp is at most one `Stop`, and the player always reaches its end.

The random tests of the joiner check these:

- It never panics, and its memory use has a limit.
- The audio data of each frame is the same as in the source.
- The sample numbers in the output have no holes.
