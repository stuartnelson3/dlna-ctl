# What the Argon Audio SA2 does

Facts from the real amplifier, and how each one was found. No addresses, device IDs or titles.

## Read without playback, 2026-12-27

- Discovery finds it with a search for `MediaRenderer:1`.
- Its model name is `Phorus-Renderer`, so the UPnP part comes from the maker of Play-Fi.
- It has `AVTransport:1`, `RenderingControl:1`, `ConnectionManager:1` and a QPlay service that this project does not use.
- It accepts a SOAP header with the name `Soapaction`, in that case.
- When nothing plays, the state is `STOPPED`, `TrackURI` is empty and each time is `00:00:00`.
- The volume goes from 0 to 100, in steps of 1. After `SetVolume`, `GetVolume` gives the old value for 0.1 to 0.4 s.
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

All with 16-bit/44.1 kHz FLAC tracks, 2026-12-27. Times are from a poll about every 300 ms.

### Summary

| Method | Between two tracks |
|---|---|
| `SetNextAVTransportURI`, eight runs | The amp stops. The next track never plays |
| QPlay queue | The amp takes no tracks |
| Google Cast, with VLC | A gap of about 1 s |
| Play-Fi, from a phone | No gap |
| **One stream that joins the tracks** | **No gap** |

### `SetNextAVTransportURI`

**It is not gapless in any run.** The amp accepts `SetNextAVTransportURI` and shows the track in `NextURI`. At the end of the current track it clears `NextURI`, goes to `STOPPED`, and never plays the next track.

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

### One joined stream

Three runs with two tracks that run into each other. A person listened, and heard no gap and no click in any of them.

| Run | What the amp got | From `Play` to `PLAYING` |
|---|---|---|
| 1 | One FLAC file, encoded again from both tracks, with a known length | 8.7 s |
| 2 | WAV, joined during playback, with no length | 6.8 s |
| 3 | FLAC, joined during playback without a decoder, with no length, sent about 10 s ahead of the clock | 3.8 s |

- **The amp needs no `Content-Length`.** The server closed the connection at the end. The amp played the rest of its buffer, and went to `STOPPED` by itself.
- **It reads as fast as it can.** In run 2 it took 53 s of audio in 7 s.
- **It also plays well with little audio in its buffer.** In run 3 it had about 14 s, and never stopped to wait.
- The position counts from the start of the stream. The last value before the end was about 1 s short.
- It accepts FLAC frames with a variable block size, and a FLAC header with no length and no MD5 value.
- A seek in run 1 worked. The amp asked for the rest of the file with a `Range` header, and played again after 5 s. Nobody checked that it was the exact position.

Four runs with `stream_probe`, the code of this project. It sends 15 s ahead, closes its port when the amp plays, and answers with HTTP 1.0.

| Run | Tracks | From `Play` to `PLAYING` | Result |
|---|---|---|---|
| 4 | Three, 6:22 in total | 4.9 s | A person heard both changes, and no gap. At the end, `PAUSED_PLAYBACK` and not `STOPPED` |
| 5 | The last of these three, 0:33 | 7.8 s | `STOPPED` 1.8 s after the end |
| 6 | Ten, 19:28 in total. The music runs on between most of them | 4.1 s | A person heard no gap. No interruption. At the end, `PAUSED_PLAYBACK` again |
| 7 | Two at 24-bit/192 kHz, 7:53 in total | 5.2 s | A person heard no dropout and a clean change. The probe sent `Stop` about 2 s after the end, and the last note was complete |

- **The amp keeps its connection after the port closes.** It played 19 more minutes over it.
- **A long stream does not end with `STOPPED`.** In runs 4 and 6, the state was `TRANSITIONING` at the end of the sound and `PAUSED_PLAYBACK` 12 s later. Nobody paused the amp. Run 5 was short and ended with `STOPPED`. The limit between the two is not known.
- **`TRANSITIONING` comes 1 to 4 s before the last sound should be over.** This is a calculation from the start and the length. Nobody listened for it. In one run, the last `PLAYING` had a position 3.9 s before the end.
- **During this `TRANSITIONING`, the position counts backwards**, one second for each second. It means nothing.
- **The position is wrong after that.** In run 5 it went to zero. In runs 4 and 6 it went back to where the sound was when the server closed the connection.

Not tested: a stream longer than 20 minutes, and a stream that the network slows down.

#### Pause and skip

Three tries to go on after a pause of 30 s, at 0:20 of a stream. The amp had about 15 s of audio more than it had played.

| Try | What the probe sent after `Play` | Result |
|---|---|---|
| 1 | Nothing until the amp reports `PLAYING` | `TRANSITIONING`, then `PAUSED_PLAYBACK` after 12 s. No sound |
| 2 | Audio at the speed of the sound | `PLAYING` after 4 s, for 2 s. Then `TRANSITIONING` for 4 s, `PLAYING` for 2 s, and `TRANSITIONING` again |
| 3 | 15 s of audio more, at once | No result. The amp did not start to play the stream, so there was no pause |

