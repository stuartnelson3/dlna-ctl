//! Plays the FLAC tracks of a container on a renderer as one stream.
//!
//! Without `--play` this only reads, and makes no sound. It never changes the
//! volume, so set the volume first. Ctrl-C stops the renderer.
//!
//! Each line starts with the time in UTC.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dlna_ctl_core::pacing::{MOST_AHEAD, Progress};
use dlna_ctl_upnp::address::{AddressPolicy, HttpUrl};
use dlna_ctl_upnp::av_transport::{AvTransport, PositionInfo, TransportState};
use dlna_ctl_upnp::content_directory::ContentDirectory;
use dlna_ctl_upnp::description;
use dlna_ctl_upnp::didl::{Item, Object, ObjectId, Resource};
use dlna_ctl_upnp::flac::{Frame, FrameReader};
use dlna_ctl_upnp::flac_joiner::Joiner;
use dlna_ctl_upnp::flac_track::FlacTrack;
use dlna_ctl_upnp::metadata;
use dlna_ctl_upnp::soap::SoapError;
use dlna_ctl_upnp::source_format::{FileType, SourceFormat};
use dlna_ctl_upnp::stream_server::StreamServer;
use tokio::time::sleep;

const USAGE: &str = "\
usage: stream_probe SERVER RENDERER CONTAINER [options]

SERVER and RENDERER are description URLs. CONTAINER is the ID of an album.

  --play            play the tracks; without this, only read and make no sound
  --first N         the number of the first track in the container (default 1)
  --count N         how many tracks to play (default all)
  --start-at S      begin at this second of the first track
  --pause-after S   stop when the stream is at this second, and go on later with
                    a new stream that begins there
  --pause-for S     how long the pause is (default 30)
  --amp-pause       pause with the Pause and Play of the renderer, and keep the
                    stream open
  --burst S         with --amp-pause, how much more audio to send at once when
                    the pause ends (default 0)
  --ahead S         how much more audio to send at once at the start (default 0)
  --reserve A,B     keep only this many seconds of audio in the renderer, and
                    take the next number after each step. Ends if it runs dry
  --step S          how long each reserve is tried (default 40)
  --change-after S  at this second of the stream, go on with the next track in
                    the same stream
  --silence FILE    a FLAC file without sound, in the format of the tracks
  --silence-after S send the silence at this second of the stream
  --silence-for S   how much of it to send (default 30)
  --skip-after S    go to the next track when the stream is at this second; with
                    a pause, this is the stream after the pause
  --no-stop         do not send Stop before the new stream of a skip
  --keep-port       leave the port open when the renderer plays
  --direct          give the renderer the URL of the first track, of any type,
                    and pause with its own Pause and Play";

/// How long the renderer can take to start. The SA2 needs almost 10 seconds.
const PATIENCE: Duration = Duration::from_secs(20);
/// How long the renderer can report the state from before a command.
const SETTLE: Duration = Duration::from_secs(3);
/// How close to its end a stream must be for a change of the state to mean that
/// it is over.
const NEAR_END: Duration = Duration::from_secs(3);
/// How long to wait after the last sound should be over.
const END_MARGIN: Duration = Duration::from_secs(1);
const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// How often to look if more audio can go out.
const SEND_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Options {
    server: String,
    renderer: String,
    container: String,
    play: bool,
    /// How many tracks to pass over.
    skip: u32,
    count: Option<usize>,
    start_at: Duration,
    pause_after: Option<Duration>,
    pause_for: Duration,
    amp_pause: bool,
    burst: Duration,
    ahead: Duration,
    /// Empty for the way of the program.
    reserves: Vec<Duration>,
    step: Duration,
    change_after: Option<Duration>,
    silence: Option<String>,
    silence_after: Duration,
    silence_for: Duration,
    skip_after: Option<Duration>,
    stop_before_skip: bool,
    keep_port: bool,
    direct: bool,
}

fn parse_options(arguments: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut arguments = arguments.into_iter();
    let mut names = Vec::new();
    let mut options = Options {
        server: String::new(),
        renderer: String::new(),
        container: String::new(),
        play: false,
        skip: 0,
        count: None,
        start_at: Duration::ZERO,
        pause_after: None,
        pause_for: Duration::from_secs(30),
        amp_pause: false,
        burst: Duration::ZERO,
        ahead: Duration::ZERO,
        reserves: Vec::new(),
        step: Duration::from_secs(40),
        change_after: None,
        silence: None,
        silence_after: Duration::ZERO,
        silence_for: Duration::from_secs(30),
        skip_after: None,
        stop_before_skip: true,
        keep_port: false,
        direct: false,
    };
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--reserve" => {
                options.reserves = parse_reserves(&arguments.next().unwrap_or_default())?;
                continue;
            }
            "--silence" => {
                options.silence = Some(arguments.next().ok_or("--silence needs a file")?);
                continue;
            }
            _ => {}
        }
        let mut number = || {
            let number = arguments.next().and_then(|n| n.parse::<u32>().ok());
            number.ok_or(format!("{argument} needs a number"))
        };
        let from_one = |number: u32| number.checked_sub(1).ok_or("numbers start at 1");
        let seconds = |number: u32| Duration::from_secs(number.into());
        match argument.as_str() {
            "--play" => options.play = true,
            "--no-stop" => options.stop_before_skip = false,
            "--keep-port" => options.keep_port = true,
            "--direct" => options.direct = true,
            "--amp-pause" => options.amp_pause = true,
            "--burst" => options.burst = seconds(number()?),
            "--ahead" => options.ahead = seconds(number()?),
            "--step" => options.step = seconds(number()?),
            "--change-after" => options.change_after = Some(seconds(number()?)),
            "--silence-after" => options.silence_after = seconds(number()?),
            "--silence-for" => options.silence_for = seconds(number()?),
            "--first" => options.skip = from_one(number()?)?,
            "--count" => options.count = Some(from_one(number()?)? as usize + 1),
            "--start-at" => options.start_at = seconds(number()?),
            "--pause-after" => options.pause_after = Some(seconds(number()?)),
            "--pause-for" => options.pause_for = seconds(number()?),
            "--skip-after" => options.skip_after = Some(seconds(number()?)),
            option if option.starts_with("--") => {
                return Err(format!("unknown option {option}"));
            }
            _ => names.push(argument),
        }
    }
    let [server, renderer, container] = <[String; 3]>::try_from(names)
        .map_err(|_| "SERVER, RENDERER and CONTAINER are required".to_string())?;
    Ok(Options {
        server,
        renderer,
        container,
        ..options
    })
}

