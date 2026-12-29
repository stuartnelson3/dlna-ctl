//! Tells the desktop what plays, and takes its commands. Media widgets, media
//! keys and `playerctl` use this interface. It is called MPRIS.
//!
//! This is a client of its own, with its own [`Link`]. So the media keys of this
//! computer also work for a player on another one. The screen does not
//! know about it, and the program also works without D-Bus.
//!
//! MPRIS lets a program set any volume at once, and the amp drives speakers
//! directly. So the player goes down at once, but up only by a small step for
//! each request.

use std::collections::HashMap;
use std::io;
use std::time::{Duration, Instant};

use dlna_ctl_protocol::{Command, Current, NextTrack, Playback};
use zbus::connection::{Builder, Connection};
use zbus::fdo::{self, RequestNameFlags};
use zbus::object_server::{InterfaceRef, SignalEmitter};
use zbus::{ObjectPath, Variant};

use crate::link::{Link, Now};

const PATH: &str = "/org/mpris/MediaPlayer2";
const NAME: &str = "org.mpris.MediaPlayer2.dlna_ctl";
/// MPRIS wants this path if there is no track.
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

/// The amp reports whole seconds, so a smaller difference is no jump.
const JUMP: Duration = Duration::from_millis(1500);

/// Starts the interface on its own thread. If there is no D-Bus, only the log
/// says so.
pub fn start(link: Link) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::Builder::new()
        .name("mpris".to_string())
        .spawn(move || {
            let result = runtime.block_on(async {
                let bus = connect(Builder::session(), link.clone()).await?;
                follow(&bus, &link).await
            });
            if let Err(error) = result {
                log::warn!("no media controls for the desktop: {error}");
            }
        })?;
    Ok(())
}

async fn connect(bus: Builder<'_>, link: Link) -> zbus::Result<Connection> {
    let connection = bus
        .serve_at(PATH, Root)
        .serve_at(PATH, Player(link))
        .build()
        .await?;
    // The default flags let a later program take the name away.
    let flags = RequestNameFlags::DO_NOT_QUEUE;
    match connection.request_name_with_flags(NAME, flags).await {
        // The program can run twice. MPRIS wants this form of the name then.
        Err(zbus::Error::NameTaken) => {
            let name = format!("{NAME}.instance{}", std::process::id());
            connection.request_name_with_flags(name, flags).await?;
        }
        result => {
            result?;
        }
    }
    Ok(connection)
}

/// Tells the bus about each change, until the program ends.
async fn follow(bus: &Connection, link: &Link) -> zbus::Result<()> {
    let player = bus.object_server().interface(PATH).await?;

    let mut changes = link.subscribe();
    let mut old = State::new(&changes.borrow_and_update().clone(), Instant::now());
    while changes.changed().await.is_ok() {
        let now = Instant::now();
        let new = State::new(&changes.borrow_and_update().clone(), now);
        tell(&player, &old, &new, now).await?;
        old = new;
    }
    Ok(())
}

/// Sends a signal for each value that changed.
async fn tell(
    player: &InterfaceRef<Player>,
    old: &State,
    new: &State,
    now: Instant,
) -> zbus::Result<()> {
    let emitter = player.signal_emitter();
    let values = player.get().await;
    // The track comes first, so that no widget shows a state with an old title.
    if old.track != new.track {
        values.metadata_changed(emitter).await?;
    }
    if old.status != new.status {
        values.playback_status_changed(emitter).await?;
    }
    if old.can_go_next != new.can_go_next {
        values.can_go_next_changed(emitter).await?;
    }
    if old.can_go_previous != new.can_go_previous {
        values.can_go_previous_changed(emitter).await?;
    }
    if old.can_play != new.can_play {
        values.can_play_changed(emitter).await?;
    }
    if old.can_pause != new.can_pause {
        values.can_pause_changed(emitter).await?;
    }
    if old.can_seek != new.can_seek {
        values.can_seek_changed(emitter).await?;
    }
    if old.volume != new.volume {
        values.volume_changed(emitter).await?;
    }
    if let Some(position) = jump(old, new, now) {
        Player::seeked(emitter, microseconds(position)).await?;
    }
    Ok(())
}

