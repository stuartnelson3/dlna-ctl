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

Two 16-bit/44.1 kHz FLAC tracks, 2026-12-27. Times are from a poll about every 300 ms.

- `TrackURI` is our URL, byte for byte.
- It took 9.5 s from `Play` to `PLAYING`. First came `STOPPED` for 3 s, then `TRANSITIONING` for 6 s.
- After a seek, the position is the new one at once. The state stayed `PLAYING` for up to 100 ms, then it was `TRANSITIONING` for 4.4 s.
- A next track that was sent in that moment was accepted and shown in `NextURI`. When `PLAYING` came back, `NextURI` was empty, and the amp stopped at the end of the track. So send the next track only after the amp plays again.
- At the end of the last track, the state is `TRANSITIONING` for 2 s, then `STOPPED`. `TrackURI` becomes empty.

### Faults

- An empty next URI is refused with 402, `Invalid Argument`. This was with the amp stopped.
- That fault comes with HTTP status 200, inside a second SOAP envelope.

### Is it gapless?

Not known yet. In the first run the amp lost the next track, as described above. See M1 in `docs/PLAN.md`.