/// Reads numbers such as `5,1.5`.
fn parse_reserves(text: &str) -> Result<Vec<Duration>, String> {
    let read = |number: &str| {
        let seconds = number.parse::<f64>().ok();
        let time = seconds.and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
        time.ok_or(format!("--reserve: {number:?} is not a number of seconds"))
    };
    text.split(',').map(read).collect()
}

/// When the sound of a stream began, as far as the reports say.
///
/// The renderer gives whole seconds, rounded down, so each report alone is up
/// to a second late. Sound moves at the speed of time. So the report that puts
/// the start the earliest is the best one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct SoundClock {
    start: Option<Duration>,
}

impl SoundClock {
    fn reported(self, last: Progress) -> Self {
        let start = last.at.saturating_sub(last.position);
        Self {
            start: Some(self.start.map_or(start, |known| known.min(start))),
        }
    }

    /// Where the sound is now.
    fn position(self, now: Duration) -> Option<Duration> {
        Some(now.saturating_sub(self.start?))
    }
}

#[derive(Debug, Clone)]
struct Track {
    item: Item,
    resource: Resource,
}

/// Takes the first `count` objects, which must be FLAC tracks.
fn choose_tracks(
    objects: Vec<Object>,
    count: Option<usize>,
    direct: bool,
) -> Result<Vec<Track>, String> {
    let tracks: Vec<Track> = objects
        .into_iter()
        .take(count.unwrap_or(usize::MAX))
        .map(|object| {
            let Object::Item(item) = object else {
                return Err("the container has other containers here, not tracks".to_string());
            };
            let resource = item
                .resource
                .clone()
                .map_err(|reason| format!("{}: cannot play: {reason:?}", item.title))?;
            if !direct && resource.source_format.file_type != Some(FileType::Flac) {
                return Err(format!("{}: not a FLAC file", item.title));
            }
            Ok(Track { item, resource })
        })
        .collect::<Result<_, _>>()?;
    if tracks.is_empty() {
        return Err("there are no tracks here".to_string());
    }
    Ok(tracks)
}

/// Where a track begins in the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Segment {
    start: Duration,
    /// Where the segment begins in its track.
    offset: Duration,
    title: String,
}

/// The number of the segment that plays at `position`.
fn segment_at(segments: &[Segment], position: Duration) -> Option<usize> {
    segments
        .iter()
        .rposition(|segment| segment.start <= position)
}

/// A place in the list of tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    /// The number of the track, counted from 0.
    track: usize,
    offset: Duration,
}

/// The place that plays at `position`. The tracks count from the first one of
/// the stream.
fn place_at(segments: &[Segment], position: Duration) -> Option<Place> {
    let track = segment_at(segments, position)?;
    let segment = segments.get(track)?;
    let offset = segment.offset + position.saturating_sub(segment.start);
    Some(Place { track, offset })
}

/// Whether a stream of this length is over. After a long stream, the SA2 does
/// not report `STOPPED`. It also leaves `PLAYING` before the last sound, so
/// this waits until all of the audio had time to play.
fn is_over(length: Duration, last: Progress, state: TransportState, now: Duration) -> bool {
    let left = length.saturating_sub(last.position);
    let since = now.saturating_sub(last.at);
    state != TransportState::Playing && left <= NEAR_END && since >= left + END_MARGIN
}

/// What the part that sends and the part that watches tell each other. Both
/// run in one task, and neither keeps a borrow while it waits.
struct Stream {
    server: StreamServer,
    clock: Instant,
    progress: Cell<Option<Progress>>,
    segments: RefCell<Vec<Segment>>,
    /// The length of the audio that was sent.
    sent: Cell<Duration>,
    sound: Cell<SoundClock>,
    /// How much audio the renderer should have. `None` for the way of the
    /// program.
    reserve: Cell<Option<Duration>>,
    /// How much more to send than usual.
    extra: Cell<Duration>,
    /// Send nothing, because the renderer is on pause.
    is_held: Cell<bool>,
    /// Whether that is the whole stream.
    is_complete: Cell<bool>,
}

