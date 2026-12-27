//! Finds out whether a renderer plays two tracks without a gap.
//!
//! Without `--play` this only reads, and makes no sound. With `--play` it
//! plays two tracks on the renderer. It never changes the volume, so set the
//! volume first. Ctrl-C stops the renderer.
//!
//! Each line starts with the time in UTC, to compare with a packet capture on
//! the server.

use std::fmt;
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dlna_ctl_upnp::address::{AddressPolicy, HttpUrl};
use dlna_ctl_upnp::av_transport::{AvTransport, TransportState};
use dlna_ctl_upnp::connection_manager::ConnectionManager;
use dlna_ctl_upnp::content_directory::ContentDirectory;
use dlna_ctl_upnp::description;
use dlna_ctl_upnp::didl::{Item, Object, ObjectId, Resource};
use dlna_ctl_upnp::metadata::{self, MetadataLevel};
use dlna_ctl_upnp::soap::SoapError;
use dlna_ctl_upnp::source_format::SourceFormat;

const USAGE: &str = "\
usage: gapless_probe SERVER RENDERER CONTAINER [options]

SERVER and RENDERER are description URLs. CONTAINER is the ID of an album.

  --play            play the tracks; without this, only read and make no sound
  --first N         the number of the first track in the container (default 1)
  --hi-res          refuse to start unless both tracks are 24-bit/192 kHz
  --arm-at-once     send the second track right after the first one plays
  --no-seek         play the whole first track
  --metadata LEVEL  full, minimal or none (default full)
  --extra-checks    at the end, clear the next track and load a track in play";

/// How long before the end of the first track the seek goes.
const LEAD: Duration = Duration::from_secs(30);
/// How long to listen after the first track should be over.
const TAIL: Duration = Duration::from_secs(30);
/// How long the renderer can take to do what a command says. The SA2 needs
/// almost 10 seconds to start a track.
const PATIENCE: Duration = Duration::from_secs(20);
/// How long the state must stay `PLAYING` after a seek. A renderer can report
/// `PLAYING` for a moment before it starts to fill its buffer again.
const STEADY: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, PartialEq, Eq)]
struct Options {
    server: String,
    renderer: String,
    container: String,
    play: bool,
    /// How many tracks to pass over.
    skip: u32,
    hi_res: bool,
    arm_at_once: bool,
    seek: bool,
    metadata: MetadataLevel,
    extra_checks: bool,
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
        hi_res: false,
        arm_at_once: false,
        seek: true,
        metadata: MetadataLevel::Full,
        extra_checks: false,
    };
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--play" => options.play = true,
            "--hi-res" => options.hi_res = true,
            "--arm-at-once" => options.arm_at_once = true,
            "--no-seek" => options.seek = false,
            "--extra-checks" => options.extra_checks = true,
            "--first" => {
                let number = arguments.next().and_then(|n| n.parse::<u32>().ok());
                options.skip = number
                    .and_then(|number| number.checked_sub(1))
                    .ok_or("--first needs a number from 1")?;
            }
            "--metadata" => {
                options.metadata = match arguments.next().as_deref() {
                    Some("full") => MetadataLevel::Full,
                    Some("minimal") => MetadataLevel::Minimal,
                    Some("none") => MetadataLevel::Nothing,
                    _ => return Err("--metadata needs full, minimal or none".to_string()),
                };
            }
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

#[derive(Debug, Clone)]
struct Track {
    item: Item,
    resource: Resource,
    duration: Duration,
}

/// Takes the first two objects, which must be tracks that can play.
fn choose_tracks(objects: Vec<Object>) -> Result<[Track; 2], String> {
    let mut tracks = objects.into_iter().map(|object| {
        let Object::Item(item) = object else {
            return Err("the container has other containers here, not tracks".to_string());
        };
        let resource = item
            .resource
            .clone()
            .map_err(|reason| format!("{}: cannot play: {reason:?}", item.title))?;
        let duration = resource
            .duration
            .ok_or_else(|| format!("{}: the server gives no length", item.title))?;
        Ok(Track {
            item,
            resource,
            duration,
        })
    });
    let mut next = || tracks.next().ok_or("there are not two tracks here")?;
    Ok([next()?, next()?])
}

