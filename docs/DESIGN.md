# Design: the player

This document describes `step`, the pure function in `dlna-ctl-core` that makes every playback decision. Nothing here is built yet. M3 builds it, and the M1 results can change the constants and the assumptions below.

## Shape

```rust
fn step(state: PlayerState, input: Input) -> (PlayerState, Vec<Effect>) {
    let state = observe(state, input);   // what do we now know and want?
    next_effect(state)                   // what single request follows, if any?
}
```

`step` does no I/O, reads no clock and is not async. A driver runs each effect and feeds its result back in as an `Input`.

| Input | Content |
|---|---|
| `Tick` | The current time, as a `Duration` since the controller started |
| `Command` | One user action |
| `Polled` | Transport state, `TrackURI`, position and duration, each optional |
| `Done` | The result of any other effect: success, UPnP fault with its code, or no usable reply |

### One request to the amp at a time

`next_effect` returns nothing while a request is in flight. Three things follow:

- Effects reach the amp in order.
- Two polls never overlap.
- A poll result never predates a command that was sent after it.

Browse requests go to the media server, not the amp. They use a separate path, so the library never waits for the amp.

Every effect returns exactly one result, including on timeout. Each track start increases a generation number, and each effect carries it. A result from an old generation frees the request slot and has no other effect. **It must still free the slot, or the player hangs.**

When the slot is free, `next_effect` picks the first of these that applies:

1. Stop
2. Start a track (`SetUri`, then `Play`)
3. Pause or resume
4. Seek
5. Volume
6. Arm the next track (`SetNext`)
7. Poll, if one is due

A poll is due one second after the last one while a track plays or starts, and five seconds after it otherwise.

## State

Each field holds one fact. No field can be worked out from the others.

| Field | Meaning |
|---|---|
| `now` | Time from the last `Tick`. The driver ticks every 250 ms |
| `queue` | The entries, each with its own `EntryId`, and a cursor |
| `current` | A copy of the playing track |
| `phase` | `Idle`, `Starting`, `Following`, `Stopped` or `Detached` |
| `link` | `Online` or `Offline { retry_at }` |
| `maybe_next` | Every URI that the amp might move to by itself |
| `old_uri` | The URI of the track before the last advance, if the amp may still report it |
| `gapless` | `NotArmed`, `Armed(EntryId)`, `Unavailable` or `NotHonoured`. If the armed entry is not the next one in the queue, arm again |
| `last_position` | The last real position. Never an estimate |
| `wanted` | The user action that waits for the request slot |
| `in_flight` | The current request |
| `generation` | The count of track starts |

| Phase | Meaning |
|---|---|
| `Idle` | We have put nothing on the amp |
| `Starting` | We sent a track and wait for the first `PLAYING` |
| `Following` | Our track plays or is paused |
| `Stopped` | Our track is on the amp but does not play |
| `Detached` | Another app uses the amp |

`link` is separate from `phase` because the amp can go away in any phase. When it returns, the phase still says what we expected of it.

### The queue

The cursor has two forms:

- `At(i)`: entry `i` is the current track. The next track is `i + 1`. Invariant: `i < len`.
- `Before(i)`: the current track is not in the queue. The next track is `i`. Invariant: `i <= len`.

`current` is a copy, so the queue can change without an effect on the sound:

- **Remove the playing track:** the cursor becomes `Before(i)`. The track plays to its end, and the one that followed it plays next.
- **Clear the queue:** the cursor becomes `Before(0)`. The track plays to its end. A track added in the meantime plays next.

The frontend removes and jumps by `EntryId`, not by index. The amp can advance between a key press and the command, and an index would then name the wrong track.

### What the amp might play next

`maybe_next` is a set, not one value. A `SetNext` that times out may still have worked. The amp can then move to the old track or to the new one, and neither is a takeover by another app.

- When we send `SetNext`, its URI joins the set.
- When the amp confirms it, the set becomes that one URI.
- An advance or a new `SetUri` empties the set.

The set holds at most eight URIs and drops the oldest. If the amp then plays a dropped one, the result is `Detached`, which sends nothing.