impl Stream {
    fn may_send(&self, position: Duration) -> bool {
        let now = self.clock.elapsed();
        let limit = match self.reserve.get() {
            Some(reserve) => self.sound.get().position(now).unwrap_or_default() + reserve,
            None => {
                let sound = self.progress.get();
                sound.map_or(Duration::ZERO, |sound| sound.estimate(now)) + MOST_AHEAD
            }
        };
        !self.is_held.get() && position < limit.saturating_add(self.extra.get())
    }

    /// Sends the tracks, at most as far ahead as the limit. It ends at the
    /// first track that cannot follow.
    async fn feed(&self, tracks: &[Track], start_at: Duration, mut extras: Extras) {
        let mut joiner = None;
        let mut start_at = start_at;
        for track in tracks {
            if let Err(reason) = self
                .feed_track(&mut joiner, track, start_at, &mut extras)
                .await
            {
                log(format!("the stream ends at {}: {reason}", track.item.title));
                break;
            }
            log(format!("sent all of {}", track.item.title));
            start_at = Duration::ZERO;
        }
        self.is_complete.set(true);
        self.server.end();
    }

    async fn feed_track(
        &self,
        joiner: &mut Option<Joiner>,
        track: &Track,
        start_at: Duration,
        extras: &mut Extras,
    ) -> Result<(), String> {
        let url = track.resource.url.clone();
        let started = Instant::now();
        let opened = FlacTrack::open(url, start_at).await;
        let mut file = opened.map_err(|e| format!("{e:?}"))?;
        if start_at > Duration::ZERO {
            let time = started.elapsed().as_millis();
            log(format!("found the start in {time} ms"));
        }
        let mut is_first = true;
        loop {
            let first_sample = file.position();
            let Some(frame) = file.next_frame().await.map_err(|e| format!("{e:?}"))? else {
                return Ok(());
            };
            let format = frame.format();
            let joiner = joiner.get_or_insert_with(|| {
                let joiner = Joiner::new(format);
                self.server.send(joiner.header());
                joiner
            });
            let position = format.duration(joiner.samples());
            if !is_first && extras.change_after.take_if(|at| position >= *at).is_some() {
                log(format!(
                    "CHANGE at {} of the stream. The sound is at {}",
                    precise(position),
                    precise(self.heard())
                ));
                return Ok(());
            }
            if !is_first && let Some(silence) = extras.silence.take_if(|s| position >= s.after) {
                self.send_silence(joiner, &silence).await?;
            }
            let position = format.duration(joiner.samples());
            let bytes = joiner.add(&frame).map_err(|e| format!("{e:?}"))?;
            if is_first {
                is_first = false;
                self.segments.borrow_mut().push(Segment {
                    start: position,
                    offset: format.duration(first_sample),
                    title: track.item.title.to_string(),
                });
            }
            while !self.may_send(position) {
                sleep(SEND_INTERVAL).await;
            }
            self.server.send(bytes);
            self.sent.set(format.duration(joiner.samples()));
        }
    }
}

impl Stream {
    /// Where the sound is now.
    fn heard(&self) -> Duration {
        let now = self.clock.elapsed();
        self.sound.get().position(now).unwrap_or_default()
    }

    async fn send_silence(&self, joiner: &mut Joiner, silence: &Silence) -> Result<(), String> {
        let format = joiner.format();
        let start = format.duration(joiner.samples());
        log(format!("SILENCE from {} of the stream", precise(start)));
        for frame in silence.frames.iter().cycle() {
            let position = format.duration(joiner.samples());
            if position >= start + silence.length {
                break;
            }
            let bytes = joiner.add(frame).map_err(|e| format!("silence: {e:?}"))?;
            while !self.may_send(position) {
                sleep(SEND_INTERVAL).await;
            }
            self.server.send(bytes);
            self.sent.set(format.duration(joiner.samples()));
        }
        let end = format.duration(joiner.samples());
        log(format!(
            "MUSIC again from {} of the stream. The sound is at {}",
            precise(end),
            precise(self.heard())
        ));
        Ok(())
    }
}

/// What to do in the middle of a stream. Each happens once.
#[derive(Default)]
struct Extras {
    change_after: Option<Duration>,
    silence: Option<Silence>,
}

struct Silence {
    after: Duration,
    length: Duration,
    /// Never empty.
    frames: Vec<Frame>,
}

/// Reads all frames of a small FLAC file.
fn read_frames(path: &str) -> Result<Vec<Frame>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let mut reader = FrameReader::new();
    reader.push(&bytes);
    reader.end();
    let mut frames = Vec::new();
    while let Some(frame) = reader.next_frame().map_err(|e| format!("{path}: {e:?}"))? {
        frames.push(frame);
    }
    if frames.is_empty() {
        return Err(format!("{path}: no audio"));
    }
    Ok(frames)
}

/// Describes the stream for the renderer, with the names of its first track.
fn stream_metadata(track: &Track, url: &HttpUrl) -> String {
    let resource = Resource {
        url: url.clone(),
        protocol_info: "http-get:*:audio/flac:*".to_string(),
        duration: None,
        source_format: SourceFormat::default(),
    };
    metadata::write(&track.item, &resource)
}

/// Why a stream ended. A place counts from the first track of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// The renderer played everything, or somebody stopped it.
    Stopped,
    SkipFrom(Place),
    PauseAt(Place),
}

/// What to do while the tracks play. Each happens once.
struct Actions {
    pause_after: Option<Duration>,
    skip_after: Option<Duration>,
}

