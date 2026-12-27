# dlna-ctl

[![CI](https://github.com/stuartnelson3/dlna-ctl/actions/workflows/ci.yml/badge.svg)](https://github.com/stuartnelson3/dlna-ctl/actions/workflows/ci.yml)

A small UPnP/DLNA controller for the terminal, written in Rust.

The goal is to browse a media server, queue some albums, and play them on
a network amplifier with no gap between tracks. UPnP has a command for
that, `SetNextAVTransportURI`, but some amplifiers accept it and then do
nothing. So `dlna-ctl` will join the tracks itself and send them to the
amplifier as one stream. It will always show whether the next track
follows without a gap.

It is the companion to [dlna-rs](https://github.com/stuartnelson3/dlna-rs),
a media server with the same approach: the bare minimum, security first,
a limited feature set.

## Status

**Early development. There is no user interface yet.** The library can
browse a media server, keep a queue and play it. A test program without a
user interface, [`headless.rs`](crates/dlna-ctl-core/examples/headless.rs),
plays an album with it. The terminal program comes next.

The target amplifier is an Argon Audio SA2. It does not play without gaps
through `SetNextAVTransportURI`: it accepts the next track, and stops at
the end of the current one. So `dlna-ctl` joins the FLAC files of an album
into one stream, and that plays without a gap. See
[`docs/SA2.md`](docs/SA2.md) for what the amplifier does, and
[`docs/PLAN.md`](docs/PLAN.md) for the milestones.

## What it will do

- Find media servers and renderers with SSDP, or use fixed addresses from
  a config file.
- Browse the library, one page at a time.
- Keep a queue: add a track or a whole container, remove, clear, jump.
- Play, pause, stop, next, previous, seek and volume.
- Play FLAC tracks without gaps, if they have the same sample rate, bit
  depth and number of channels. Tracks of one album usually do.
- Play other files too, such as MP3, with a gap between tracks. Say in
  words when there will be a gap, and why.
- Show the current track with its length and a progress bar.
- Show the format, bitrate, sample rate and bit depth of the source file,
  when the server gives them. The amplifier can still convert the audio,
  so this is not a claim about its output.

## What it will not do

No search, saved playlists, shuffle, repeat or cover art. No Chromecast,
AirPlay or OpenHome. No decoding or transcoding: to join FLAC files,
`dlna-ctl` changes frame headers and checksums, and never the audio data.
No IPv6.

## Security

UPnP has no authentication and no encryption, and this program cannot add
them. Any device on your network can control the amplifier directly, with
or without `dlna-ctl`. Use it on a network that you trust.

The design treats every reply from the network as hostile, including the
audio files. The program will talk only to private IPv4 addresses. When a
joined stream starts, it will open one TCP port that answers only the
amplifier. It will close the port again as soon as the amplifier plays.
If you use a firewall, it must allow that connection. The program will
never need root, so run it as a normal user.
[`docs/THREAT_MODEL.md`](docs/THREAT_MODEL.md) lists each control and
whether it is built yet.

## Quitting

When you quit, the music will stop. The same happens when you close the
terminal window. If another app controls the amplifier at that moment,
`dlna-ctl` will leave it alone. To keep an album going without the
window, run `dlna-ctl` inside tmux and detach.

The music goes through your computer, so the computer must stay awake. If
the program crashes or is killed by force, a joined stream ends after
about 15 seconds. Other files play to the end of the current track.

## Building from source

```
cargo build --release
```

Development happens on Linux. CI also builds and tests on macOS, but
nobody has tried it there with a real amplifier. Windows is untested.

This needs Rust 1.90 or later. There is no release yet, and the binary
does nothing useful so far.

The code is three crates, so that another frontend can reuse everything
below the terminal UI:

- `dlna-ctl`: the terminal UI.
- `dlna-ctl-core`: the queue, the playback decisions and the API for a
  frontend.
- `dlna-ctl-upnp`: discovery, SOAP and the UPnP services.

## Docs

- [`docs/PLAN.md`](docs/PLAN.md): the milestones, with tasks and exit
  criteria.
- [`docs/DESIGN.md`](docs/DESIGN.md): how the player joins the tracks and
  decides what to do.
- [`docs/SA2.md`](docs/SA2.md): what the target amplifier really does.
- [`docs/THREAT_MODEL.md`](docs/THREAT_MODEL.md): what can go wrong on a
  hostile network, and what stops it.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE),
your choice. That is the standard for Rust projects.
