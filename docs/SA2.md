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

Not tested yet. See M1 in `docs/PLAN.md`.