#[derive(Debug, PartialEq, Eq)]
enum ProbeError {
    Failed(String),
    /// Another app uses the renderer now, so it must not get a `Stop`.
    TakenOver,
}

impl From<&str> for ProbeError {
    fn from(text: &str) -> Self {
        Self::Failed(text.to_string())
    }
}

struct Probe<'a> {
    amp: AvTransport,
    amp_url: HttpUrl,
    options: &'a Options,
}

impl Probe<'_> {
    async fn play_tracks(&self, tracks: &[Track]) -> Result<(), ProbeError> {
        match tracks {
            [track, ..] if self.options.direct => self.play_direct(track).await,
            _ => self.play_all(tracks).await,
        }
    }

    /// Plays one track without a stream of our own, until it ends.
    async fn play_direct(&self, track: &Track) -> Result<(), ProbeError> {
        let url = &track.resource.url;
        let metadata = metadata::write(&track.item, &track.resource);
        let play_sent = self.load(url, &metadata).await?;
        let mut pause_after = self.options.pause_after;
        let mut last_state = None;
        let mut has_played = false;
        while has_played || play_sent.elapsed() < PATIENCE {
            let state = self.amp.transport_state().await;
            let info = self.amp.position_info().await;
            if let Ok(info) = &info {
                self.check_owner(info, url)?;
            }
            let position = info.ok().and_then(|info| info.position);
            if last_state.as_ref() != Some(&state) {
                let position = position.map_or("?".to_string(), precise);
                log(format!("state: {state:?} at {position}"));
                last_state = Some(state.clone());
            }
            has_played |= state == Ok(TransportState::Playing);
            if has_played && state == Ok(TransportState::Stopped) {
                return Ok(());
            }
            let is_due = |after: &mut Duration| position.is_some_and(|now| now >= *after);
            if has_played && pause_after.take_if(is_due).is_some() {
                let started = Instant::now();
                let result = self.amp.pause().await;
                report("Pause", started, &result);
                result.map_err(|_| "the renderer did not pause")?;
                sleep(self.options.pause_for).await;
                let started = Instant::now();
                let result = self.amp.play().await;
                report("Play after the pause", started, &result);
                result.map_err(|_| "the renderer did not go on")?;
                last_state = None;
            }
            sleep(POLL_INTERVAL).await;
        }
        Err("the renderer does not play the track".into())
    }

    /// Whether the renderer still has our URL.
    fn check_owner(&self, info: &PositionInfo, url: &HttpUrl) -> Result<(), ProbeError> {
        match &info.track_uri {
            Some(uri) if uri != url.as_str() => {
                // Debug output escapes control characters.
                log(format!("another app uses the renderer: {uri:?}"));
                Err(ProbeError::TakenOver)
            }
            _ => Ok(()),
        }
    }

    /// Sends the URL and `Play`. Gives the time of the `Play`.
    async fn load(&self, url: &HttpUrl, metadata: &str) -> Result<Instant, ProbeError> {
        let started = Instant::now();
        let result = self.amp.set_uri(url, metadata).await;
        report("SetAVTransportURI", started, &result);
        result.map_err(|_| "the renderer did not take the URL")?;
        let play_sent = Instant::now();
        let result = self.amp.play().await;
        report("Play", play_sent, &result);
        result.map_err(|_| "the renderer did not play")?;
        Ok(play_sent)
    }

    async fn play_all(&self, tracks: &[Track]) -> Result<(), ProbeError> {
        let mut actions = Actions {
            pause_after: self.options.pause_after,
            skip_after: self.options.skip_after,
        };
        let mut from = Place {
            track: 0,
            offset: self.options.start_at,
        };
        // On a skip, the old stream stays open until the end of the probe.
        let mut old_streams = Vec::new();
        loop {
            let rest = tracks.get(from.track..).unwrap_or_default();
            let stream = self.open().await?;
            match self.play(&stream, rest, from.offset, &mut actions).await? {
                End::Stopped => return Ok(()),
                End::SkipFrom(place) => {
                    from = Place {
                        track: from.track + place.track + 1,
                        offset: Duration::ZERO,
                    };
                    if from.track >= tracks.len() {
                        return Err("there is no track to skip to".into());
                    }
                    log("skip to the next track");
                    if self.options.stop_before_skip {
                        report("Stop", Instant::now(), &self.amp.stop().await);
                    }
                    old_streams.push(stream);
                }
                End::PauseAt(place) => {
                    from = Place {
                        track: from.track + place.track,
                        offset: place.offset,
                    };
                    let started = Instant::now();
                    let result = self.amp.stop().await;
                    report("Stop for the pause", started, &result);
                    result.map_err(|_| "the renderer did not stop")?;
                    drop(stream);
                    sleep(self.options.pause_for).await;
                    log(format!("go on at {} of the track", precise(from.offset)));
                }
            }
        }
    }

    async fn open(&self) -> Result<Stream, ProbeError> {
        let server = StreamServer::open(self.amp_url.host(), None, AddressPolicy::PrivateLan)
            .await
            .map_err(|error| ProbeError::Failed(format!("cannot open a port: {error:?}")))?;
        Ok(Stream {
            server,
            clock: Instant::now(),
            progress: Cell::new(None),
            segments: RefCell::default(),
            sent: Cell::default(),
            sound: Cell::default(),
            reserve: Cell::new(self.options.reserves.first().copied()),
            extra: Cell::new(self.options.ahead),
            is_held: Cell::default(),
            is_complete: Cell::default(),
        })
    }

    async fn play(
        &self,
        stream: &Stream,
        tracks: &[Track],
        start_at: Duration,
        actions: &mut Actions,
    ) -> Result<End, ProbeError> {
        let mut extras = Extras {
            change_after: self.options.change_after,
            silence: None,
        };
        if let Some(path) = &self.options.silence {
            extras.silence = Some(Silence {
                after: self.options.silence_after,
                length: self.options.silence_for,
                frames: read_frames(path).map_err(ProbeError::Failed)?,
            });
        }
        let watch = async {
            self.start(stream, tracks).await?;
            self.watch(stream, actions).await
        };
        let feed = async {
            stream.feed(tracks, start_at, extras).await;
            std::future::pending().await
        };
        tokio::select! {
            result = watch => result,
            never = feed => never,
        }
    }

    /// Loads the stream, and waits until the renderer plays it.
    async fn start(&self, stream: &Stream, tracks: &[Track]) -> Result<(), ProbeError> {
        let [track, ..] = tracks else {
            return Err("there is no track to play".into());
        };
        let url = stream.server.url();
        let play_sent = self.load(url, &stream_metadata(track, url)).await?;

        let mut has_changed = false;
        let mut last_state = None;
        while play_sent.elapsed() < PATIENCE {
            let state = self.amp.transport_state().await;
            if last_state.as_ref() != Some(&state) {
                log(format!("while it starts: {state:?}"));
                last_state = Some(state.clone());
            }
            let is_playing = state == Ok(TransportState::Playing);
            has_changed |= state.is_ok() && !is_playing;
            // After a skip, this can still be the old stream. If the port
            // closed then, the second request of the SA2 would fail.
            let is_new = has_changed || play_sent.elapsed() >= SETTLE;
            if is_playing && is_new && stream.server.was_opened() {
                if !self.options.keep_port {
                    stream.server.close_port();
                }
                let time = play_sent.elapsed().as_millis();
                log(format!("PLAYING, {time} ms after Play"));
                return Ok(());
            }
            sleep(POLL_INTERVAL).await;
        }
        if stream.server.was_opened() {
            Err("the renderer opened the stream, but it does not play".into())
        } else {
            Err(
                "the renderer never opened the stream. Does a firewall block it? \
                 After a lost connection, wait two minutes and try again"
                    .into(),
            )
        }
    }

    /// Watches until the renderer stops, or until it is time for an action.
    async fn watch(&self, stream: &Stream, actions: &mut Actions) -> Result<End, ProbeError> {
        let mut last_state = Some(TransportState::Playing);
        let mut last_segment = None;
        let mut trial = Trial::new(stream.clock.elapsed());
        loop {
            sleep(POLL_INTERVAL).await;
            // One failed poll says nothing about the music.
            let state = match self.amp.transport_state().await {
                Ok(state) => state,
                Err(error) => {
                    log(format!("GetTransportInfo failed: {error:?}"));
                    continue;
                }
            };
            let sent = stream.sent.get();
            let position = stream.progress.get().map(|progress| progress.position);
            if last_state != Some(state) {
                let position = position.map_or("?".to_string(), precise);
                log(format!(
                    "state: {state:?}. The last position was {position}"
                ));
                last_state = Some(state);
            }
            if !self.options.reserves.is_empty() && !stream.is_complete.get() {
                if state != TransportState::Playing {
                    log(format!("RAN DRY. {}", trial.describe(stream)));
                    return Ok(End::Stopped);
                }
                if stream.clock.elapsed() >= trial.since + self.options.step {
                    log(format!("held. {}", trial.describe(stream)));
                    let next = trial.number + 1;
                    let Some(reserve) = self.options.reserves.get(next) else {
                        return Ok(End::Stopped);
                    };
                    stream.reserve.set(Some(*reserve));
                    trial = Trial {
                        number: next,
                        ..Trial::new(stream.clock.elapsed())
                    };
                }
            }
            let info = match self.amp.position_info().await {
                Ok(info) => info,
                Err(error) => {
                    log(format!("GetPositionInfo failed: {error:?}"));
                    continue;
                }
            };
            // This comes first, so that no `Stop` reaches the music of another app.
            self.check_owner(&info, stream.server.url())?;
            if state == TransportState::Stopped {
                log(format!(
                    "stopped. Last position {}, sent {}",
                    precise(position.unwrap_or_default()),
                    precise(sent)
                ));
                return Ok(End::Stopped);
            }
            if stream.is_complete.get()
                && let Some(last) = stream.progress.get()
                && is_over(sent, last, state, stream.clock.elapsed())
            {
                log(format!("the stream is over. The state is {state:?}"));
                return Ok(End::Stopped);
            }
            // The SA2 changes the position at the end of a stream, before it
            // reports the end.
            if state != TransportState::Playing {
                continue;
            }
            let Some(position) = info.position else {
                continue;
            };
            let progress = Progress {
                position,
                at: stream.clock.elapsed(),
            };
            stream.progress.set(Some(progress));
            stream.sound.set(stream.sound.get().reported(progress));
            trial.look(stream, position);

            let segment = segment_at(&stream.segments.borrow(), position);
            if segment != last_segment {
                last_segment = segment;
                let segments = stream.segments.borrow();
                if let Some(segment) = segment.and_then(|number| segments.get(number)) {
                    log(format!(
                        "at {}: {}. {} are sent",
                        precise(position),
                        segment.title,
                        precise(sent)
                    ));
                }
            }
            let Some(place) = place_at(&stream.segments.borrow(), position) else {
                continue;
            };
            let is_due = |after: &mut Duration| position >= *after;
            if actions.pause_after.take_if(is_due).is_some() {
                if !self.options.amp_pause {
                    return Ok(End::PauseAt(place));
                }
                self.pause_and_go_on(stream, position).await?;
                last_state = Some(TransportState::Playing);
            }
            // The pause comes first, and the skip is in the stream after it.
            if actions.pause_after.is_none() && actions.skip_after.take_if(is_due).is_some() {
                return Ok(End::SkipFrom(place));
            }
        }
    }
}