## How to read a poll

A **known** URI is the current one, `old_uri`, or one in `maybe_next`. In `Following`, use the first rule that applies:

1. **The state is `TRANSITIONING`.** Decide nothing.
2. **`TrackURI` is present and not known.** Another app took over. Go to `Detached`.
3. **The state is `STOPPED`.**
   - If the last position was near the end, the track ended. Start the next track. If one was armed, set `gapless` to `NotHonoured`. If there is no next track, go to `Idle`.
   - Otherwise someone stopped the amp. Go to `Stopped`. If `TrackURI` is in `maybe_next`, move the cursor first.
4. **`TrackURI` is in `maybe_next` and is not the current URI.** The amp advanced.
5. **A track is armed, and the position went from near the end to near zero.** The amp advanced. This rule needs `TrackURI` to be the current URI, `old_uri` or missing.
6. **Anything else.** Store the position, and note whether the amp plays or is paused.

Rule 5 covers two cases with one test: the amp that never updates `TrackURI`, and the same track queued twice.

After an advance, move the cursor and arm the next track. **Do not send `SetUri` or `Play`**, because that creates the gap. There is one exception. If the amp moved to a track that is no longer the next one, start the right track, or send `Stop` if there is none.

In the other phases:

- **`Starting`:** ignore the poll until the state is `PLAYING` and `TrackURI` is ours or missing. After 20 s without that, report an error and go to `Stopped`.
- **`Stopped`:** if the amp plays our URI, go to `Following`. If it plays an unknown URI, go to `Detached`.
- **`Idle` and `Detached`:** show what the amp reports. Change nothing.

### Constants

M1 measures the real values. Change them there, not in the rules.

| Constant | Value | Reason |
|---|---|---|
| Near the end | 3 s before the duration | Allows for two slow polls |
| Near zero | under 5 s | Allows for a late first poll of the new track |
| Settle time | 3 s | How long the amp may report an old state |
| Start limit | 20 s | Longest wait for the first `PLAYING`. The SA2 needed 9.5 s |

Use the duration that the amp reports. If it reports none, use the one from the DIDL.

## Traps

Each of these is a way for a simpler design to fail. Each one needs a test.

- **`TrackURI` never changes.** After an advance by rule 5, the amp still reports the first URI. Without `old_uri`, rule 2 would treat our own track as a takeover. After rule 5, keep `old_uri` until `TrackURI` changes. After rule 4, keep it for the settle time.
- **The amp reports an old state after a command.** For the settle time after `Stop`, `Pause` or `Play`, ignore a transport state that disagrees with the command.
- **A seek looks like an advance.** A seek from near the end to the start matches rule 5. After a seek, clear `last_position`, and turn rule 5 off until the amp reports a position near the target.
- **An old key press arrives late.** When the amp goes offline, drop every user action that waits. A volume press must not take effect minutes later.
- **The reply to `Play` is lost.** We go offline and to `Stopped`, but the amp plays. The `Stopped` rule above finds this at the next good poll. It also covers a resume from another remote.
- **An old result keeps the slot.** See "One request to the amp at a time".

## The cases in section 4.2 of the brief

| Case | Result |
|---|---|
| Amp reports the armed URI | Rule 4 |
| `TrackURI` never updates | Rule 5, then `old_uri` |
| Same track twice in a row | Rule 5 |
| `SetNext` returns a fault | `Unavailable` for this track. The next track starts when this one stops. Try to arm again after each track change |
| Armed, but the amp stops at the end | Rule 3. `NotHonoured` stays visible until an advance works. Continue to arm later tracks |
| The queue changes while a track is armed | Arm the new next track, or send an empty next URI. If the amp rejects that, the old URI stays in `maybe_next`, and an advance to it leads to `Stop` |
| Seek | Clears the armed state, so `next_effect` arms again. The old URI stays in `maybe_next` |
| Unknown `TrackURI` | Rule 2. Slow polls continue |
| Stop in the middle of a track | Rule 3 |
| Fault 701 or 705 after `SetUri` | Three retries, 500 ms apart, then an error in the snapshot |
| Amp is unreachable | `Offline`. Poll again after 1, 2, 4, and so on up to 30 s. The next good poll goes through the rules above |
| Missing, `NOT_IMPLEMENTED` or zero value | `None`. Rules 3 and 5 cannot find an end without a duration |

