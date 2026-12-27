# dlna-ctl

[![CI](https://github.com/stuartnelson3/dlna-ctl/actions/workflows/ci.yml/badge.svg)](https://github.com/stuartnelson3/dlna-ctl/actions/workflows/ci.yml)

A small UPnP/DLNA controller for the terminal, written in Rust.

The goal is to browse a media server, queue some albums, and play them on
a network amplifier with no gap between tracks. UPnP has a command for
that, `SetNextAVTransportURI`, but controllers and amplifiers do not
always get it right. This project does that one job, and it always shows
whether the next track is ready on the amplifier.

It is the companion to [dlna-rs](https://github.com/stuartnelson3/dlna-rs),
a media server with the same approach: the bare minimum, security first,
a limited feature set.

## Status

**Early development. It does not play anything yet.** The protocol code
is in progress. It can find the devices on the network and browse the
library of a media server, and send playback commands to an amplifier.
The first real milestone is a probe that tests whether the target
amplifier, an Argon Audio SA2, plays without gaps over UPnP. So far it does
not: it accepts the next track, but it stops at the end of the current one. The
plan can change because of this.
The rest of the project depends on that result. See
[`docs/SA2.md`](docs/SA2.md) for what the amplifier does.
See [`docs/PLAN.md`](docs/PLAN.md) for the milestones.

## What it will do

- Find media servers and renderers with SSDP, or use fixed addresses from
  a config file.
- Browse the library, one page at a time.
- Keep a queue: add a track or a whole container, remove, clear, jump.
- Play, pause, stop, next, previous, seek and volume.
- Play without gaps, and say so in words when the amplifier does not
  cooperate.
- Show the current track with its length and a progress bar.
- Show the format, bitrate, sample rate and bit depth of the source file,
  when the server gives them. The amplifier can still convert the audio,
  so this is not a claim about its output.

## What it will not do

No search, saved playlists, shuffle, repeat or cover art. No Chromecast,
AirPlay or OpenHome. No decoding or transcoding: the amplifier fetches
each file from the server by itself. No IPv6.

## Security

UPnP has no authentication and no encryption, and this program cannot add
them. Any device on your network can control the amplifier directly, with
or without `dlna-ctl`. Use it on a network that you trust.

The design treats every reply from the network as hostile. The program
will open no listening TCP port, and will talk only to private IPv4
addresses. It will never need root, so run it as a normal user.
[`docs/THREAT_MODEL.md`](docs/THREAT_MODEL.md) lists each control and
whether it is built yet.

## Quitting

When you quit, the music will stop. The same happens when you close the
terminal window. If another app controls the amplifier at that moment,
`dlna-ctl` will leave it alone. To keep an album going without the
window, run `dlna-ctl` inside tmux and detach.

If the program crashes, is killed by force or loses the network, it
cannot stop anything. The amplifier then plays the current track to its
end, and the next one if it already has it.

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
- [`docs/DESIGN.md`](docs/DESIGN.md): how the player decides what to do.
- [`docs/THREAT_MODEL.md`](docs/THREAT_MODEL.md): what can go wrong on a
  hostile network, and what stops it.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE),
your choice. That is the standard for Rust projects.