/// What was seen with one size of the reserve.
struct Trial {
    number: usize,
    since: Duration,
    least_ahead: Duration,
    /// How far a report was behind the clock. More than a second means that
    /// the sound stood still for a moment, and the state said nothing.
    most_behind: Duration,
}

impl Trial {
    fn new(now: Duration) -> Self {
        Self {
            number: 0,
            since: now,
            least_ahead: Duration::MAX,
            most_behind: Duration::ZERO,
        }
    }

    fn look(&mut self, stream: &Stream, reported: Duration) {
        let heard = stream.heard();
        self.least_ahead = self
            .least_ahead
            .min(stream.sent.get().saturating_sub(heard));
        self.most_behind = self.most_behind.max(heard.saturating_sub(reported));
    }

    fn describe(&self, stream: &Stream) -> String {
        format!(
            "Reserve {:?} for {:.0?}: at least {:.2?} ahead, reports up to {:.2?} behind",
            stream.reserve.get().unwrap_or_default(),
            stream.clock.elapsed().saturating_sub(self.since),
            self.least_ahead,
            self.most_behind,
        )
    }
}

impl Probe<'_> {
    /// Uses the pause of the renderer. Waits until the sound moves again.
    async fn pause_and_go_on(&self, stream: &Stream, place: Duration) -> Result<(), ProbeError> {
        stream.is_held.set(true);
        let started = Instant::now();
        let result = self.amp.pause().await;
        report("Pause", started, &result);
        result.map_err(|_| "the renderer did not pause")?;
        let ahead = stream.sent.get().saturating_sub(place);
        log(format!("{} more are sent than played", precise(ahead)));
        sleep(self.options.pause_for).await;
        let state = self.amp.transport_state().await;
        let info = self.amp.position_info().await;
        let paused_at = info.ok().and_then(|info| info.position).unwrap_or(place);
        log(format!("before Play: {state:?} at {}", precise(paused_at)));

        stream.extra.set(self.options.burst);
        stream.progress.set(Some(Progress {
            position: paused_at,
            at: stream.clock.elapsed(),
        }));
        stream.is_held.set(false);
        let play_sent = Instant::now();
        let result = self.amp.play().await;
        report("Play after the pause", play_sent, &result);
        result.map_err(|_| "the renderer did not go on")?;
        let mut last_state = None;
        while play_sent.elapsed() < PATIENCE {
            let state = self.amp.transport_state().await;
            let info = self.amp.position_info().await;
            let position = info.ok().and_then(|info| info.position);
            let time = play_sent.elapsed().as_millis();
            if last_state.as_ref() != Some(&state) {
                let position = position.map_or("?".to_string(), precise);
                log(format!("{time} ms after Play: {state:?} at {position}"));
                last_state = Some(state.clone());
            }
            let has_moved = position.is_some_and(|position| position > paused_at);
            if state == Ok(TransportState::Playing) && has_moved {
                log(format!("THE SOUND MOVES, {time} ms after Play"));
                return Ok(());
            }
            sleep(Duration::from_millis(100)).await;
        }
        Err("the renderer does not go on after the pause".into())
    }
}