/// Says why these tracks are not good for the run, if they are not.
fn check_tracks(tracks: &[Track; 2], options: &Options) -> Result<(), String> {
    let is_hi_res = |track: &Track| {
        let format = track.resource.source_format;
        format.sample_frequency_hz == Some(192_000) && format.bits_per_sample == Some(24)
    };
    if options.hi_res && !tracks.iter().all(is_hi_res) {
        return Err("--hi-res: the tracks are not both 24-bit/192 kHz".to_string());
    }
    let [first, _] = tracks;
    if options.seek && first.duration < LEAD + PATIENCE {
        return Err("the first track is too short for the seek; use --no-seek".to_string());
    }
    Ok(())
}

/// What the renderer has loaded, compared byte for byte with what was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Loaded {
    Nothing,
    First,
    Second,
    Other(String),
}

impl Loaded {
    fn new(uri: Option<String>, tracks: &[Track; 2]) -> Self {
        let [first, second] = tracks;
        match uri {
            None => Self::Nothing,
            Some(uri) if uri == first.resource.url.as_str() => Self::First,
            Some(uri) if uri == second.resource.url.as_str() => Self::Second,
            Some(uri) => Self::Other(uri),
        }
    }
}

impl fmt::Display for Loaded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nothing => f.write_str("nothing"),
            Self::First => f.write_str("track 1"),
            Self::Second => f.write_str("track 2"),
            // Debug output escapes control characters.
            Self::Other(uri) => write!(f, "another URL, {uri:?}"),
        }
    }
}

/// What the renderer reports. A value is missing until the first good reply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Observation {
    state: Option<TransportState>,
    current: Option<Loaded>,
    next: Option<Loaded>,
    position: Option<Duration>,
}

/// Describes each change that matters. A position that moves on does not.
fn changes(before: &Observation, after: &Observation) -> Vec<String> {
    let mut lines = Vec::new();
    if before.state != after.state
        && let Some(state) = after.state
    {
        lines.push(format!("state: {state:?}"));
    }
    if before.current != after.current
        && let Some(current) = &after.current
    {
        lines.push(format!("TrackURI: {current}"));
    }
    if before.next != after.next
        && let Some(next) = &after.next
    {
        lines.push(format!("NextURI: {next}"));
    }
    if let (Some(from), Some(to)) = (before.position, after.position)
        && to < from
    {
        lines.push(format!(
            "position went back: {} to {}",
            minutes(from),
            minutes(to)
        ));
    }
    lines
}

/// When the current stretch of `PLAYING` began. Any other state ends it.
fn playing_since(
    before: Option<Instant>,
    state: Option<TransportState>,
    now: Instant,
) -> Option<Instant> {
    let is_playing = state == Some(TransportState::Playing);
    is_playing.then(|| before.unwrap_or(now))
}