// What the values mean. This part has no I/O.

/// What everybody can see, in the words of MPRIS.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "MPRIS has these values")]
struct State {
    status: &'static str,
    track: Option<Track>,
    position: Position,
    /// The volume, and the loudest one.
    volume: Option<(u16, u16)>,
    can_go_next: bool,
    can_go_previous: bool,
    can_play: bool,
    can_pause: bool,
    can_seek: bool,
    /// Another track plays in some seconds.
    is_leaving: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Track {
    path: String,
    title: String,
    artist: Option<String>,
    album: Option<String>,
    cover: Option<String>,
    length: Option<Duration>,
}

/// Where the track was at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Position {
    time: Duration,
    at: Instant,
    is_moving: bool,
}

impl Position {
    fn estimate(&self, now: Instant) -> Duration {
        if self.is_moving {
            self.time + now.saturating_duration_since(self.at)
        } else {
            self.time
        }
    }
}

impl State {
    fn new(all: &Now, now: Instant) -> Self {
        let view = &all.view;
        let snapshot = &view.state;
        // The music of another app is not ours to show or to control. A media
        // key must not end it by accident.
        // Without a connection, there is nothing to control.
        let is_ours = snapshot.playback != Playback::OtherApp && all.lost.is_none();
        let current = snapshot.current.as_ref().filter(|_| is_ours);
        let elapsed = now.saturating_duration_since(view.at);
        let position = current.and_then(|current| current.position);
        let is_active = is_ours
            && matches!(
                snapshot.playback,
                Playback::Starting | Playback::Waiting | Playback::Playing | Playback::Paused
            );
        let follows = snapshot
            .queue_index
            .is_some_and(|index| index + 1 < view.queue.entries.len());
        Self {
            status: match snapshot.playback {
                _ if !is_ours => "Stopped",
                // A widget then shows the button for a pause, which works.
                Playback::Starting | Playback::Waiting | Playback::Playing => "Playing",
                Playback::Paused => "Paused",
                Playback::Idle | Playback::Stopped | Playback::OtherApp => "Stopped",
            },
            track: current.map(track),
            position: Position {
                time: current
                    .and_then(|current| current.position_after(elapsed))
                    .unwrap_or_default(),
                at: now,
                is_moving: position.is_some_and(|position| position.is_moving),
            },
            volume: snapshot.volume.zip(snapshot.amp_max_volume),
            can_go_next: is_ours && (follows || snapshot.next != NextTrack::Nothing),
            can_go_previous: current.is_some() && snapshot.queue_index.is_some(),
            can_play: is_ours && (current.is_some() || !view.queue.entries.is_empty()),
            can_pause: is_active,
            can_seek: is_active && position.is_some(),
            is_leaving: snapshot.coming.as_ref().is_some_and(|coming| {
                current.is_none_or(|current| current.entry.number != coming.entry.number)
            }),
        }
    }
}

fn track(current: &Current) -> Track {
    let item = &current.entry;
    Track {
        path: format!("/dlna_ctl/track/{}", item.number),
        title: item.title.to_string(),
        artist: item.artist.as_ref().map(ToString::to_string),
        album: item.album.as_ref().map(ToString::to_string),
        cover: current.cover.clone(),
        length: current.duration.map(Into::into),
    }
}

fn metadata(track: Option<&Track>) -> HashMap<&'static str, Variant<'static>> {
    let path = track.map_or(NO_TRACK, |track| &track.path);
    let mut values = HashMap::new();
    if let Ok(path) = ObjectPath::try_from(path.to_string()) {
        values.insert("mpris:trackid", Variant::from(path));
    }
    let Some(track) = track else {
        return values;
    };
    values.insert("xesam:title", Variant::from(track.title.clone()));
    if let Some(artist) = &track.artist {
        values.insert("xesam:artist", Variant::from(vec![artist.clone()]));
    }
    if let Some(album) = &track.album {
        values.insert("xesam:album", Variant::from(album.clone()));
    }
    if let Some(cover) = &track.cover {
        values.insert("mpris:artUrl", Variant::from(cover.clone()));
    }
    if let Some(length) = track.length {
        values.insert("mpris:length", Variant::from(microseconds(length)));
    }
    values
}