fn precise(time: Duration) -> String {
    let seconds = time.as_secs();
    let tenths = time.subsec_millis() / 100;
    format!("{}:{:02}.{tenths}", seconds / 60, seconds % 60)
}

fn describe(format: SourceFormat) -> String {
    let bits = format.bits_per_sample.map(|bits| format!("{bits}-bit"));
    let rate = format.sample_frequency_hz;
    let rate = rate.map(|rate| format!("{} kHz", f64::from(rate) / 1000.0));
    let known: Vec<String> = [bits, rate].into_iter().flatten().collect();
    if known.is_empty() {
        return "format not known".to_string();
    }
    known.join(", ")
}

/// The time of day in UTC.
fn clock(since_epoch: Duration) -> String {
    let seconds = since_epoch.as_secs();
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
        since_epoch.subsec_millis()
    )
}

fn log(line: impl fmt::Display) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    println!("{}  {line}", clock(now));
}

fn report(command: &str, started: Instant, result: &Result<(), SoapError>) {
    let time = started.elapsed().as_millis();
    match result {
        Ok(()) => log(format!("> {command}: accepted, {time} ms")),
        Err(error) => log(format!("> {command}: {error:?}, {time} ms")),
    }
}

async fn run(options: &Options) -> Result<(), String> {
    let policy = AddressPolicy::PrivateLan;
    let url = |text: &str| HttpUrl::parse(text, policy).map_err(|e| format!("{text}: {e:?}"));
    let server = description::fetch(&url(&options.server)?)
        .await
        .map_err(|error| format!("server: {error:?}"))?;
    let amp_url = url(&options.renderer)?;
    let renderer = description::fetch(&amp_url)
        .await
        .map_err(|error| format!("renderer: {error:?}"))?;
    println!("renderer: {}", renderer.model_name);

    let page = ContentDirectory::new(&server)
        .map_err(|error| format!("ContentDirectory: {error:?}"))?
        .browse(&ObjectId::new(options.container.as_str()), options.skip)
        .await
        .map_err(|error| format!("Browse: {error:?}"))?;
    let tracks = choose_tracks(page.objects, options.count, options.direct)?;
    for (number, track) in (options.skip + 1..).zip(&tracks) {
        let length = track.resource.duration.map_or("?".to_string(), precise);
        let format = describe(track.resource.source_format);
        println!(
            "track {number}: {} ({length}), source: {format}",
            track.item.title
        );
    }

    let probe = Probe {
        amp: AvTransport::new(&renderer).map_err(|error| format!("AVTransport: {error:?}"))?,
        amp_url,
        options,
    };
    let state = probe.amp.transport_state().await;
    if !matches!(state, Ok(TransportState::Stopped | TransportState::NoMedia)) {
        return Err(format!("the renderer is not free: {state:?}"));
    }
    if !options.play {
        println!("ready. Add --play to play the tracks");
        return Ok(());
    }

    // From here on, the renderer must get a `Stop`, unless another app uses it.
    let result = tokio::select! {
        result = probe.play_tracks(&tracks) => result,
        _ = tokio::signal::ctrl_c() => Err("interrupted".into()),
    };
    if result == Err(ProbeError::TakenOver) {
        return Err("another app took over, so there was no Stop".to_string());
    }
    let started = Instant::now();
    let stopped = probe.amp.stop().await;
    report("Stop", started, &stopped);
    if stopped.is_err() {
        eprintln!("THE RENDERER DID NOT CONFIRM THE STOP. Check it by hand");
    }
    match result {
        Err(ProbeError::Failed(reason)) => Err(reason),
        _ => Ok(()),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let options = match parse_options(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&options).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dlna_ctl_upnp::didl::{Container, Unplayable};
    use dlna_ctl_upnp::text::DisplayText;

    fn options(line: &str) -> Result<Options, String> {
        parse_options(line.split_whitespace().map(str::to_string))
    }

    fn item(name: &str, file_type: FileType) -> Item {
        let url = format!("http://10.0.0.1/{name}");
        Item {
            id: ObjectId::new(name),
            title: DisplayText::new(name),
            artist: None,
            album: None,
            cover: None,
            resource: Ok(Resource {
                url: HttpUrl::parse(&url, AddressPolicy::PrivateLan).unwrap(),
                protocol_info: "http-get:*:audio/x-flac:*".to_string(),
                duration: Some(Duration::from_secs(200)),
                source_format: SourceFormat {
                    file_type: Some(file_type),
                    sample_frequency_hz: Some(44_100),
                    bits_per_sample: Some(16),
                    ..SourceFormat::default()
                },
            }),
        }
    }

    fn flac(name: &str) -> Object {
        Object::Item(item(name, FileType::Flac))
    }

    #[test]
    fn it_makes_no_sound_unless_asked() {
        let default = options("http://s http://r albums$1").unwrap();
        assert!(!default.play);
        assert_eq!(default.count, None);
        assert_eq!((default.pause_after, default.skip_after), (None, None));
        assert_eq!(default.container, "albums$1");
        assert!(options("s r c --play").unwrap().play);
    }

    #[test]
    fn each_run_has_an_option() {
        let line = "--first 3 s --count 2 r --start-at 60 c --pause-after 10 --pause-for 600";
        let all = options(line).unwrap();
        assert_eq!((all.skip, all.count), (2, Some(2)));
        assert_eq!(all.start_at, Duration::from_secs(60));
        assert_eq!(all.pause_after, Some(Duration::from_secs(10)));
        assert_eq!(all.pause_for, Duration::from_secs(600));
        let skip = options("s r c --skip-after 20 --no-stop").unwrap();
        assert_eq!(skip.skip_after, Some(Duration::from_secs(20)));
        assert!(!skip.stop_before_skip);
        assert!(!skip.keep_port);
        assert!(options("s r c --keep-port").unwrap().keep_port);
        assert!(!skip.direct);
        assert!(options("s r c --direct").unwrap().direct);
        assert!(!skip.amp_pause);
        let pause = options("s r c --amp-pause --burst 15 --ahead 45").unwrap();
        assert!(pause.amp_pause);
        assert_eq!(pause.burst, Duration::from_secs(15));
        assert_eq!(pause.ahead, Duration::from_secs(45));
        let reserve = options("s r c --reserve 5,1.5 --step 20 --change-after 30").unwrap();
        let expected = [5000, 1500].map(Duration::from_millis);
        assert_eq!(reserve.reserves, expected);
        assert_eq!(reserve.step, Duration::from_secs(20));
        assert_eq!(reserve.change_after, Some(Duration::from_secs(30)));
        let silence = options("s r c --silence f --silence-after 9 --silence-for 8").unwrap();
        assert_eq!(silence.silence.as_deref(), Some("f"));
        assert_eq!(silence.silence_after, Duration::from_secs(9));
        assert_eq!(silence.silence_for, Duration::from_secs(8));
    }

    #[test]
    fn a_mistake_in_the_options_is_an_error() {
        for line in [
            "",
            "s r",
            "s r c d",
            "s r c --plai",
            "s r c --first",
            "s r c --first 0",
            "s r c --count 0",
            "s r c --start-at x",
            "s r c --reserve",
            "s r c --reserve 5,-1",
            "s r c --silence",
        ] {
            assert!(options(line).is_err(), "{line}");
        }
    }

    #[test]
    fn only_flac_tracks_are_taken() {
        let names = |objects, count| {
            let tracks = choose_tracks(objects, count, false)?;
            let names = tracks.iter().map(|track| track.item.title.to_string());
            Ok::<Vec<String>, String>(names.collect())
        };
        let mp3 = || Object::Item(item("c", FileType::Mp3));
        assert_eq!(names(vec![flac("a"), flac("b")], None).unwrap(), ["a", "b"]);
        assert_eq!(names(vec![flac("a"), mp3()], Some(1)).unwrap(), ["a"]);
        assert!(names(vec![flac("a"), mp3()], None).is_err());
        assert!(names(vec![], None).is_err());
        // The renderer can play other types by itself.
        assert_eq!(choose_tracks(vec![mp3()], None, true).unwrap().len(), 1);
        let unplayable = Item {
            resource: Err(Unplayable::NoHttpResource),
            ..item("a", FileType::Flac)
        };
        assert!(names(vec![Object::Item(unplayable)], None).is_err());
        let container = Container {
            id: ObjectId::new("1"),
            title: DisplayText::default(),
            child_count: None,
            artist: None,
        };
        assert!(names(vec![Object::Container(container)], None).is_err());
    }

    #[test]
    fn the_clock_of_the_sound_never_goes_back() {
        let time = Duration::from_millis;
        let report = |position, at| Progress {
            position: time(position),
            at: time(at),
        };
        assert_eq!(SoundClock::default().position(time(9000)), None);
        // The sound is at 1.9 s, and the renderer says 1 s.
        let clock = SoundClock::default().reported(report(1000, 5900));
        assert_eq!(clock.position(time(5900)), Some(time(1000)));
        // Just after a full second, the report is almost exact.
        let clock = clock.reported(report(2000, 6050));
        assert_eq!(clock.position(time(6050)), Some(time(2000)));
        let clock = clock.reported(report(2000, 6900));
        assert_eq!(clock.position(time(6900)), Some(time(2850)));
    }

    #[test]
    fn a_position_belongs_to_the_last_segment_that_began() {
        let segment = |seconds| Segment {
            start: Duration::from_secs(seconds),
            offset: Duration::ZERO,
            title: String::new(),
        };
        let segments = [segment(0), segment(30), segment(70)];
        for (seconds, expected) in [(0, 0), (29, 0), (30, 1), (69, 1), (70, 2), (999, 2)] {
            let found = segment_at(&segments, Duration::from_secs(seconds));
            assert_eq!(found, Some(expected), "{seconds}");
        }
        assert_eq!(segment_at(&[], Duration::ZERO), None);
    }

    #[test]
    fn the_music_goes_on_at_the_same_place_of_the_same_track() {
        let seconds = Duration::from_secs;
        let segment = |start, offset| Segment {
            start: seconds(start),
            offset: seconds(offset),
            title: String::new(),
        };
        // The stream began in the middle of its first track.
        let segments = [segment(0, 40), segment(30, 0)];
        for (position, track, offset) in [(0, 0, 40), (29, 0, 69), (30, 1, 0), (35, 1, 5)] {
            let offset = seconds(offset);
            let place = place_at(&segments, seconds(position));
            assert_eq!(place, Some(Place { track, offset }), "{position}");
        }
        assert_eq!(place_at(&[], seconds(5)), None);
    }

    #[test]
    fn a_stream_is_over_when_its_audio_had_time_to_play() {
        let seconds = Duration::from_secs;
        let last = Progress {
            position: seconds(98),
            at: seconds(200),
        };
        let over = |state, now| is_over(seconds(100), last, state, seconds(now));
        for state in [TransportState::Transitioning, TransportState::Paused] {
            assert!(!over(state, 200));
            // The last sound can still play.
            assert!(!over(state, 202));
            assert!(over(state, 203));
        }
        assert!(!over(TransportState::Playing, 300));
        // A pause in the middle is a pause.
        let middle = seconds(200);
        assert!(!is_over(middle, last, TransportState::Paused, seconds(900)));
    }

    #[test]
    fn the_renderer_gets_the_url_of_the_stream_and_no_length() {
        let track = choose_tracks(vec![flac("a")], None, false)
            .unwrap()
            .remove(0);
        let url = HttpUrl::parse("http://10.0.0.2:8/1.flac", AddressPolicy::PrivateLan).unwrap();
        let text = stream_metadata(&track, &url);
        assert!(text.contains(">http://10.0.0.2:8/1.flac</res>"), "{text}");
        assert!(text.contains("<dc:title>a</dc:title>"), "{text}");
        assert!(!text.contains("10.0.0.1"), "{text}");
        assert!(!text.contains("duration"), "{text}");
    }

    #[test]
    fn values_are_written_for_a_person() {
        assert_eq!(precise(Duration::from_millis(83_450)), "1:23.4");
        assert_eq!(describe(SourceFormat::default()), "format not known");
        let time = Duration::from_millis(86_400_000 + 3_723_004);
        assert_eq!(clock(time), "01:02:03.004");
    }
}