A zero position is a real value at the start of a track. Only a zero duration becomes `None`.

## User actions

- **Any other fault on `SetUri`:** report it and go to `Stopped`. Do not skip to the next track, because a server fault would then run through the whole queue.
- **While `Detached`:** play, jump, next, previous and replace take the amp back. Volume works. Stop, pause and seek do nothing, because they would act on another app's music.
- **While offline:** changes to the queue work. Everything else is refused, with a reason in the snapshot.
- **Several seeks before a reply:** each adds to the last target, and one request goes out.

### Quit

Quit stops the music. The amp holds at most the current track and the next one, and the queue is only in this program. So two requests are enough: `Stop`, then an empty next URI.

1. `Shutdown` drops every waiting user action. `step` accepts no command after it, and does not poll or arm.
2. If the phase is `Starting` or `Following`, send `Stop`. A paused track counts as `Following`.
3. If `maybe_next` is not empty, send the empty next URI. If the amp rejects it, continue.
4. Report that the player is done. The driver then ends its thread.

- **In `Detached`, send nothing.** The music belongs to another app.
- **When offline, try once.** The amp may be back.
- **The driver allows 2 seconds in total.** It drops a poll that is in flight, because a poll changes nothing. It lets any other request finish first, so that a late `Play` cannot follow the `Stop`.
- **The result is a typed value:** stopped, nothing to stop, or not confirmed. The frontend shows the last one after it restores the terminal.

A crash, a forced kill or a lost network sends nothing. The amp then plays the current track and the armed one.

The frontend calls this for the quit key, and for `SIGTERM`, `SIGINT` and `SIGHUP`. A closed terminal sends `SIGHUP`.

### Volume

The amp drives speakers directly, so a wrong value is loud.

- One key press sends one read, then one write. Presses made during that pair are ignored. A held key cannot build up a jump.
- `+` never lowers the volume. It does nothing at or above the limit.
- If the read fails, there is no write. A failed write is not sent again.

## Source format

`SourceFormat` holds the file type, the bitrate, the sample rate and the bit depth from the DIDL `<res>` element. Each is optional. The bitrate is in bits per second. UPnP sends bytes per second, and the protocol crate converts it. It travels with the track into the snapshot, and `step` never reads it.

It describes the file on the server. The amp may resample, so no name and no text may call it the output format.

## Assumptions

Each of these is a choice. Correct it here if it is wrong.

- **No known duration:** `step` cannot tell an ended track from a stopped one, so it treats the stop as a user stop. Without gapless playback, the queue halts there. The brief forbids a guess.
- **Someone stops the amp in the last 3 s of a track:** `step` starts the next track.
- **Previous** always goes to the previous track. On the first track, it restarts that track.
- **Play after the queue ended** starts the first track that did not play yet. If there is none, it starts the queue again.
- **Add to an empty queue** does not start playback.
- **`TrackURI` is compared byte for byte.** M1 checks that the amp returns our URI unchanged.
- **Another app takes over less than a second before a quit:** `step` does not know yet, so `Stop` stops that app's music.
- **A track shorter than a poll interval** can play and end between two polls. The player can then lose its place and go to `Stopped`.

## Tests

- One test for each row of the table above, one for each trap, and one for each phase at quit.
- Property tests and a fuzz target with random sequences of inputs.

The random tests check these invariants:

- `step` never panics.
- The cursor is valid.
- At most one request is in flight.
- After an advance to the wanted track, `step` does not send `SetUri` or `Play` until a user action or the end of a track.
- Each volume write follows one key press.
- While `Detached`, only a user action causes an effect other than a poll.
- After `Shutdown`, the only effects are at most one `Stop` and one empty `SetNext`, and the player always reaches its end.