fn microseconds(time: Duration) -> i64 {
    i64::try_from(time.as_micros()).unwrap_or(i64::MAX)
}

/// The new position, if a widget that counts by itself is wrong now.
fn jump(old: &State, new: &State, now: Instant) -> Option<Duration> {
    if new.track.is_none()
        || old.track.as_ref().map(|t| &t.path) != new.track.as_ref().map(|t| &t.path)
    {
        // A widget starts at zero for a new track.
        return (new.position.time >= JUMP).then_some(new.position.time);
    }
    let expected = old.position.estimate(now);
    let has_jumped = expected.abs_diff(new.position.time) >= JUMP;
    // A widget also counts during the start, while the amp is still silent.
    let has_started = new.position.is_moving && !old.position.is_moving;
    (has_jumped || has_started).then_some(new.position.time)
}

/// What a program can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request<'a> {
    Next,
    Previous,
    Play,
    Pause,
    PlayPause,
    Stop,
    /// Microseconds from here.
    Seek(i64),
    /// The path of the track, and microseconds from its start.
    SetPosition(&'a str, i64),
}

/// The command for a request. MPRIS says when a request has no effect.
fn command(request: Request, state: &State) -> Option<Command> {
    let length = state.track.as_ref().and_then(|track| track.length);
    let command = match request {
        Request::Next if state.can_go_next => Command::Next,
        Request::Previous if state.can_go_previous => Command::Previous,
        Request::Play if state.can_play => Command::Play,
        Request::Pause if state.can_pause => Command::Pause,
        Request::PlayPause if state.can_play => Command::Toggle,
        // It has no effect on the music of another app.
        Request::Stop => Command::Stop,
        Request::Seek(offset) if state.can_seek => {
            let time = Duration::from_micros(offset.unsigned_abs());
            let is_past_end = offset > 0
                && length.is_some_and(|length| state.position.time.saturating_add(time) > length);
            match offset {
                _ if is_past_end && state.can_go_next => Command::Next,
                0.. => Command::SeekForward(time.into()),
                _ => Command::SeekBack(time.into()),
            }
        }
        Request::SetPosition(path, position) if state.can_seek => {
            let position = Duration::from_micros(u64::try_from(position).ok()?);
            let is_current = state.track.as_ref().is_some_and(|track| track.path == path);
            let is_inside = length.is_none_or(|length| position <= length);
            // After a skip, the player would seek in the track that comes.
            if !is_current || !is_inside || state.is_leaving {
                return None;
            }
            Command::SeekTo(position.into())
        }
        _ => return None,
    };
    Some(command)
}

/// The volume from 0 to 1.
fn volume(state: &State) -> f64 {
    match state.volume {
        Some((volume, max)) if max > 0 => f64::from(volume) / f64::from(max),
        _ => 0.0,
    }
}

fn volume_command(wanted: f64, state: &State) -> Option<Command> {
    let (_, max) = state.volume?;
    if wanted.is_nan() {
        return None;
    }
    let volume = (wanted.clamp(0.0, 1.0) * f64::from(max)).round();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "it is from 0 to max"
    )]
    let volume = volume as u16;
    Some(Command::VolumeTowards(volume))
}

// The two D-Bus interfaces

struct Root;

#[zbus::interface(name = "org.mpris.MediaPlayer2", introspection_docs = false)]
impl Root {
    fn raise(&self) {}

    fn quit(&self) {}

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_quit(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn identity(&self) -> &'static str {
        "dlna-ctl"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player(Link);

impl Player {
    fn state(&self) -> State {
        State::new(&self.0.now(), Instant::now())
    }

    fn send(&self, request: Request) {
        if let Some(command) = command(request, &self.state()) {
            self.0.send(command);
        }
    }
}

// `spawn = false` keeps two quick key presses in their order.
#[zbus::interface(
    name = "org.mpris.MediaPlayer2.Player",
    introspection_docs = false,
    spawn = false
)]
impl Player {
    fn next(&self) {
        self.send(Request::Next);
    }