fn minutes(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn describe(format: SourceFormat) -> String {
    let parts: Vec<String> = [
        format.file_type.map(|file_type| file_type.name().into()),
        format.bits_per_sample.map(|bits| format!("{bits}-bit")),
        format
            .sample_frequency_hz
            .map(|rate| format!("{} kHz", f64::from(rate) / 1000.0)),
        format
            .bits_per_second
            .map(|rate| format!("{} kbps", rate / 1000)),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        return "format not known".to_string();
    }
    parts.join(", ")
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

struct Probe {
    amp: AvTransport,
    tracks: [Track; 2],
    last: Observation,
}

impl Probe {
    /// Asks the renderer for everything, and prints what changed.
    async fn poll(&mut self) {
        let mut now = self.last.clone();
        match self.amp.transport_state().await {
            Ok(state) => now.state = Some(state),
            Err(error) => log(format!("GetTransportInfo failed: {error:?}")),
        }
        match self.amp.position_info().await {
            Ok(info) => {
                now.current = Some(Loaded::new(info.track_uri, &self.tracks));
                now.position = info.position;
            }
            Err(error) => log(format!("GetPositionInfo failed: {error:?}")),
        }
        match self.amp.media_info().await {
            Ok(info) => now.next = Some(Loaded::new(info.next_uri, &self.tracks)),
            Err(error) => log(format!("GetMediaInfo failed: {error:?}")),
        }
        for line in changes(&self.last, &now) {
            log(line);
        }
        self.last = now;
    }

    /// Polls until `is_done`, or until the time is over. Returns whether it
    /// was done.
    async fn watch(&mut self, time: Duration, is_done: impl Fn(&Observation) -> bool) -> bool {
        let started = Instant::now();
        loop {
            self.poll().await;
            if is_done(&self.last) {
                return true;
            }
            if started.elapsed() >= time {
                return false;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// Polls until the renderer plays for `STEADY` without a pause.
    async fn watch_until_steady(&mut self) -> bool {
        let started = Instant::now();
        let mut since = None;
        while started.elapsed() < PATIENCE {
            self.poll().await;
            let now = Instant::now();
            since = playing_since(since, self.last.state, now);
            if since.is_some_and(|since| now - since >= STEADY) {
                return true;
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        false
    }

    async fn watch_for(&mut self, time: Duration) {
        self.watch(time, |_| false).await;
    }

    async fn arm(&mut self, level: MetadataLevel) {
        let [_, second] = &self.tracks;
        let text = metadata::write(&second.item, &second.resource, level);
        let started = Instant::now();
        let result = self.amp.set_next_uri(&second.resource.url, &text).await;
        report("SetNextAVTransportURI, track 2", started, &result);
        // See the track before the next command, which can make the renderer
        // forget it.
        self.watch(Duration::from_secs(2), |now| {
            now.next == Some(Loaded::Second)
        })
        .await;
    }

    async fn play_both(&mut self, options: &Options) -> Result<(), String> {
        let [first, _] = self.tracks.clone();
        let level = options.metadata;
        let text = metadata::write(&first.item, &first.resource, level);

        let started = Instant::now();
        let result = self.amp.set_uri(&first.resource.url, &text).await;
        report("SetAVTransportURI, track 1", started, &result);
        result.map_err(|_| "the renderer did not take the first track")?;

        let started = Instant::now();
        let result = self.amp.play().await;
        report("Play", started, &result);
        result.map_err(|_| "the renderer did not play")?;

        let is_playing = |now: &Observation| now.state == Some(TransportState::Playing);
        if !self.watch(PATIENCE, is_playing).await {
            return Err("the renderer did not reach PLAYING".to_string());
        }
        if options.arm_at_once {
            self.arm(level).await;
        }
        if options.seek {
            let target = first.duration.saturating_sub(LEAD);
            let started = Instant::now();
            let result = self.amp.seek(target).await;
            report(&format!("Seek to {}", minutes(target)), started, &result);
            result.map_err(|_| "the renderer did not seek; use --no-seek")?;
            if !self.watch_until_steady().await {
                log("the renderer does not play steadily after the seek");
            }
        }
        if !options.arm_at_once {
            self.arm(level).await;
        }

        let position = self.last.position.unwrap_or_default();
        let left = first.duration.saturating_sub(position);
        log(format!("track 1 ends in {}. Listen now", minutes(left)));
        self.watch_for(left + TAIL).await;
        Ok(())
    }

    /// Answers questions that need a renderer in play.
    async fn extra_checks(&mut self, level: MetadataLevel) {
        const SETTLE: Duration = Duration::from_secs(3);
        self.arm(level).await;
        self.watch_for(SETTLE).await;
        self.clear_next().await;
        self.watch_for(SETTLE).await;

        let [first, _] = &self.tracks;
        let text = metadata::write(&first.item, &first.resource, level);
        let started = Instant::now();
        let result = self.amp.set_uri(&first.resource.url, &text).await;
        report("SetAVTransportURI in play, track 1", started, &result);
        self.watch_for(SETTLE).await;
    }

    async fn clear_next(&mut self) {
        let started = Instant::now();
        let result = self.amp.clear_next_uri().await;
        report("SetNextAVTransportURI, empty", started, &result);
    }

    /// Returns whether the renderer took the command.
    async fn stop(&mut self) -> bool {
        let started = Instant::now();
        let result = self.amp.stop().await;
        report("Stop", started, &result);
        self.clear_next().await;
        self.watch(PATIENCE, |now| now.state == Some(TransportState::Stopped))
            .await;
        result.is_ok()
    }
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
    let renderer = description::fetch(&url(&options.renderer)?)
        .await
        .map_err(|error| format!("renderer: {error:?}"))?;

    println!("renderer: {}", renderer.model_name);
    let sink = ConnectionManager::new(&renderer)
        .map_err(|error| format!("ConnectionManager: {error:?}"))?
        .sink()
        .await
        .map_err(|error| format!("GetProtocolInfo: {error:?}"))?;
    println!("the renderer says that it accepts:");
    for entry in &sink {
        println!("  {entry}");
    }

    let page = ContentDirectory::new(&server)
        .map_err(|error| format!("ContentDirectory: {error:?}"))?
        .browse(&ObjectId::new(options.container.as_str()), options.skip)
        .await
        .map_err(|error| format!("Browse: {error:?}"))?;
    let tracks = choose_tracks(page.objects)?;
    for (number, track) in (1..).zip(&tracks) {
        println!(
            "track {number}: {} ({}), source: {}",
            track.item.title,
            minutes(track.duration),
            describe(track.resource.source_format)
        );
    }
    check_tracks(&tracks, options)?;

    let mut probe = Probe {
        amp: AvTransport::new(&renderer).map_err(|error| format!("AVTransport: {error:?}"))?,
        tracks,
        last: Observation::default(),
    };
    probe.poll().await;
    let is_free = matches!(
        probe.last.state,
        Some(TransportState::Stopped | TransportState::NoMedia)
    );
    if !is_free {
        return Err("the renderer is in use, or its state is not known".to_string());
    }
    if !options.play {
        println!("ready. Add --play to play the tracks");
        return Ok(());
    }

    // From here on, the renderer must get a `Stop` whatever happens.
    let result = tokio::select! {
        result = async {
            probe.play_both(options).await?;
            if options.extra_checks {
                probe.extra_checks(options.metadata).await;
            }
            Ok(())
        } => result,
        _ = tokio::signal::ctrl_c() => Err("interrupted".to_string()),
    };
    if !probe.stop().await {
        eprintln!("THE RENDERER DID NOT STOP. Stop it by hand");
    }
    result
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
    use dlna_ctl_upnp::didl::Unplayable;
    use dlna_ctl_upnp::source_format::FileType;
    use dlna_ctl_upnp::text::DisplayText;

    fn options(line: &str) -> Result<Options, String> {
        parse_options(line.split_whitespace().map(str::to_string))
    }

    fn item(name: &str, seconds: u64, rate: u32, bits: u32) -> Item {
        let url = format!("http://10.0.0.1/{name}");
        Item {
            id: ObjectId::new(name),
            title: DisplayText::new(name),
            artist: None,
            album: None,
            resource: Ok(Resource {
                url: HttpUrl::parse(&url, AddressPolicy::PrivateLan).unwrap(),
                protocol_info: "http-get:*:audio/flac:*".to_string(),
                duration: Some(Duration::from_secs(seconds)).filter(|time| !time.is_zero()),
                source_format: SourceFormat {
                    file_type: Some(FileType::Flac),
                    bits_per_second: Some(794_400),
                    sample_frequency_hz: Some(rate),
                    bits_per_sample: Some(bits),
                },
            }),
        }
    }

    fn tracks(first: Item, second: Item) -> Result<[Track; 2], String> {
        choose_tracks(vec![Object::Item(first), Object::Item(second)])
    }

    fn cd_tracks() -> [Track; 2] {
        tracks(item("a", 200, 44_100, 16), item("b", 200, 44_100, 16)).unwrap()
    }

    #[test]
    fn it_makes_no_sound_unless_asked() {
        let default = options("http://s http://r albums$1").unwrap();
        assert!(!default.play);
        assert!(default.seek && !default.arm_at_once && !default.hi_res);
        assert_eq!(default.metadata, MetadataLevel::Full);
        assert_eq!(default.container, "albums$1");
        assert!(options("s r c --play").unwrap().play);
    }

    #[test]
    fn each_variant_has_an_option() {
        let line = "--first 3 s --arm-at-once r --no-seek c --metadata none --hi-res";
        let all = options(line).unwrap();
        assert_eq!(all.skip, 2);
        assert!(all.arm_at_once && !all.seek && all.hi_res);
        assert_eq!(all.metadata, MetadataLevel::Nothing);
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
            "s r c --metadata",
            "s r c --metadata some",
        ] {
            assert!(options(line).is_err(), "{line}");
        }
    }

    #[test]
    fn two_playable_tracks_are_needed() {
        let good = || item("a", 200, 44_100, 16);
        assert!(tracks(good(), good()).is_ok());
        assert!(choose_tracks(vec![Object::Item(good())]).is_err());
        assert!(tracks(good(), item("b", 0, 44_100, 16)).is_err());
        let unplayable = Item {
            resource: Err(Unplayable::NoHttpResource),
            ..good()
        };
        assert!(tracks(unplayable, good()).is_err());
    }

    #[test]
    fn hi_res_needs_both_tracks_in_that_format() {
        let run_b = options("s r c --hi-res").unwrap();
        let hi_res = || item("a", 200, 192_000, 24);
        assert!(check_tracks(&tracks(hi_res(), hi_res()).unwrap(), &run_b).is_ok());
        for other in [item("b", 200, 96_000, 24), item("b", 200, 192_000, 16)] {
            let after = tracks(hi_res(), other.clone()).unwrap();
            let before = tracks(other, hi_res()).unwrap();
            assert!(check_tracks(&after, &run_b).is_err());
            assert!(check_tracks(&before, &run_b).is_err());
        }
    }

    #[test]
    fn a_short_first_track_cannot_have_a_seek() {
        let short = tracks(item("a", 49, 44_100, 16), item("b", 5, 44_100, 16)).unwrap();
        assert!(check_tracks(&short, &options("s r c").unwrap()).is_err());
        assert!(check_tracks(&short, &options("s r c --no-seek").unwrap()).is_ok());
    }

    #[test]
    fn a_url_is_compared_byte_for_byte() {
        let tracks = cd_tracks();
        let loaded = |uri: &str| Loaded::new(Some(uri.to_string()), &tracks);
        assert_eq!(loaded("http://10.0.0.1/a"), Loaded::First);
        assert_eq!(loaded("http://10.0.0.1/b"), Loaded::Second);
        assert_eq!(Loaded::new(None, &tracks), Loaded::Nothing);
        assert_eq!(
            loaded("http://10.0.0.1/%61\u{1b}").to_string(),
            r#"another URL, "http://10.0.0.1/%61\u{1b}""#
        );
    }

    #[test]
    fn only_changes_that_matter_are_reported() {
        let before = Observation {
            state: Some(TransportState::Playing),
            current: Some(Loaded::First),
            next: Some(Loaded::Second),
            position: Some(Duration::from_secs(199)),
        };
        let later = Observation {
            position: Some(Duration::from_secs(200)),
            ..before.clone()
        };
        assert!(changes(&before, &later).is_empty());

        let advanced = Observation {
            current: Some(Loaded::Second),
            next: Some(Loaded::Nothing),
            position: Some(Duration::ZERO),
            ..before.clone()
        };
        assert_eq!(
            changes(&before, &advanced),
            [
                "TrackURI: track 2",
                "NextURI: nothing",
                "position went back: 3:19 to 0:00"
            ]
        );
        assert_eq!(
            changes(&Observation::default(), &before),
            ["state: Playing", "TrackURI: track 1", "NextURI: track 2"]
        );
    }

    #[test]
    fn a_pause_starts_the_stretch_again() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let playing = Some(TransportState::Playing);
        assert_eq!(playing_since(None, playing, start), Some(start));
        assert_eq!(playing_since(Some(start), playing, later), Some(start));
        for other in [Some(TransportState::Transitioning), None] {
            assert_eq!(playing_since(Some(start), other, later), None);
        }
    }

    #[test]
    fn values_are_written_for_a_person() {
        let [track, _] = cd_tracks();
        assert_eq!(
            describe(track.resource.source_format),
            "FLAC, 16-bit, 44.1 kHz, 794 kbps"
        );
        assert_eq!(describe(SourceFormat::default()), "format not known");
        assert_eq!(
            clock(Duration::from_millis(86_400_000 + 3_723_004)),
            "01:02:03.004"
        );
    }
}
