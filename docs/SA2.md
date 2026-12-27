# What the Argon Audio SA2 does

Facts from the real amplifier, and how each one was found. No addresses, device IDs or titles.

## Read without playback, 2026-12-27

- Discovery finds it with a search for `MediaRenderer:1`.
- Its model name is `Phorus-Renderer`, so the UPnP part comes from the maker of Play-Fi.
- It has `AVTransport:1`, `RenderingControl:1`, `ConnectionManager:1` and a QPlay service that this project does not use.
- It accepts a SOAP header with the name `Soapaction`, in that case.
- When nothing plays, the state is `STOPPED`, `TrackURI` is empty and each time is `00:00:00`.
- `GetMediaInfo` has a `NextURI`, which is empty when nothing plays.

### `Sink`

`GetProtocolInfo` returns these types, each as `http-get:*:<type>:*`:

```
audio/wav
audio/x-wav
audio/mpeg
audio/mp3
audio/aac
audio/ac3
audio/x-flac
audio/flac
audio/vnd.dlna.adts
audio/x-hx-aac-adts
audio/3gpp
audio/mp4
```

This is what the amp says it accepts. It gives no sample rate and no bit depth, so it does not say whether the amp takes 24-bit/192 kHz files. It also does not prove what the amp outputs.

## Playback

Eight runs with 16-bit/44.1 kHz FLAC tracks, 2026-12-27. Times are from a poll about every 300 ms.

### Is it gapless?

**Not with `SetNextAVTransportURI`, in any run.** The amp accepts `SetNextAVTransportURI` and shows the track in `NextURI`. At the end of the current track it clears `NextURI`, goes to `STOPPED`, and never plays the next track.

| Run | Seek | Metadata | Result |
|---|---|---|---|
| 1 | Yes. Next track sent before the amp settled | Full | `NextURI` was empty after the seek. Stopped |
| 2 | Yes. Next track sent 2 s after the amp settled | Full | Stopped |
| 3 | No. Whole track of 33 s | Full | Stopped |
| 4 | No. Whole track of 33 s | Minimal | Stopped |
| 5 | No. Whole track of 33 s | None | 402, but `NextURI` was set. Stopped |
| 6 | No | Minimal | `Next` with a track in `NextURI`: 501, and the first track played on |
| 7 | No. Next track sent before `Play` | Minimal | `NextURI` was empty as soon as playback started. Stopped |
| 8 | No. With a subscription to the events of `AVTransport` | Minimal | The events arrived. Stopped |

In runs 3 to 8, a relay logged each request from the amp to the server. The amp got the whole first file within 3 s, and **never asked for the second file**. So the cause is not the server, the network or the format of the second file.

Not tested: 24-bit/192 kHz, another album, and another UPnP controller.

### How Play-Fi does it

Play-Fi plays the same files without a gap. During that, the server showed this:

- The phone gets the files from the server. The amp never connects to the server.
- The phone gets the second file before the first one ends.
- So the phone sends the audio to the amp with the protocol of Play-Fi. It does not use `SetNextAVTransportURI`.
- The amp reports `STOPPED` for the whole time, also when Play-Fi is on pause. **A UPnP controller cannot see that Play-Fi uses the amp.**
- `TrackURI` was `qplay://12345`, but the QPlay queue was empty afterwards.

### Other facts

- `TrackURI` is our URL, byte for byte.
- It took 5 to 9.5 s from `Play` to `PLAYING`. Before that, the state can be `STOPPED`, `TRANSITIONING` or `PAUSED_PLAYBACK`.
- The amp asks for a file twice. It drops the first request after a moment.
- After a seek, the position is the new one at once. The state stays `PLAYING` for a moment, then it is `TRANSITIONING` for about 4 s.
- At the end of a track, the state is `TRANSITIONING` for about 1.5 s, then `STOPPED`. `TrackURI` becomes empty.

### Faults

- `SetNextAVTransportURI` with empty metadata returns 402, `Invalid Argument`. With a real URL, `NextURI` changed all the same.
- An empty next URI, sent with empty metadata, also returns 402. It is not known whether it clears the next track, because this was only tried when none was set.
- These faults come with HTTP status 200, inside a second SOAP envelope.