    fn previous(&self) {
        self.send(Request::Previous);
    }

    fn play(&self) {
        self.send(Request::Play);
    }

    fn pause(&self) {
        self.send(Request::Pause);
    }

    fn play_pause(&self) {
        self.send(Request::PlayPause);
    }

    fn stop(&self) {
        self.send(Request::Stop);
    }

    fn seek(&self, offset: i64) {
        self.send(Request::Seek(offset));
    }

    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        self.send(Request::SetPosition(track_id.as_str(), position));
    }

    fn open_uri(&self, _uri: &str) -> fdo::Result<()> {
        Err(fdo::Error::NotSupported("OpenUri".to_string()))
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &'static str {
        self.state().status
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<&'static str, Variant<'static>> {
        metadata(self.state().track.as_ref())
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        microseconds(self.state().position.time)
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        volume(&self.state())
    }

    #[zbus(property)]
    fn set_volume(&self, wanted: f64) {
        if let Some(command) = volume_command(wanted, &self.state()) {
            self.0.send(command);
        }
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.state().can_go_next
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.state().can_go_previous
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.state().can_play
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.state().can_pause
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.state().can_seek
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn can_control(&self) -> bool {
        true
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn maximum_rate(&self) -> f64 {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TestPlayer, flac, idle};
    use dlna_ctl_protocol::{Coming, Millis, Position as Reported};
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Stdio};
    use zbus::object_server::Interface;

    const fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    /// Track `index` of 3 plays, one minute from its start.
    fn playing(index: usize, at: Instant) -> Now {
        let mut now = idle(3);
        now.view.state.playback = Playback::Playing;
        now.view.state.queue_index = Some(index);
        now.view.state.current = Some(Current {
            entry: now.view.queue.entries[index].clone(),
            position: Some(Reported {
                time: Millis(60_000),
                is_moving: true,
            }),
            duration: Some(Millis(200_000)),
            source: flac(),
            cover: Some("http://10.0.0.1/cover".to_string()),
        });
        now.view.at = at;
        now
    }

    fn with(playback: Playback) -> State {
        let now = Instant::now();
        let mut snapshot = playing(1, now);
        snapshot.view.state.playback = playback;
        State::new(&snapshot, now)
    }

    #[test]
    fn every_state_has_a_word_of_mpris() {
        for (playback, status) in [
            (Playback::Idle, "Stopped"),
            (Playback::Starting, "Playing"),
            (Playback::Waiting, "Playing"),
            (Playback::Playing, "Playing"),
            (Playback::Paused, "Paused"),
            (Playback::Stopped, "Stopped"),
            (Playback::OtherApp, "Stopped"),
        ] {
            assert_eq!(with(playback).status, status, "{playback:?}");
        }
    }

    #[test]
    fn the_track_is_described() {
        let state = with(Playback::Playing);
        let values = metadata(state.track.as_ref());
        let path = state.track.unwrap().path;
        assert_eq!(values.len(), 6);
        let path = ObjectPath::try_from(path).unwrap();
        assert_eq!(values["mpris:trackid"], Variant::from(path));
        assert_eq!(values["mpris:length"], Variant::from(200_000_000_i64));
        assert_eq!(values["xesam:title"], Variant::from("track 2"));
        assert_eq!(values["xesam:artist"], Variant::from(vec!["The Artist"]));
        assert_eq!(values["xesam:album"], Variant::from("The Album"));
        let cover = "http://10.0.0.1/cover";
        assert_eq!(values["mpris:artUrl"], Variant::from(cover));
    }

    #[test]
    fn no_track_has_a_special_path() {
        let state = State::new(&idle(0), Instant::now());
        let values = metadata(state.track.as_ref());
        let path = ObjectPath::try_from(NO_TRACK).unwrap();
        assert_eq!(values, HashMap::from([("mpris:trackid", path.into())]));
        assert!(!state.can_play && !state.can_pause && !state.can_seek);
        assert!(!state.can_go_next && !state.can_go_previous);
    }

    #[test]
    fn the_same_track_twice_has_two_paths() {
        let now = Instant::now();
        let path = |index| State::new(&playing(index, now), now).track.unwrap().path;
        assert_ne!(path(0), path(1));
    }

    #[test]
    fn a_desktop_cannot_touch_the_music_of_another_app() {
        let state = with(Playback::OtherApp);
        assert_eq!(state.track, None);
        for request in [
            Request::Next,
            Request::Previous,
            Request::Play,
            Request::Pause,
            Request::PlayPause,
            Request::Seek(1),
        ] {
            assert_eq!(command(request, &state), None, "{request:?}");
        }
    }

    #[test]
    fn requests_become_commands() {
        let state = with(Playback::Playing);
        for (request, expected) in [
            (Request::Next, Command::Next),
            (Request::Previous, Command::Previous),
            (Request::Play, Command::Play),
            (Request::Pause, Command::Pause),
            (Request::PlayPause, Command::Toggle),
            (Request::Stop, Command::Stop),
            (Request::Seek(5_000_000), Command::SeekForward(Millis(5000))),
            (Request::Seek(-5_000_000), Command::SeekBack(Millis(5000))),
            // Past the end is the next track.
            (Request::Seek(141_000_000), Command::Next),
            (Request::Seek(i64::MAX), Command::Next),
        ] {
            assert_eq!(command(request, &state), Some(expected), "{request:?}");
        }
        let back = command(Request::Seek(i64::MIN), &state);
        assert!(matches!(back, Some(Command::SeekBack(_))));
    }

    #[test]
    fn a_position_must_be_in_the_current_track() {
        let state = with(Playback::Playing);
        let path = state.track.clone().unwrap().path;
        let set = |path: &str, position| command(Request::SetPosition(path, position), &state);
        assert_eq!(set(&path, 9_000_000), Some(Command::SeekTo(Millis(9000))));
        assert_eq!(
            set(&path, 200_000_000),
            Some(Command::SeekTo(Millis(200_000)))
        );
        assert_eq!(set(&path, 200_000_001), None);
        assert_eq!(set(&path, -1), None);
        // The track changed before the request arrived.
        assert_eq!(set("/dlna_ctl/track/99", 9_000_000), None);
    }

    #[test]
    fn a_position_is_not_for_the_track_that_comes() {
        let now = Instant::now();
        for (coming, is_accepted) in [(0, true), (1, false)] {
            let mut snapshot = playing(0, now);
            let entry = snapshot.view.queue.entries[coming].clone();
            snapshot.view.state.coming = Some(Coming {
                entry,
                position: Millis(50_000),
                seek_from: None,
            });
            let state = State::new(&snapshot, now);
            let path = &state.track.as_ref().unwrap().path;
            let command = command(Request::SetPosition(path, 9_000_000), &state);
            assert_eq!(command.is_some(), is_accepted);
        }
    }

    #[test]
    fn the_last_track_has_no_next_one() {
        let now = Instant::now();
        assert!(State::new(&playing(1, now), now).can_go_next);
        let last = State::new(&playing(2, now), now);
        assert!(!last.can_go_next && last.can_go_previous);
        // The current track is not in the queue any more, but one follows it.
        let mut removed = playing(2, now);
        removed.view.state.queue_index = None;
        removed.view.state.next = NextTrack::NoGap;
        assert!(State::new(&removed, now).can_go_next);
    }

    #[test]
    fn only_a_jump_is_told() {
        let start = Instant::now();
        let old = State::new(&playing(1, start), start);
        let later = start + seconds(10);
        // This is where the track should be after ten seconds.
        let position_at = |time: u64, is_moving| {
            let mut snapshot = playing(1, later);
            let position = snapshot
                .view
                .state
                .current
                .as_mut()
                .unwrap()
                .position
                .as_mut();
            let position = position.unwrap();
            position.time = Millis(time * 1000);
            position.is_moving = is_moving;
            State::new(&snapshot, later)
        };
        assert_eq!(jump(&old, &position_at(70, true), later), None);
        assert_eq!(jump(&old, &position_at(69, true), later), None);
        assert_eq!(jump(&old, &position_at(80, true), later), Some(seconds(80)));
        assert_eq!(jump(&old, &position_at(60, true), later), Some(seconds(60)));
        // After the silence of a start, the position is still the same.
        let starting = position_at(70, false);
        let new = position_at(70, true);
        assert_eq!(jump(&starting, &new, later), Some(seconds(70)));
        // Another track. A widget begins at zero by itself.
        let next = State::new(&playing(2, later), later);
        assert_eq!(jump(&old, &next, later), Some(seconds(60)));
    }

    /// Only a player gives a link.
    fn link(player: &TestPlayer) -> Link {
        let own = player.own();
        // A test can have a runtime already, so this has its own thread.
        std::thread::spawn(|| Link::start(own).unwrap())
            .join()
            .unwrap()
    }

    #[test]
    fn without_a_connection_there_is_nothing_to_control() {
        let now = Instant::now();
        let mut lost = playing(1, now);
        lost.lost = Some("It is gone.".to_string());
        let state = State::new(&lost, now);
        assert_eq!((state.status, &state.track), ("Stopped", &None));
        assert!(!state.can_play && !state.can_pause && !state.can_seek);
        assert!(!state.can_go_next && !state.can_go_previous);
    }

    /// A D-Bus of its own, so that a test does not touch the desktop.
    struct PrivateBus {
        daemon: Child,
        address: String,
    }

    impl PrivateBus {
        /// `None` if this computer has no `dbus-daemon`.
        fn start() -> Option<Self> {
            let mut daemon = std::process::Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let mut address = String::new();
            let output = daemon.stdout.take().unwrap();
            BufReader::new(output).read_line(&mut address).unwrap();
            let address = address.trim().to_string();
            Some(Self { daemon, address })
        }

        async fn connect(&self, link: Link) -> Connection {
            let bus = Builder::address(self.address.as_str());
            connect(bus, link).await.unwrap()
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    #[tokio::test]
    async fn a_second_program_gets_its_own_name() {
        let Some(bus) = PrivateBus::start() else {
            eprintln!("skipped: there is no dbus-daemon");
            return;
        };
        let player = TestPlayer::new();
        let first = bus.connect(link(&player)).await;
        let second = bus.connect(link(&player)).await;
        let owner = async |name: String| {
            let reply = first
                .call_method(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    Some("org.freedesktop.DBus"),
                    "GetNameOwner",
                    &name,
                )
                .await
                .unwrap();
            reply.body().deserialize::<String>().unwrap()
        };
        assert_eq!(
            owner(NAME.to_string()).await,
            first.unique_name().unwrap().as_str()
        );
        assert_eq!(
            owner(format!("{NAME}.instance{}", std::process::id())).await,
            second.unique_name().unwrap().as_str()
        );
    }

    #[test]
    fn a_volume_is_a_part_of_the_loudest() {
        let mut state = with(Playback::Playing);
        assert!((volume(&state) - 0.24).abs() < 1e-9);
        for (wanted, expected) in [
            (0.3, 30),
            (0.249, 25),
            (0.0, 0),
            (-1.0, 0),
            (7.0, 100),
            (f64::INFINITY, 100),
        ] {
            let command = volume_command(wanted, &state);
            assert_eq!(command, Some(Command::VolumeTowards(expected)), "{wanted}");
        }
        assert_eq!(volume_command(f64::NAN, &state), None);
        state.volume = Some((10, 40));
        assert!((volume(&state) - 0.25).abs() < 1e-9);
        state.volume = None;
        assert!(volume(&state).abs() < 1e-9);
        assert_eq!(volume_command(0.1, &state), None);
    }

    #[test]
    fn only_the_volume_can_be_written() {
        let mut text = String::new();
        Player(link(&TestPlayer::new())).introspect_to_writer(&mut text, 0);
        let writable: Vec<&str> = text.lines().filter(|l| l.contains("write")).collect();
        assert!(
            writable.len() == 1 && writable[0].contains("Volume"),
            "{text}"
        );
    }
}