- **The amp needs new audio after a pause.** It does not go on with only the audio that it has, because it drops that audio. See the table below.
- **In try 3, the UPnP service of the amp stopped.** The probe sent `Stop` while the amp was in `TRANSITIONING`, 20 s before. In run 7 the same did no harm. The amp accepted the new URI and `Play`, and opened the stream. Then it refused connections. It came back by itself within a minute, with an empty transport and another port. The cause is not known.
- **So the player does not use the pause of the amp for a joined stream.** It sends `Stop`, and later starts a new stream at the same place. In a run with a pause of 5 s, `PLAYING` came 4.9 s after `Play`. A person heard the music go on at the right place, without interruptions.
- **A skip works with and without `Stop` before `SetAVTransportURI`.** `PLAYING` came 4.2 s after `Play` with it, and 6.0 s without it. This is one run each, and a normal start takes 4 to 8 s. A person heard about the same silence.

- **The pause of the amp works for a track that it reads from the media server.** In a run with an MP3 and a pause of 30 s, `PLAYING` came 3.5 s after the second `Play`, at the same position. A person heard the music go on at the right place.

More tries on 2026-12-27, with the pause of the amp and an open connection. At the pause, the amp had 14.2 s of audio more than it had played.

| Pause | Audio at once on resume | `PLAYING` after `Play` | After that |
|---|---|---|---|
| 5 s | 5 s | 3.5 s | No interruption in 14 s |
| 5 s | 15 s | 3.3 s | No interruption in 20 s |
| 5 s | 45 s | 3.3 s | No interruption in 13 s |
| 30 s | 15 s | 3.5 s | No interruption in 29 s |
| 5 minutes | 15 s | 3.3 s | No interruption in 30 s |
| 60 s | None | 3.1 s | 2 to 3 s of sound, then 4 s of silence, again and again |

- **The amp drops its audio at a pause.** A stream of 40 s without a pause left `PLAYING` at position 0:38. The same stream with a pause at 0:08 left it at 0:24, so 14 s were missing. The position goes on at 0:08 and says nothing about this. The listener would lose 14 s of music.
- **A new stream is only a little slower.** `PLAYING` came 3.9 to 5.1 s after `Play` in 11 starts, and the sound begins up to 1 s before that. With the pause of the amp it was 3.1 to 3.5 s.
- **More audio at the start does not help.** With 60 s at once, `PLAYING` came after 4.9 s.
- **The amp does not read a stream before `Play`.** After `SetAVTransportURI` alone, no request came in 12 s. The state was `TRANSITIONING`, and later `PAUSED_PLAYBACK`.
- **For a moment after a command, the amp accepts the next one and ignores it.** This was measured with an MP3 file that the amp reads by itself:
  - A `Stop` up to 0.05 s after `Play`: the music starts anyway. From 0.1 s on, the amp obeys. The same happens with the `Play` after a pause.
  - A `Play` up to 1.85 s after `Pause`: the amp stays on pause. From 2.0 s on, it obeys. Once, it also refused with fault 701, and again for the next 2 s.
  - A `Pause` up to 1 s after `Play`: the music starts anyway. After 2.5 s, the amp obeys.
  - A `Stop` just after a `Pause` works.
- **The state can be old after `Stop`.** The amp accepted a `Stop`, and still reported `PAUSED_PLAYBACK` just after it.

#### How little audio the amp needs

On 2026-12-28, `stream_probe` kept only a small reserve: the audio that was sent and not yet played. It lowered the reserve in steps, until the amp left `PLAYING`. The position is an estimate that is up to about 0.2 s wrong.

| Format | Held | Ran dry |
|---|---|---|
| 16-bit/44.1 kHz | 5 s, 3 s and 2.8 s, 25 to 40 s each. **4 s for 6 minutes**, with a change of track | 2.6 s after 23 s, 2 s at once |
| 24-bit/192 kHz | 5 s, 4.5 s, 4 s and 3.5 s, 25 to 40 s each. **5 s for 7.5 minutes**, past the place where 4 s failed | 3.2 s after 31 s, 3 s after 24 s. **4 s after 4 minutes**, near the quiet end of a track. In another run, 4 s at 2 s after the start |

**The amp seems to count compressed data, not seconds.** The sizes come from the frames of the same files:

| Format | Least that held | Most that ran dry in the middle |
|---|---|---|
| 16-bit/44.1 kHz | 261 kB | 259 kB |
| 24-bit/192 kHz | 1113 kB | about 1050 kB |

- **A quiet passage needs more seconds than a loud one**, because it compresses better. This explains why 4 s was enough for 4 minutes of a high-resolution track, and not for its quiet end.
- This is a conclusion from two albums. One result does not fit: the run that ran dry 2 s after the start had about 1330 kB.
- **A start needs more.** With 2.8 s at the start, the amp ran dry 0.5 s after `PLAYING`. Its first position is already 1 s.
- **Less audio at the start does not make it faster.** `PLAYING` came 3.8 to 6.6 s after `Play`.

#### A change to another track inside a stream

**It works.** The probe went on with the next track in the middle of a song, at a frame boundary, without a request to the amp. The amp stayed in `PLAYING`. In two runs with 16-bit/44.1 kHz and a reserve of 4 s, a person heard no click and no gap. The new track came about 4.1 s after the change. One run with 24-bit/192 kHz and 5 s also held, and nobody listened for a click there.

Later that day, the program did the same with its own reserve: a skip, a seek of three presses, a step back and a skip of two presses at 16-bit/44.1 kHz, and a skip and a seek at 24-bit/192 kHz. The amp stayed in `PLAYING` each time. The screen showed the new place 5.4 to 6.4 s after the key press. That includes the wait of 0.3 s for another press, and up to 1 s until the next poll. A listener then used `v0.2.0` and heard no clicks.

#### Silence inside a stream

**A long silence interrupts the amp, also with the reserve of the program.** The probe sent frames of digital silence in the middle of a song, and then music again:

| Reserve | Silence | Result |
|---|---|---|
| 4 s | 30 s | Ran dry about 2 s before the silence. The same with frames of 14 bytes and of 16 KB |
| 8 s and 15 s | 15 s | Ran dry about 2 s before the silence |
| 4 s | 2 s | Ran dry |
| 15 s, as in the program | 2 s | **No interruption** |
| 15 s, as in the program | 15 s | `TRANSITIONING` for 4.6 s, then the amp played on by itself |

- **Very quiet noise did the same as silence.** Loud music on the same path did not. So the probe is not the cause.
- This fits the rule above, because silence compresses to almost nothing. The frames of 16 KB do not fit, unless the amp compresses the audio again. That is a guess.
- **So a pause cannot be a stretch of silence in the stream.**
- **After the first two runs with silence, the UPnP service of the amp stopped.** The probe had sent `Stop` in `TRANSITIONING`. The next start came 10 s later, and 1 s after its `Play` the amp refused connections. The service came back after less than a minute, with another port and the volume from before the tests. In six later runs that ended the same way, the next start came at least 15 s later, and the service stayed.

#### Mute

`SetMute` works at once: the amp accepted it in 12 to 14 ms, and `GetMute` showed it 30 ms later. The volume does not change. The mute stays on after a `Stop` and a new start.

#### A very short frame between two tracks

The last frame of the first track had 12 samples. The amp played on into the next track, and the position went on without a break. A person heard no click and no dropout. The music is almost silent at that place, so a click would be easy to hear. So the joiner can keep such a frame as it is.

#### Seek, a crash and a lost network

- **A start at 5:00 in a 24-bit/192 kHz track** took 4.1 s from `Play` to `PLAYING`. That is a normal start. The search in the file took 0.25 s of it.
- **After a forced kill of the probe, the amp played on for 14.5 s.** Then it reported `TRANSITIONING`, and `STOPPED` 1.5 s later. The probe had sent 15 s ahead.
- **Once, the UPnP service stopped just after a normal `Stop`.** A joined stream had played for 6 s. The amp accepted the `Stop` and the player closed the stream. The next request, 0.9 s later, got "connection refused". The service came back after 11 to 18 s with another port. It had no track. **The volume was 40 in place of 12**, and 22 some minutes later. Nobody touched the amp. Many other stops were normal. The cause is not known.
- **After a lost connection, the amp can refuse the next stream for a time.** The computer changed its Wi-Fi access point 5 s after `Play`, and could not reach the amp for about 20 s. The next try was 100 s later. The amp accepted `Play`, went to `TRANSITIONING`, and to `STOPPED` after 5 s. It never opened the stream. Another 85 s later, the same command worked. Nobody changed anything in between. The cause is not known. The amp may still have waited for the lost connection.
- **A quick restart of the media server made no gap.** On 2026-12-28, `dlna-rs` 0.5.2 was restarted twice while `dlna-ctl` 0.4.0 played FLAC. The listener heard no interruption. The player opened a new connection to the server in the middle of a track, and never reported `waiting`. The change to the next track was normal. How long the server was away is not known.
- **After a longer absence, the music went on by itself.** On the same day, `dlna-rs` was away for 16 s in the middle of a FLAC track. The amp played on for about 10 s, to 2:28. Then `dlna-ctl` reported `waiting`. The server answered again 5 s later. After 6 s more the new stream began, and after another 4 s the amp reported `PLAYING` at 2:29. So the gap was about 15 s, and 10 s of it came after the server was back. The times are from a check about twice a second. The listener heard a short hiccup when the old stream ended. The cause is not known.

### QPlay

**Do not use it.** `SetTracksInfo` accepted 0 of 2 tracks. It can need a key from Tencent, or the request was wrong. A `Play` with the empty queue then made the whole UPnP service of the amp stop. It came back after about 15 s, **with another port**: 49153 in place of 49152. A fixed description URL does not survive this.

### Google Cast

The amp announces itself as a Google Cast device (`_googlecast._tcp`) and as an AirPlay device (`_raop._tcp`). This project uses neither. A test with VLC took about 10 s to start and left a gap of about 1 s.

### How Play-Fi does it

Play-Fi plays the same files without a gap. During that, the server showed this:

- The phone gets the files from the server. The amp never connects to the server.
- The phone gets the second file before the first one ends.
- So the phone sends the audio to the amp with the protocol of Play-Fi. It does not use `SetNextAVTransportURI`.
- The amp reports `STOPPED` for the whole time, also when Play-Fi is on pause. **A UPnP controller cannot see that Play-Fi uses the amp.**
- `TrackURI` was `qplay://12345`, but the QPlay queue was empty afterwards. The same value was there again later, when nothing played. So it does not show who uses the amp.
- AirPlay looks the same, read on 2026-12-30 while an iPad played: `STOPPED`, `qplay://12345`, and all times zero. Only the volume is real.

### The complete player

The headless example and the terminal program played these on 2026-12-27. The checks are the log and what the amp reported. Nobody listened.

- **Ten starts within four seconds**, from quick skips. Each one before the last ended without harm. The amp played 7 s after the last key press.
- **Eight tracks in one stream, 12:40 in total.** The amp played without an interruption. The player sent nothing to it at the changes.
- **A FLAC track of 25 s, and then two MP3 files.** The next track started by itself both times. In an MP3 file, a pause, a resume and ten quick seeks went to the right place.
- **Play, skip, seek, pause for 6 s, resume and quit.** Each new stream started after 4.5 to 8 s, at the right place. The amp confirmed the `Stop` at the quit in 20 ms.
- **The computer changed its Wi-Fi access point while music played.** The amp did not answer for some time, then it reported `STOPPED`. After that it worked as before.

### Other facts

- `TrackURI` is our URL, byte for byte.
- For a file from the media server, it took 5 to 9.5 s from `Play` to `PLAYING`. Before that, the state can be `STOPPED`, `TRANSITIONING` or `PAUSED_PLAYBACK`.
- The amp asks for each URL twice, files and streams. It drops the first request after a moment.
- After a seek, the position is the new one at once. The state stays `PLAYING` for a moment, then it is `TRANSITIONING` for about 4 s.
- At the end of a track, the state is `TRANSITIONING` for about 1.5 s, then `STOPPED`. `TrackURI` becomes empty.

### Standby

Seen on 2026-12-29. `dlna-ctld` ran on the server the whole time, and asked for the state every two seconds.

- **The questions do not keep the amp awake.** The user found it in standby in the evening. Nobody noted when it went there.
- **It answers in standby**, as usual: `STOPPED`, and the volume from before. An answer took about 15 to 60 ms.
- **`Play` wakes it.** The user pressed play in the terminal, and the music came. The states were `TRANSITIONING`, `STOPPED` for about 2 s, `TRANSITIONING`, and `PLAYING` about 12 s after the first reaction. Without standby, it is 4.5 to 9.5 s. Meanwhile, one answer took up to 0.7 s.
- **The rule for the volume after a long silence worked.** The volume was 24 before. The player set it to `start_volume`, which is 10, before the amp started.

So the player needs no slower questions while nothing plays.

At another start on the same day, without standby, the position began to move about 10 s after the request.

### The service overnight, and a restart during other music, 2026-12-30

- `dlna-ctld` ran on the server for about 21 hours, with the night. It never restarted, and wrote no warning after its first start. It used at most 5 MB of memory and 3 minutes of processor time.
- After a restart of the whole server, the service came back by itself, with the queue on pause.
- **A restart of the service did not change the volume of other music.** The user played with AirPlay from an iPad, and not a record. For the amp, both look as if nothing plays. A script read the volume twice a second. It was 15 before the restart, and in each of the 35 seconds after it. `start_volume` was 10. It had changed from 22 to 15 about 3 s before the restart, so not because of it.

### Faults

- `SetNextAVTransportURI` with empty metadata returns 402, `Invalid Argument`. With a real URL, `NextURI` changed all the same.
- An empty next URI, sent with empty metadata, also returns 402. It is not known whether it clears the next track, because this was only tried when none was set.
- These faults come with HTTP status 200, inside a second SOAP envelope.
