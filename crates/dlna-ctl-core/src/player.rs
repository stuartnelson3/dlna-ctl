//! Every playback decision, in one function without I/O.
//!
//! [`step`] takes the state, the time and one [`Input`]. It gives the new state
//! and a list of [`Effect`]s. A driver runs the effects and feeds each result
//! back in. `docs/DESIGN.md` explains the rules.

use std::time::Duration;

use dlna_ctl_upnp::address::HttpUrl;
use dlna_ctl_upnp::av_transport::TransportState;
use dlna_ctl_upnp::flac_track::FlacTrackError;
use dlna_ctl_upnp::rendering_control::VolumeRange;
use dlna_ctl_upnp::stream_server::OpenError;

use crate::library::LibraryError;
use crate::pacing::{Pace, Progress};
use crate::queue::{Entry, EntryId, Queue, Track};
use crate::saved::SavedPlace;
use crate::stream::{Failure, LastPosition, Place, Segment, Source, Stream, Unfit};

/// How long the amp can report an old state after a command.
const SETTLE: Duration = Duration::from_secs(3);
/// The longest wait for the first `PLAYING`. The SA2 needed up to 9.5 s.
const START_LIMIT: Duration = Duration::from_secs(20);
/// The longest wait for a media server that is away. Later than that, music
/// would be a surprise.
const SERVER_LIMIT: Duration = Duration::from_secs(120);
/// Before the next try. The feeder also tries for some seconds each time.
const SERVER_PAUSE: Duration = Duration::from_secs(2);
const POLL_PLAYING: Duration = Duration::from_secs(1);
const POLL_IDLE: Duration = Duration::from_secs(2);
/// Someone can change the volume at the amp.
const READ_VOLUME: Duration = Duration::from_secs(2);
/// After this time without our music, nobody remembers how loud it was.
const LONG_SILENCE: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY_AFTER: Duration = Duration::from_millis(500);
const MAX_RETRIES: u32 = 3;
const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// How long to wait for the next key press before a seek starts a new stream,
/// and before a seek or a skip changes a stream.
const KEY_PAUSE: Duration = Duration::from_millis(300);
/// A seek stops this long before the end of a track.
const SEEK_END: Duration = Duration::from_secs(1);
const VOLUME_STEP: u16 = 2;
/// The time between a `Pause` and a `Play`, in any order. For up to 2 s, the SA2
/// accepts the second one and does nothing.
const PAUSE_GAP: Duration = Duration::from_millis(2500);
/// How long to wait with a `Stop` after a `Play`. For 0.1 s, the SA2 accepts it
/// and then plays anyway.
const STOP_AFTER_PLAY: Duration = Duration::from_millis(500);
/// How long the amp can report the volume from before a change. The SA2 needs
/// up to 0.4 s.
const VOLUME_SETTLE: Duration = Duration::from_secs(1);
/// A desktop asks for a volume and not for a step. One wrong request must
/// not be loud.
const MAX_RISE: u16 = 5;

/// What the user wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Play,
    Pause,
    /// Pause if it plays, or else play.
    TogglePause,
    Stop,
    Next,
    Previous,
    Jump(EntryId),
    /// To a position in the current track.
    SeekTo(Duration),
    SeekForward(Duration),
    SeekBack(Duration),
    VolumeUp,
    VolumeDown,
    /// Goes towards this volume. Down at once, and up by one small step.
    VolumeTowards(u16),
    /// Adds to the end of the queue. This does not start the music.
    Add(Vec<Track>),
    /// Adds directly after the current track. This does not start the music.
    AddNext(Vec<Track>),
    /// Puts these in the place of the queue, and plays them.
    Replace(Vec<Track>),
    /// The sound goes on if it is the current track.
    Remove(EntryId),
    /// Changes places with the entry above. The sound does not change.
    MoveUp(EntryId),
    /// Changes places with the entry below. The sound does not change.
    MoveDown(EntryId),
    /// The current track plays to its end.
    Clear,
    /// Fills an empty queue with the one from the last time. The music does not
    /// start, but `Play` goes on at this place.
    Restore(SavedPlace),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// Only the time changed.
    Tick,
    Command(Command),
    /// The result of the request with this number.
    Done(u64, Result<Reply, AmpError>),
    /// Something happened to the stream with this generation.
    Stream(u64, News),
    /// Something else went wrong, and the user should know.
    Problem(PlayerError),
    /// Stop the music, and accept no more commands.
    Shutdown,
}

/// What the amp said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// It did what the request asked for.
    Accepted,
    Poll(Poll),
    /// Each value is missing if the amp does not give it.
    Volume {
        volume: Option<u16>,
        range: Option<VolumeRange>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Poll {
    pub state: TransportState,
    pub track_uri: Option<String>,
    pub position: Option<Duration>,
    pub duration: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmpError {
    /// The amp refused, with this UPnP code if it sent one.
    Fault(Option<u32>),
    /// Nobody knows whether the amp got the request.
    NoReply,
}

/// What the feeder says about a joined stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum News {
    /// The port is open, and the first audio is there.
    Ready(HttpUrl),
    PortFailed(OpenError),
    /// The amp asked for the stream.
    Opened,
    /// The audio of this track begins here.
    TrackStarted(Segment),
    /// The stream goes on as [`Effect::GoOn`] with this number asked for.
    WentOn {
        number: u64,
        segment: Segment,
    },
    /// This change needs a new stream.
    CannotGoOn(u64),
    /// All of the last track is sent, up to this place in the stream. The
    /// feeder waits for [`Effect::Append`].
    TrackSent(Duration),
    /// This track cannot follow in the stream, which ends here.
    DoesNotFit {
        entry: EntryId,
        reason: Unfit,
        end: Duration,
    },
    /// This track cannot be read any further. The stream ends here.
    TrackFailed {
        entry: Entry,
        error: FlacTrackError,
        end: Duration,
    },
}

/// Something for the driver to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Needs exactly one [`Input::Done`] with the same number. There is never
    /// a second one before that, except after [`Input::Shutdown`].
    Request(u64, AmpRequest),
    /// Opens a port and sends this track. The stream before it ends.
    OpenStream {
        generation: u64,
        place: Place,
    },
    /// The answer to [`News::TrackSent`]. `None` ends the stream.
    Append(Option<Entry>),
    /// Goes on at this place in the same stream. The old track flows until the
    /// new one is open. A newer number takes the place of an older one.
    GoOn {
        number: u64,
        place: Place,
    },
    /// The amp plays, so nobody else needs the port.
    ClosePort,
    CloseStream,
    /// The answer to [`Input::Shutdown`].
    Finished(StopResult),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmpRequest {
    /// The entry gives the metadata.
    SetUri(HttpUrl, Entry),
    Play,
    Pause,
    Stop,
    Seek(Duration),
    GetVolume,
    SetVolume(u16),
    Poll,
}

impl AmpRequest {
    /// For the log.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::SetUri(..) => "SetAVTransportURI",
            Self::Play => "Play",
            Self::Pause => "Pause",
            Self::Stop => "Stop",
            Self::Seek(_) => "Seek",
            Self::GetVolume => "GetVolume",
            Self::SetVolume(_) => "SetVolume",
            Self::Poll => "poll",
        }
    }

    /// Whether it changes nothing on the amp.
    fn is_read(&self) -> bool {
        matches!(self, Self::Poll | Self::GetVolume)
    }
}

/// How a quit ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopResult {
    /// The amp confirmed it.
    Stopped,
    /// The amp did not play music from this program.
    NothingToStop,
    NotConfirmed,
}

/// Something that the user should know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerError {
    /// The amp does not answer, so the command had no effect.
    Offline,
    PortFailed(OpenError),
    /// The amp accepted the stream, but never asked for it. A firewall is the
    /// likely cause. The SA2 also does this for two minutes after a lost
    /// connection.
    NeverOpened,
    DidNotStart,
    /// The amp refused a command, with this UPnP code if it sent one.
    Refused(Option<u32>),
    StopNotConfirmed,
    TrackFailed(Entry, FlacTrackError),
    /// The amp stopped before the end of the track, and not because of us. It
    /// lost the connection, or someone used another remote.
    StoppedEarly,
    /// The track stopped, and nobody knows whether that was its end.
    LengthUnknown,
    /// The amp gives no volume or no range, so a change is not safe.
    VolumeUnknown,
    QueueFull,
    /// A container has no track that the amp can play.
    NothingToAdd,
    Library(LibraryError),
    /// The media server has none of the tracks from the last time yet.
    SavedQueueWaits,
    /// This many tracks from the last time are no longer on the media server.
    SavedTracksMissing(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Phase {
    /// The amp has nothing from us, or the queue is over.
    Idle,
    /// A stream is on its way. We wait for the first `PLAYING`.
    Starting(Starting),
    /// The amp plays our stream, or our direct track is on pause.
    Following(Following),
    /// The music must end, and then this phase follows.
    Stopping(Halt),
    /// We stopped our joined stream, and know where to go on.
    Paused(Place),
    /// The current track does not play. If it is a direct one, someone else
    /// can start it again.
    Stopped(Option<Stream>),
    /// Another app uses the amp.
    Detached,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Halt {
    Idle,
    Paused(Place),
    Stopped,
}

impl Halt {
    fn phase(self) -> Phase {
        match self {
            Self::Idle => Phase::Idle,
            Self::Paused(place) => Phase::Paused(place),
            Self::Stopped => Phase::Stopped(None),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Starting {
    pub(crate) stream: Stream,
    stage: Stage,
    /// Do not send the next request before this time.
    not_before: Duration,
    retries: u32,
    is_opened: bool,
    /// The media server is away. This start tries again until it is back.
    outage: Option<Outage>,
}

/// Why a start waits for the media server, and how long.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Outage {
    until: Duration,
    /// What the user sees after that.
    error: PlayerError,
}

impl Starting {
    /// Whether the amp got nothing of this start, because the media server is
    /// away.
    pub(crate) fn is_waiting(&self) -> bool {
        self.outage.is_some() && matches!(self.stage, Stage::Clear | Stage::Port)
    }
}

/// What a start waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The end of the old music. Then the port, for a joined stream.
    Clear,
    /// The URL of the port. It comes with the first audio.
    Port,
    /// `SetAVTransportURI`
    Load,
    /// `Play`
    Play,
    /// The first `PLAYING`.
    Sound {
        since: Duration,
        /// Whether the amp left the state that it had before.
        has_changed: bool,
        /// Whether it plays the music of another app now.
        is_taken: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Following {
    pub(crate) stream: Stream,
    /// The number of the segment that the cursor of the queue stands for.
    segment: usize,
    pub(crate) last: LastPosition,
    /// The base to estimate where the sound is. Only the feeder uses it.
    sound: Progress,
    /// Only a direct track can be on pause.
    pub(crate) is_paused: bool,
    /// Until then, the amp can still report the state before our command.
    settles_at: Duration,
    /// The user wants this, and the amp does not know it yet.
    pause_wanted: Option<bool>,
    /// Do not send `Pause` or `Play` before this time.
    pause_not_before: Duration,
    pause_retries: u32,
    seek_wanted: Option<Duration>,
    /// Another place in the music that the sound did not reach yet.
    change: Option<Change>,
}

/// A skip or a seek inside a joined stream. The old track plays on until the
/// new one arrives, but the cursor of the queue is already at the new one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Change {
    number: u64,
    place: Place,
    /// Where the sound was at the first of several seeks in this track.
    seek_from: Option<Duration>,
    stage: ChangeStage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChangeStage {
    /// Another key press can still follow until then.
    Waiting(Duration),
    /// The feeder opens the track.
    Opening,
    /// It is in the stream, as the segment with this number.
    Sent(usize),
}

impl Change {
    fn is_sent(&self) -> bool {
        matches!(self.stage, ChangeStage::Sent(_))
    }
}

impl Following {
    /// The number of the segment that plays.
    pub(crate) fn segment(&self) -> usize {
        self.segment
    }

    /// The position in the current track.
    pub(crate) fn place(&self) -> Option<Place> {
        let position = self.last.reported?.position;
        self.stream.place_at(position)
    }

    /// Where the sound will be soon, and whether that is in the stream.
    pub(crate) fn coming(&self) -> Option<(&Place, bool)> {
        let change = self.change.as_ref()?;
        Some((&change.place, change.is_sent()))
    }

    pub(crate) fn seek_from(&self) -> Option<Duration> {
        self.change.as_ref()?.seek_from
    }

    /// The start of a seek to this place. `None` if it is in another track.
    fn start_of_seek(&self, to: &Place) -> Option<Duration> {
        let is_same_track = |place: &Place| place.entry.id == to.entry.id;
        match &self.change {
            Some(change) if is_same_track(&change.place) => change.seek_from,
            _ => self
                .place()
                .filter(is_same_track)
                .map(|place| place.position),
        }
    }

    /// The place that the user wants to hear.
    fn wanted_place(&self) -> Option<Place> {
        let coming = self.change.as_ref().map(|change| change.place.clone());
        coming.or_else(|| self.place())
    }

    /// Whether the stream can go on at this place, as far as we know now.
    fn can_go_on_at(&self, place: &Place) -> bool {
        self.stream.source == Source::Joined
            && self.stream.end.is_none()
            && self.last.reported.is_some()
            && place.entry.track.is_flac()
    }

    /// Whether this can be our own command that the amp does not show yet.
    fn is_old(&self, state: TransportState, now: Duration) -> bool {
        let expected = if self.is_paused {
            TransportState::Paused
        } else {
            TransportState::Playing
        };
        now < self.settles_at && state != expected
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Link {
    Online,
    Offline { retry_at: Duration, delay: Duration },
}

/// The wishes of the user for the volume.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VolumeRules {
    /// The volume of the first sound. After a long silence, the most for the
    /// next one.
    pub start: Option<u16>,
    /// A limit below the one of the amp.
    pub max: Option<u16>,
}

/// What the volume must be before our next sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VolumeCheck {
    /// The first sound of the program.
    Exactly(u16),
    /// After an outage, because the SA2 can come back with another volume. And
    /// after a long silence.
    AtMost(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VolumeChange {
    Up,
    Down,
    Towards(u16),
    /// The new value is known.
    To(u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InFlight {
    number: u64,
    generation: u64,
    request: AmpRequest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerState {
    now: Duration,
    pub(crate) queue: Queue,
    pub(crate) phase: Phase,
    /// Counts the streams.
    generation: u64,
    /// Counts the changes inside streams.
    changes: u64,
    link: Link,
    /// What the amp does, from its last report or from a command that it
    /// accepted since then.
    transport: Option<TransportState>,
    /// The URL that we put on the amp last.
    loaded: Option<HttpUrl>,
    /// The amp did not confirm our last `Stop`, so it can still play `loaded`.
    has_failed_stop: bool,
    /// Do not send `Stop` before this time.
    stop_not_before: Duration,
    /// Whether the driver has a stream.
    has_stream: bool,
    /// The amp ran out of audio in the middle of a stream.
    has_run_dry: bool,
    in_flight: Option<InFlight>,
    requests: u64,
    poll_at: Duration,
    pub(crate) volume: Option<u16>,
    /// The loudest that the amp can be.
    pub(crate) amp_max_volume: Option<u16>,
    volume_rules: VolumeRules,
    volume_wanted: Option<VolumeChange>,
    /// It waits for our next sound, because something else can use the amp
    /// until then, such as a record.
    volume_check: Option<VolumeCheck>,
    /// When our music last played, or someone last chose a volume.
    volume_known_at: Duration,
    read_volume_at: Duration,
    /// Until then, our own value is the right one.
    volume_settles_at: Duration,
    pub(crate) error: Option<PlayerError>,
    shutdown: Option<StopResult>,
    is_finished: bool,
}

/// Gives the next state, and what to do now. `now` is the time since the
/// program started. It never goes back.
pub fn step(mut state: PlayerState, now: Duration, input: Input) -> (PlayerState, Vec<Effect>) {
    state.now = now;
    let mut effects = Vec::new();
    state.observe(input, &mut effects);
    while let Some(effect) = state.next_effect() {
        effects.push(effect);
    }
    (state, effects)
}

impl PlayerState {
    pub fn new(volume_rules: VolumeRules) -> Self {
        Self {
            now: Duration::ZERO,
            queue: Queue::default(),
            phase: Phase::Idle,
            generation: 0,
            changes: 0,
            link: Link::Online,
            transport: None,
            loaded: None,
            has_failed_stop: false,
            stop_not_before: Duration::ZERO,
            has_stream: false,
            has_run_dry: false,
            in_flight: None,
            requests: 0,
            poll_at: Duration::ZERO,
            volume: None,
            amp_max_volume: None,
            volume_rules,
            volume_wanted: None,
            volume_check: volume_rules.start.map(VolumeCheck::Exactly),
            volume_known_at: Duration::ZERO,
            read_volume_at: Duration::ZERO,
            volume_settles_at: Duration::ZERO,
            error: None,
            shutdown: None,
            is_finished: false,
        }
    }

    pub fn is_offline(&self) -> bool {
        matches!(self.link, Link::Offline { .. })
    }

    /// What the feeder needs to know.
    pub fn pace(&self) -> Pace {
        Pace {
            sound: match &self.phase {
                Phase::Following(following) => Some(following.sound),
                _ => None,
            },
            has_run_dry: self.has_run_dry,
        }
    }

    // What do we now know and want?

    fn observe(&mut self, input: Input, effects: &mut Vec<Effect>) {
        self.check_long_silence();
        match input {
            Input::Tick => {}
            Input::Command(command) if self.shutdown.is_none() => self.command(command),
            Input::Command(_) => {}
            Input::Done(number, result) => self.done(number, result, effects),
            Input::Stream(generation, news) if generation == self.generation => {
                self.news(news, effects);
            }
            Input::Stream(..) => {}
            Input::Problem(error) => self.error = Some(error),
            Input::Shutdown => self.shut_down(),
        }
        self.check_start_limit();
        self.check_server_limit();
    }

    fn command(&mut self, command: Command) {
        self.error = None;
        // Most changes to the queue need no amp.
        match command {
            Command::Add(tracks) => {
                let fits = self.queue.add(tracks);
                return self.check_room(fits);
            }
            Command::AddNext(tracks) => {
                let fits = self.queue.add_next(tracks);
                return self.check_room(fits);
            }
            Command::Restore(saved) => return self.restore(saved),
            Command::MoveUp(id) => return self.queue.move_up(id),
            Command::MoveDown(id) => return self.queue.move_down(id),
            Command::Remove(id) if !self.is_current(id) => return self.queue.remove(id),
            Command::Remove(id) if !self.has_music() => return self.remove_current(id),
            Command::Clear if !self.has_music() => {
                self.queue.clear();
                return self.end_queue();
            }
            _ if self.is_offline() => {
                self.error = Some(PlayerError::Offline);
                self.try_again_soon();
                return;
            }
            _ => {}
        }
        match command {
            Command::Play => self.play(),
            Command::Pause => self.pause(),
            Command::TogglePause if self.is_playing() => self.pause(),
            Command::TogglePause => self.play(),
            Command::Stop => self.stop(),
            Command::Next => match self.queue.next() {
                Some(index) => self.play_index(index),
                None => self.end_queue(),
            },
            Command::Previous => {
                if let Some(index) = self.queue.previous() {
                    self.play_index(index);
                }
            }
            Command::Jump(id) => {
                if let Some(index) = self.queue.index_of(id) {
                    self.play_index(index);
                }
            }
            Command::SeekTo(position) => self.seek(|_| position),
            Command::SeekForward(time) => self.seek(|position| position.saturating_add(time)),
            Command::SeekBack(time) => self.seek(|position| position.saturating_sub(time)),
            Command::VolumeUp => self.change_volume(VolumeChange::Up),
            Command::VolumeDown => self.change_volume(VolumeChange::Down),
            // The last wish of a slider counts, and not the first.
            Command::VolumeTowards(volume) => {
                self.volume_wanted = Some(VolumeChange::Towards(volume));
            }
            Command::Replace(tracks) if !tracks.is_empty() => {
                self.queue.clear();
                let fits = self.queue.add(tracks);
                self.check_room(fits);
                self.play_index(0);
            }
            Command::Replace(_) => {}
            Command::Remove(id) => self.remove_current(id),
            Command::Clear => {
                self.queue.clear();
                self.end_queue();
            }
            // Done above.
            Command::Add(_)
            | Command::AddNext(_)
            | Command::MoveUp(_)
            | Command::MoveDown(_)
            | Command::Restore(_) => {}
        }
    }

    /// This works like a pause, so nothing goes to the amp.
    fn restore(&mut self, saved: SavedPlace) {
        if !self.queue.entries().is_empty() {
            return;
        }
        self.queue.restore(saved.tracks, saved.cursor);
        let current = self.queue.current().and_then(|index| self.queue.get(index));
        if let (Phase::Idle, Some(entry)) = (&self.phase, current) {
            let resource = &entry.track.resource;
            let end = resource.duration.unwrap_or(Duration::MAX);
            let position = if entry.track.is_flac() {
                saved.position.min(end.saturating_sub(SEEK_END))
            } else {
                // A direct track cannot start in the middle.
                Duration::ZERO
            };
            self.phase = Phase::Paused(Place {
                entry: entry.clone(),
                position,
            });
        }
    }

    /// Whether the amp has music from us, which must end before a silence.
    fn has_music(&self) -> bool {
        match self.phase {
            Phase::Starting(_) | Phase::Following(_) | Phase::Stopping(_) => true,
            // Nobody knows whether the amp got the last `Play`.
            Phase::Stopped(Some(_)) => self.has_sound(),
            Phase::Idle | Phase::Paused(_) | Phase::Stopped(None) => {
                self.has_failed_stop && (self.transport.is_none() || self.has_sound())
            }
            Phase::Detached => false,
        }
    }

    /// Ends the music. Nobody waits for the state after a `Stop` that failed,
    /// so this tries again.
    fn halt(&mut self, halt: Halt) {
        if self.has_failed_stop {
            self.transport.get_or_insert(TransportState::Other);
        }
        self.phase = Phase::Stopping(halt);
    }

    fn is_current(&self, id: EntryId) -> bool {
        let current = self.queue.current();
        current.is_some() && current == self.queue.index_of(id)
    }

    /// The next track takes the place of the current one. It plays only if the
    /// current one did.
    fn remove_current(&mut self, id: EntryId) {
        let was_playing = self.is_playing();
        self.queue.remove(id);
        match self.queue.next() {
            Some(index) if was_playing => self.play_index(index),
            Some(_) if self.phase == Phase::Detached => {}
            Some(index) => {
                self.queue.go_to(index);
                // Nobody can start the removed track again.
                if self.has_music() {
                    self.halt(Halt::Stopped);
                } else {
                    self.phase = Phase::Stopped(None);
                }
            }
            None => self.end_queue(),
        }
    }

    fn check_room(&mut self, fits: bool) {
        if !fits {
            self.error = Some(PlayerError::QueueFull);
        }
    }

    /// Whether the user hears music from us, or soon will.
    pub(crate) fn is_playing(&self) -> bool {
        match &self.phase {
            Phase::Starting(_) => true,
            Phase::Following(following) => {
                let is_paused = following.pause_wanted.or(self.pause_on_its_way());
                !is_paused.unwrap_or(following.is_paused)
            }
            _ => false,
        }
    }

    /// What the request that is on its way does to a direct track.
    fn pause_on_its_way(&self) -> Option<bool> {
        let flight = self.in_flight.as_ref()?;
        match flight.request {
            _ if flight.generation != self.generation => None,
            AmpRequest::Pause => Some(true),
            AmpRequest::Play => Some(false),
            _ => None,
        }
    }

    fn play(&mut self) {
        let on_its_way = self.pause_on_its_way();
        match &mut self.phase {
            Phase::Starting(_) => {}
            Phase::Following(following) => {
                let is_paused = on_its_way.unwrap_or(following.is_paused);
                following.pause_wanted = is_paused.then_some(false);
            }
            Phase::Paused(place) | Phase::Stopping(Halt::Paused(place)) => {
                let place = place.clone();
                self.start(place);
            }
            Phase::Idle | Phase::Stopped(_) | Phase::Detached | Phase::Stopping(_) => {
                if let Some(index) = self.queue.resume() {
                    self.play_index(index);
                }
            }
        }
    }

    fn pause(&mut self) {
        let on_its_way = self.pause_on_its_way();
        match &mut self.phase {
            Phase::Starting(starting) => {
                if let Some(place) = starting.stream.first_place() {
                    self.phase = Phase::Stopping(Halt::Paused(place));
                }
            }
            Phase::Following(following) if following.stream.source == Source::Direct => {
                let is_paused = on_its_way.unwrap_or(following.is_paused);
                following.pause_wanted = (!is_paused).then_some(true);
            }
            Phase::Following(following) => {
                // Without a position, go on at the start of the track.
                let first = following.stream.first_place();
                if let Some(place) = following.wanted_place().or(first) {
                    self.phase = Phase::Stopping(Halt::Paused(place));
                }
            }
            _ => {}
        }
    }

    fn stop(&mut self) {
        if self.has_music() {
            self.halt(Halt::Stopped);
        } else if matches!(self.phase, Phase::Paused(_)) {
            self.phase = Phase::Stopped(None);
        }
    }

    /// Every track played, or the user skipped the last one.
    fn end_queue(&mut self) {
        self.queue.finish();
        if self.has_music() {
            self.halt(Halt::Idle);
        } else if self.phase != Phase::Detached {
            self.phase = Phase::Idle;
        }
    }

    /// The user wants to hear this entry of the queue from its beginning.
    fn play_index(&mut self, index: usize) {
        if let Some(place) = self.go_to(index) {
            self.go_on_at(place);
        }
    }

    /// Moves the cursor. Gives the beginning of this entry.
    fn go_to(&mut self, index: usize) -> Option<Place> {
        self.queue.go_to(index);
        Some(Place {
            entry: self.queue.get(index)?.clone(),
            position: Duration::ZERO,
        })
    }

    /// A joined stream goes on at this place if it can. Then there is no
    /// silence. Everything else needs a new start.
    fn go_on_at(&mut self, place: Place) {
        match &mut self.phase {
            // With so much audio on the amp, a new stream is faster.
            Phase::Following(following) if following.can_go_on_at(&place) && !self.has_run_dry => {
                self.changes += 1;
                following.change = Some(Change {
                    number: self.changes,
                    seek_from: following.start_of_seek(&place),
                    place,
                    stage: ChangeStage::Waiting(self.now + KEY_PAUSE),
                });
            }
            _ => self.start(place),
        }
    }

    fn start(&mut self, place: Place) {
        let source = if place.entry.track.is_flac() {
            Source::Joined
        } else {
            Source::Direct
        };
        self.start_from(source, place);
    }

    /// From here on, all news of the stream before this one is old.
    fn start_from(&mut self, source: Source, place: Place) {
        self.generation += 1;
        self.phase = Phase::Starting(Starting {
            stream: Stream::new(source, place.entry, place.position),
            stage: Stage::Clear,
            not_before: Duration::ZERO,
            retries: 0,
            is_opened: false,
            outage: None,
        });
    }

    /// `target` gives the new position in the track from the old one.
    fn seek(&mut self, target: impl Fn(Duration) -> Duration) {
        let now = self.now;
        let place = match &self.phase {
            Phase::Starting(starting) => starting.stream.first_place(),
            Phase::Following(following) if following.stream.source == Source::Joined => {
                following.wanted_place()
            }
            Phase::Following(following) => {
                // Another press counts from the target of the one before it.
                let on_its_way = match &self.in_flight {
                    Some(InFlight {
                        request: AmpRequest::Seek(position),
                        ..
                    }) => Some(*position),
                    _ => None,
                };
                let target = following.seek_wanted.or(on_its_way);
                following.place().map(|place| Place {
                    position: target.unwrap_or(place.position),
                    ..place
                })
            }
            Phase::Paused(place) => Some(place.clone()),
            _ => None,
        };
        let Some(mut place) = place else {
            return;
        };
        place.position = target(place.position);
        if let Some(duration) = place.entry.track.resource.duration {
            place.position = place.position.min(duration.saturating_sub(SEEK_END));
        }
        match &mut self.phase {
            Phase::Following(following) if following.stream.source == Source::Direct => {
                following.seek_wanted = Some(place.position);
            }
            // A direct track cannot start in the middle.
            Phase::Starting(starting) if starting.stream.source == Source::Direct => {}
            Phase::Starting(_) | Phase::Following(_) => {
                self.go_on_at(place);
                if let Phase::Starting(starting) = &mut self.phase {
                    starting.not_before = now + KEY_PAUSE;
                }
            }
            Phase::Paused(paused) if paused.entry.track.is_flac() => *paused = place,
            _ => {}
        }
    }

    /// One key press is one change. Another press before the end of this one
    /// has no effect, so a held key cannot build up a jump.
    fn change_volume(&mut self, change: VolumeChange) {
        self.volume_wanted.get_or_insert(change);
    }

    /// Asks for this volume or less before the next sound.
    fn check_at_most(&mut self, volume: u16) {
        self.volume_check = Some(match self.volume_check {
            Some(VolumeCheck::AtMost(other)) => VolumeCheck::AtMost(volume.min(other)),
            Some(VolumeCheck::Exactly(start)) => VolumeCheck::Exactly(start),
            None => VolumeCheck::AtMost(volume),
        });
    }

    fn check_long_silence(&mut self) {
        let is_long = self.now.saturating_sub(self.volume_known_at) >= LONG_SILENCE;
        if self.is_playing() {
            self.volume_known_at = self.now;
        } else if is_long {
            self.volume_known_at = self.now;
            if let Some(start) = self.volume_rules.start {
                self.check_at_most(start);
            }
        }
    }

    /// Whether the volume must be right now. Before a start, the amp must be
    /// quiet, so that nobody hears the change in the music of another app.
    fn is_volume_check_due(&self) -> bool {
        let is_ours = match &self.phase {
            Phase::Starting(starting) => starting.stage != Stage::Clear || !self.has_sound(),
            Phase::Following(_) => true,
            _ => false,
        };
        let is_possible = !self.is_offline() && self.shutdown.is_none();
        self.volume_check.is_some() && is_ours && is_possible
    }

    fn shut_down(&mut self) {
        if self.shutdown.is_some() {
            return;
        }
        self.shutdown = Some(StopResult::NothingToStop);
        self.volume_wanted = None;
        self.volume_check = None;
        // A read changes nothing on the amp, so its result does not matter.
        self.in_flight.take_if(|flight| flight.request.is_read());
        self.stop();
    }

    // The results of requests to the amp

    fn done(&mut self, number: u64, result: Result<Reply, AmpError>, effects: &mut Vec<Effect>) {
        let Some(flight) = self.in_flight.take_if(|flight| flight.number == number) else {
            return;
        };
        // This is a fact about the amp, whatever the user did since then.
        match (&flight.request, &result) {
            (AmpRequest::Stop, Ok(_)) => {
                self.transport = Some(TransportState::Stopped);
                self.has_failed_stop = false;
            }
            // It could be that the amp does not play. Try again only if the
            // user asks.
            (AmpRequest::Stop, Err(_)) => {
                self.transport = None;
                self.has_failed_stop = true;
            }
            (AmpRequest::SetUri(..), Ok(_)) => self.has_failed_stop = false,
            // Without a reply, the amp can still have started.
            (AmpRequest::Play, Ok(_) | Err(AmpError::NoReply)) => {
                self.transport = Some(TransportState::Transitioning);
                // If the reply is missing, enough time went by.
                if result.is_ok() {
                    self.stop_not_before = self.now + STOP_AFTER_PLAY;
                }
            }
            _ => {}
        }
        if let Some(outcome) = &mut self.shutdown
            && flight.request == AmpRequest::Stop
        {
            *outcome = match result {
                Ok(_) => StopResult::Stopped,
                Err(_) => StopResult::NotConfirmed,
            };
        }
        if result == Err(AmpError::NoReply) {
            self.go_offline(&flight);
            return;
        }
        self.link = Link::Online;
        match flight.request {
            AmpRequest::GetVolume => self.volume_read(result),
            AmpRequest::SetVolume(volume) => {
                // A newer wish stays.
                self.volume_wanted
                    .take_if(|wanted| matches!(wanted, VolumeChange::To(_)));
                self.volume_check = None;
                self.volume_known_at = self.now;
                match result {
                    Err(AmpError::Fault(code)) => self.error = Some(PlayerError::Refused(code)),
                    _ => {
                        self.volume = Some(volume);
                        self.volume_settles_at = self.now + VOLUME_SETTLE;
                    }
                }
            }
            // The user started something else since then.
            _ if flight.generation != self.generation => {}
            AmpRequest::SetUri(..) | AmpRequest::Play | AmpRequest::Pause => {
                self.transport_changed(&flight.request, result);
            }
            AmpRequest::Seek(position) => self.sought(position, result),
            AmpRequest::Stop => {
                if matches!((&self.phase, &result), (Phase::Stopping(_), Err(_))) {
                    self.error = Some(PlayerError::StopNotConfirmed);
                }
            }
            AmpRequest::Poll => {
                if let Ok(Reply::Poll(poll)) = result {
                    self.polled(&poll, effects);
                }
            }
        }
    }

    /// Someone wants the amp now, and perhaps switched it on. It can still be
    /// busy with its own start, so the waits begin again with the shortest.
    fn try_again_soon(&mut self) {
        if let Link::Offline { retry_at, delay } = &mut self.link {
            let last_try = retry_at.saturating_sub(*delay);
            // A held key must not cause a flood.
            let next = self.now.max(last_try + FIRST_BACKOFF);
            *retry_at = next.min(*retry_at);
            *delay = FIRST_BACKOFF / 2;
        }
    }

    /// Drops each action that waits. An old key press must not have an effect
    /// when the amp comes back.
    fn go_offline(&mut self, flight: &InFlight) {
        let delay = match self.link {
            Link::Online => FIRST_BACKOFF,
            Link::Offline { delay, .. } => (delay * 2).min(MAX_BACKOFF),
        };
        self.link = Link::Offline {
            retry_at: self.now + delay,
            delay,
        };
        self.volume_wanted = None;
        self.volume_settles_at = Duration::ZERO;
        // Someone can also make it louder by hand in the meantime. That is
        // the safe mistake.
        if let Some(last) = self.volume.or(self.volume_rules.start) {
            self.check_at_most(last);
        }
        match &mut self.phase {
            Phase::Following(following) => {
                following.pause_wanted = None;
                following.seek_wanted = None;
            }
            // The user can go on at this place later.
            Phase::Starting(starting) if starting.is_waiting() => {
                if let Some(place) = starting.stream.first_place() {
                    self.phase = Phase::Paused(place);
                    self.error = Some(PlayerError::Offline);
                }
            }
            Phase::Starting(starting) => {
                // If the amp got the `Play`, the next poll shows it.
                let is_its_play =
                    flight.request == AmpRequest::Play && flight.generation == self.generation;
                let is_direct = starting.stream.source == Source::Direct;
                let stream = (is_direct && is_its_play).then(|| starting.stream.clone());
                self.phase = Phase::Stopped(stream);
                self.error = Some(PlayerError::Offline);
            }
            // At a quit, `Stop` gets its one try.
            Phase::Stopping(_) if self.shutdown.is_some() && flight.request != AmpRequest::Stop => {
            }
            Phase::Stopping(halt) => {
                let halt = halt.clone();
                self.phase = halt.phase();
                self.error = Some(PlayerError::StopNotConfirmed);
            }
            _ => {}
        }
    }

    /// The amp answered a command of a start, or the user's pause.
    fn transport_changed(&mut self, request: &AmpRequest, result: Result<Reply, AmpError>) {
        let now = self.now;
        match (&mut self.phase, result) {
            (Phase::Starting(starting), Ok(_)) => {
                starting.retries = 0;
                starting.stage = if *request == AmpRequest::Play {
                    self.poll_at = now;
                    Stage::Sound {
                        since: now,
                        has_changed: false,
                        is_taken: false,
                    }
                } else {
                    Stage::Play
                };
            }
            // The amp can need a moment after a new URL.
            (Phase::Starting(starting), Err(AmpError::Fault(Some(701 | 705))))
                if starting.retries < MAX_RETRIES =>
            {
                starting.retries += 1;
                starting.not_before = now + RETRY_AFTER;
            }
            (Phase::Starting(_), Err(AmpError::Fault(code))) => {
                self.give_up(PlayerError::Refused(code));
            }
            (Phase::Following(following), Ok(_)) => {
                following.is_paused = *request == AmpRequest::Pause;
                following.pause_retries = 0;
                following.pause_not_before = now + PAUSE_GAP;
                following.settles_at = now + SETTLE;
                self.poll_at = now + POLL_PLAYING;
                // The time of the pause does not count as playing time.
                if let Some(progress) = &mut following.last.reported {
                    progress.at = now;
                }
            }
            (Phase::Following(following), Err(AmpError::Fault(code))) => {
                // The SA2 refuses a `Play` that comes just after a `Pause`.
                let is_too_soon = matches!(code, Some(701 | 705));
                let mut wanted = following.pause_wanted;
                if is_too_soon && following.pause_retries < MAX_RETRIES {
                    following.pause_retries += 1;
                    following.pause_not_before = now + RETRY_AFTER;
                    wanted = wanted.or(Some(*request == AmpRequest::Pause));
                } else {
                    following.pause_retries = 0;
                    self.error = Some(PlayerError::Refused(code));
                }
                // A newer wish can be what the amp does already.
                following.pause_wanted = wanted.filter(|wanted| *wanted != following.is_paused);
            }
            _ => {}
        }
    }

    fn sought(&mut self, position: Duration, result: Result<Reply, AmpError>) {
        let now = self.now;
        match (&mut self.phase, result) {
            (Phase::Following(following), Ok(_)) => {
                following.last.reported = Some(Progress { position, at: now });
            }
            (_, Err(AmpError::Fault(code))) => self.error = Some(PlayerError::Refused(code)),
            _ => {}
        }
    }

    fn volume_read(&mut self, result: Result<Reply, AmpError>) {
        self.read_volume_at = self.now + READ_VOLUME;
        let (volume, range) = match result {
            Ok(Reply::Volume { volume, range }) => (volume, range),
            _ => (None, None),
        };
        let is_old = self.now < self.volume_settles_at;
        let volume = if is_old { self.volume } else { volume };
        self.volume = volume;
        self.amp_max_volume = range.map(|range| range.max).or(self.amp_max_volume);
        let max = self.volume_rules.max;
        if let Some(check) = self.volume_check
            && self.is_volume_check_due()
        {
            self.volume_wanted = volume
                .zip(range)
                .and_then(|(volume, range)| checked_volume(check, volume, range, max))
                .map(VolumeChange::To);
            if self.volume_wanted.is_none() {
                self.volume_check = None;
            }
            return;
        }
        let Some(change) = self.volume_wanted.take() else {
            return;
        };
        let (Some(volume), Some(range)) = (volume, range) else {
            self.error = Some(PlayerError::VolumeUnknown);
            return;
        };
        self.volume_wanted = changed_volume(change, volume, range, max).map(VolumeChange::To);
        // Someone saw this volume and chose it.
        self.volume_check = None;
        self.volume_known_at = self.now;
    }

    /// The start failed. Nothing must play later by surprise.
    fn give_up(&mut self, error: PlayerError) {
        self.error = Some(error);
        self.phase = Phase::Stopping(Halt::Stopped);
    }

    /// The media server is away, and the amp played all that it had. Goes on
    /// at `failure` when the server is back.
    fn wait_for_server(&mut self, failure: Failure) {
        let Failure { place, error } = failure;
        // The failure can be about a track that is no longer the next one.
        if !self.is_current(place.entry.id) {
            return self.next_track();
        }
        let until = match &self.phase {
            Phase::Starting(Starting {
                outage: Some(outage),
                ..
            }) => outage.until,
            _ => self.now + SERVER_LIMIT,
        };
        // The missing audio is a good reason why the amp ran dry.
        self.has_run_dry = false;
        let error = PlayerError::TrackFailed(place.entry.clone(), error);
        self.start(place);
        if let Phase::Starting(starting) = &mut self.phase {
            starting.outage = Some(Outage { until, error });
            starting.not_before = self.now + SERVER_PAUSE;
        }
    }

    fn check_server_limit(&mut self) {
        if let Phase::Starting(starting) = &self.phase
            && starting.is_waiting()
            && let Some(outage) = &starting.outage
            && self.now >= outage.until
        {
            self.give_up(outage.error.clone());
        }
    }

    fn check_start_limit(&mut self) {
        if let Phase::Starting(starting) = &self.phase
            && let Stage::Sound {
                since, is_taken, ..
            } = starting.stage
            && self.now.saturating_sub(since) >= START_LIMIT
        {
            // Just after our `Play`, this can be the music before ours. After
            // so long, it is not. A `Stop` would end it.
            if is_taken {
                self.phase = Phase::Detached;
                return;
            }
            let is_unopened = starting.stream.source == Source::Joined && !starting.is_opened;
            self.give_up(if is_unopened {
                PlayerError::NeverOpened
            } else {
                PlayerError::DidNotStart
            });
        }
    }

    // What the amp reports

    fn polled(&mut self, poll: &Poll, effects: &mut Vec<Effect>) {
        let now = self.now;
        let is_foreign = match (&poll.track_uri, &self.loaded) {
            (Some(uri), Some(loaded)) => uri != loaded.as_str(),
            (Some(_), None) => true,
            // Some amps give no URL.
            (None, _) => false,
        };
        if is_foreign {
            self.has_failed_stop = false;
        }
        let is_playing = poll.state == TransportState::Playing;
        // Just after `Play`, the SA2 can still report `STOPPED`.
        if !matches!(self.phase, Phase::Starting(_)) {
            self.transport = Some(poll.state);
        }
        match &mut self.phase {
            // The wait is long enough for someone to use another app.
            Phase::Starting(starting) if starting.is_waiting() => {
                if is_foreign && is_playing {
                    self.transport = Some(poll.state);
                    self.phase = Phase::Detached;
                }
            }
            Phase::Starting(starting) => {
                let Stage::Sound {
                    since,
                    has_changed,
                    is_taken,
                } = &mut starting.stage
                else {
                    return;
                };
                *is_taken = is_foreign && is_playing;
                *has_changed |= !is_playing;
                // Before that, this can still be the music before ours.
                let is_new = *has_changed || now.saturating_sub(*since) >= SETTLE;
                let is_open = starting.stream.source == Source::Direct || starting.is_opened;
                if is_playing && !is_foreign && is_new && is_open {
                    let stream = starting.stream.clone();
                    if stream.source == Source::Joined {
                        effects.push(Effect::ClosePort);
                    }
                    self.follow(stream, poll);
                }
            }
            Phase::Following(_) | Phase::Stopping(_) if is_foreign => {
                self.phase = Phase::Detached;
            }
            Phase::Following(_) => self.followed(poll),
            Phase::Stopped(stream) => {
                if !is_playing {
                } else if is_foreign {
                    self.phase = Phase::Detached;
                } else if let Some(stream) = stream.take() {
                    self.follow(stream, poll);
                }
            }
            // Our place in the track is worth more than the news that another
            // app plays. Nothing goes to the amp until the user wants it.
            Phase::Paused(_) | Phase::Idle | Phase::Detached | Phase::Stopping(_) => {}
        }
    }

    /// The amp plays our stream.
    fn follow(&mut self, stream: Stream, poll: &Poll) {
        self.phase = Phase::Following(Following {
            stream,
            segment: 0,
            last: LastPosition {
                reported: None,
                playing_since: self.now,
            },
            sound: Progress {
                position: Duration::ZERO,
                at: self.now,
            },
            is_paused: false,
            settles_at: self.now,
            pause_wanted: None,
            pause_not_before: self.now,
            pause_retries: 0,
            seek_wanted: None,
            change: None,
        });
        self.followed(poll);
    }

    /// Reads a poll while our stream is on the amp.
    fn followed(&mut self, poll: &Poll) {
        let now = self.now;
        let Phase::Following(following) = &mut self.phase else {
            return;
        };
        if following.is_old(poll.state, now) {
            return;
        }
        let is_joined = following.stream.source == Source::Joined;
        if following.stream.is_over(&following.last, poll.state, now) {
            self.stream_ended();
            return;
        }
        match poll.state {
            TransportState::Stopped | TransportState::NoMedia => {
                if following.stream.is_near_end(&following.last, now) {
                    // The last sound can still play.
                    return;
                }
                let is_unknown = following.stream.end.is_none() && !is_joined;
                self.error = Some(if is_unknown {
                    PlayerError::LengthUnknown
                } else {
                    PlayerError::StoppedEarly
                });
                self.phase = Phase::Stopped((!is_joined).then(|| following.stream.clone()));
            }
            // The amp drops the audio that it has, so it cannot go on correctly.
            TransportState::Paused if is_joined => self.pause(),
            TransportState::Paused => following.is_paused = true,
            TransportState::Playing => {
                following.is_paused = false;
                if !is_joined {
                    following.stream.end = poll.duration.or(following.stream.end);
                }
                if let Some(position) = poll.position {
                    let report = Progress { position, at: now };
                    let is_first = following.last.reported.is_none();
                    following.sound = if is_first {
                        report
                    } else {
                        following.sound.corrected(report)
                    };
                    following.last.reported = Some(report);
                    self.moved_to(position);
                }
            }
            // It waits for audio. From now on, it gets more.
            TransportState::Transitioning if is_joined && following.stream.end.is_none() => {
                self.has_run_dry = true;
            }
            TransportState::Transitioning | TransportState::Other => {}
        }
    }

    /// Every track of the stream played, also those that no poll saw.
    fn stream_ended(&mut self) {
        if let Phase::Following(following) = &self.phase
            && let Some(end) = following.stream.end
        {
            self.moved_to(end);
        }
        // If the queue changed, `moved_to` already started another track.
        if let Phase::Following(following) = &self.phase {
            match following.stream.failure.clone() {
                Some(failure) if failure.error.is_outage() => self.wait_for_server(failure),
                Some(_) => self.phase = Phase::Stopping(Halt::Stopped),
                None => self.next_track(),
            }
        }
    }

    /// Moves the cursor if another track of the stream plays now.
    fn moved_to(&mut self, position: Duration) {
        let Phase::Following(following) = &mut self.phase else {
            return;
        };
        let segment = following.stream.segment_at(position);
        match &following.change {
            // The cursor is at another track, so the old ones do not move it.
            Some(change) if !change.is_sent() => return,
            Some(_) if segment >= following.segment => following.change = None,
            _ => {}
        }
        while following.segment < segment {
            following.segment += 1;
            let played = following.stream.segments().get(following.segment);
            let next = self.queue.next();
            let wanted = next.and_then(|index| self.queue.get(index));
            match (next, wanted, played) {
                (Some(index), Some(wanted), Some(played)) if wanted.id == played.entry.id => {
                    self.queue.go_to(index);
                }
                // The queue changed after this track was sent.
                _ => return self.next_track(),
            }
        }
    }

    /// The current track is over, and the next one is not in the stream.
    fn next_track(&mut self) {
        match self.queue.next() {
            Some(index) => {
                if let Some(place) = self.go_to(index) {
                    self.start(place);
                }
            }
            None => self.end_queue(),
        }
    }

    /// The stream cannot go on at the place that the user wants.
    fn start_change(&mut self) -> bool {
        let Phase::Following(following) = &mut self.phase else {
            return false;
        };
        let change = following.change.take_if(|change| !change.is_sent());
        let is_wanted = change.is_some();
        if let Some(change) = change {
            self.start(change.place);
        }
        is_wanted
    }

    // What the feeder says

    fn news(&mut self, news: News, effects: &mut Vec<Effect>) {
        let is_starting = matches!(self.phase, Phase::Starting(_));
        // The user wants to hear something else than what the feeder has.
        let is_unwanted = matches!(&self.phase, Phase::Following(following)
            if following.coming().is_some_and(|(_, is_sent)| !is_sent));
        let (stream, playing) = match &mut self.phase {
            Phase::Starting(starting) => (&mut starting.stream, 0),
            Phase::Following(following) => (&mut following.stream, following.segment),
            // The stream closes soon, so the feeder needs no answer.
            _ => return,
        };
        // The amp reads this track from the media server, without a feeder.
        if stream.source == Source::Direct {
            return;
        }
        match news {
            News::Ready(url) => {
                if let Phase::Starting(starting) = &mut self.phase
                    && starting.stage == Stage::Port
                {
                    starting.stream.url = Some(url);
                    starting.stage = Stage::Load;
                }
            }
            News::PortFailed(error) => self.give_up(PlayerError::PortFailed(error)),
            News::Opened => {
                if let Phase::Starting(starting) = &mut self.phase {
                    starting.is_opened = true;
                }
            }
            News::TrackStarted(segment) => stream.track_started(segment),
            News::WentOn { number, segment } => {
                let segment = stream.went_on(segment);
                if let Phase::Following(following) = &mut self.phase
                    && let Some(change) = &mut following.change
                    && change.number == number
                {
                    change.stage = ChangeStage::Sent(segment);
                    following.segment = segment;
                }
            }
            News::CannotGoOn(number) => {
                if let Phase::Following(following) = &self.phase
                    && let Some(change) = &following.change
                    && change.number == number
                {
                    self.start_change();
                }
            }
            // The change follows, and not the next track.
            News::TrackSent(_) if is_unwanted => {}
            News::DoesNotFit { .. } | News::TrackFailed { .. } if is_unwanted => {
                self.start_change();
            }
            News::TrackSent(end) => {
                let next = next_to_send(stream, playing, &self.queue);
                if next.is_none() && is_starting && end.is_zero() {
                    // A seek went past the end, and nothing can follow in
                    // this stream. The amp must not wait for its audio.
                    return self.next_track();
                }
                if next.is_none() {
                    stream.end = Some(end);
                }
                effects.push(Effect::Append(next));
            }
            News::DoesNotFit { entry, reason, end } => {
                stream.end = Some(end);
                stream.unfit = Some((entry, reason));
                // The first track is not what the server promised.
                if let Some(place) = stream.first_place()
                    && place.entry.id == entry
                {
                    let position = Duration::ZERO;
                    self.start_from(Source::Direct, Place { position, ..place });
                } else if is_starting && end.is_zero() {
                    self.next_track();
                }
            }
            News::TrackFailed { entry, error, end } => {
                stream.fail(entry.clone(), error.clone(), end);
                let failure = stream.failure.clone();
                let has_sound = !end.is_zero();
                match failure.filter(|_| error.is_outage()) {
                    // First, the amp plays what it has.
                    Some(_) if has_sound => {}
                    Some(failure) => self.wait_for_server(failure),
                    None => {
                        let error = PlayerError::TrackFailed(entry, error);
                        if has_sound {
                            self.error = Some(error);
                        } else {
                            self.give_up(error);
                        }
                    }
                }
            }
        }
    }

    // What follows, if anything?

    fn next_effect(&mut self) -> Option<Effect> {
        if self.is_finished {
            return None;
        }
        if let Some(effect) = self.next_order() {
            return Some(effect);
        }
        if self.in_flight.is_none()
            && let Some(effect) = self.next_change()
        {
            return Some(effect);
        }
        if self.has_stream && !self.needs_stream() {
            self.has_stream = false;
            return Some(Effect::CloseStream);
        }
        if self.in_flight.is_some() {
            return None;
        }
        if let Some(result) = self.shutdown {
            if matches!(self.phase, Phase::Stopping(_)) {
                // The `Stop` still waits for its time.
                return None;
            }
            self.is_finished = true;
            return Some(Effect::Finished(result));
        }
        self.next_read()
    }

    /// A change inside the stream needs no request, so it waits for none.
    fn next_order(&mut self) -> Option<Effect> {
        let Phase::Following(following) = &mut self.phase else {
            return None;
        };
        let change = following.change.as_mut()?;
        match change.stage {
            ChangeStage::Waiting(not_before) if self.now >= not_before => {
                change.stage = ChangeStage::Opening;
                Some(Effect::GoOn {
                    number: change.number,
                    place: change.place.clone(),
                })
            }
            _ => None,
        }
    }

    /// Whether the audio of the driver's stream still has a use.
    fn needs_stream(&self) -> bool {
        match &self.phase {
            Phase::Starting(starting) => {
                starting.stream.source == Source::Joined || starting.stage == Stage::Clear
            }
            Phase::Following(following) => following.stream.source == Source::Joined,
            // It ends when the amp accepts the `Stop`.
            Phase::Stopping(_) => true,
            Phase::Idle | Phase::Paused(_) | Phase::Stopped(_) | Phase::Detached => false,
        }
    }

    /// Whether the amp plays, or could.
    pub(crate) fn has_sound(&self) -> bool {
        !matches!(
            self.transport,
            None | Some(TransportState::Stopped | TransportState::NoMedia)
        )
    }

    /// A request that the user or the music needs.
    fn next_change(&mut self) -> Option<Effect> {
        let has_sound = self.has_sound();
        if let Phase::Stopping(halt) = &self.phase {
            if has_sound {
                let can_hear_it = self.now >= self.stop_not_before;
                return can_hear_it.then(|| self.request(AmpRequest::Stop));
            }
            let halt = halt.clone();
            self.phase = halt.phase();
        }
        // The music of another app stops before anything else.
        if matches!(&self.phase, Phase::Starting(starting) if starting.stage == Stage::Clear)
            && has_sound
        {
            return Some(self.request(AmpRequest::Stop));
        }
        // Before any sound.
        if self.is_volume_check_due() {
            return Some(self.request(match self.volume_wanted {
                Some(VolumeChange::To(volume)) => AmpRequest::SetVolume(volume),
                _ => AmpRequest::GetVolume,
            }));
        }
        // While the amp is offline and after a quit, nothing below is wanted.
        if let Phase::Starting(starting) = &self.phase
            && self.now >= starting.not_before
            && let Some(effect) = self.next_of_start()
        {
            return Some(effect);
        }
        if let Phase::Following(following) = &mut self.phase {
            if self.now >= following.pause_not_before
                && let Some(pause) = following.pause_wanted.take()
            {
                return Some(self.request(if pause {
                    AmpRequest::Pause
                } else {
                    AmpRequest::Play
                }));
            }
            if let Some(position) = following.seek_wanted.take() {
                return Some(self.request(AmpRequest::Seek(position)));
            }
        }
        match self.volume_wanted? {
            VolumeChange::To(volume) => Some(self.request(AmpRequest::SetVolume(volume))),
            VolumeChange::Up | VolumeChange::Down | VolumeChange::Towards(_) => {
                Some(self.request(AmpRequest::GetVolume))
            }
        }
    }

    fn next_of_start(&mut self) -> Option<Effect> {
        let Phase::Starting(starting) = &mut self.phase else {
            return None;
        };
        let place = starting.stream.first_place()?;
        match (starting.stage, &starting.stream.url) {
            (Stage::Clear, None) => {
                starting.stage = Stage::Port;
                self.has_stream = true;
                Some(Effect::OpenStream {
                    generation: self.generation,
                    place,
                })
            }
            (Stage::Clear | Stage::Load, Some(url)) => {
                starting.stage = Stage::Load;
                let url = url.clone();
                self.loaded = Some(url.clone());
                Some(self.request(AmpRequest::SetUri(url, place.entry)))
            }
            (Stage::Play, _) => Some(self.request(AmpRequest::Play)),
            (Stage::Port | Stage::Load | Stage::Sound { .. }, _) => None,
        }
    }

    /// A look at the amp, if one is due.
    fn next_read(&mut self) -> Option<Effect> {
        if let Link::Offline { retry_at, .. } = self.link {
            return (self.now >= retry_at).then(|| self.request(AmpRequest::Poll));
        }
        // Until the amp has our `Play`, a poll says nothing about it.
        let is_loading = matches!(&self.phase, Phase::Starting(starting)
            if !matches!(starting.stage, Stage::Sound { .. }) && !starting.is_waiting());
        if is_loading {
            return None;
        }
        if self.now >= self.poll_at {
            let wait = if self.is_playing() {
                POLL_PLAYING
            } else {
                POLL_IDLE
            };
            self.poll_at = self.now + wait;
            return Some(self.request(AmpRequest::Poll));
        }
        (self.now >= self.read_volume_at).then(|| self.request(AmpRequest::GetVolume))
    }

    fn request(&mut self, request: AmpRequest) -> Effect {
        self.requests += 1;
        self.in_flight = Some(InFlight {
            number: self.requests,
            generation: self.generation,
            request: request.clone(),
        });
        Effect::Request(self.requests, request)
    }
}

/// The track that follows the last one in the stream, if it can. `playing` is
/// the number of the segment that plays.
fn next_to_send(stream: &Stream, playing: usize, queue: &Queue) -> Option<Entry> {
    let segments = stream.segments();
    let next = if playing + 1 >= segments.len() {
        // The current track can be gone from the queue.
        queue.next()?
    } else {
        queue.index_of(segments.last()?.entry.id)? + 1
    };
    let entry = queue.get(next)?;
    entry.track.is_flac().then(|| entry.clone())
}

/// The volume that the check asks for, or `None` if the amp has it.
fn checked_volume(
    check: VolumeCheck,
    volume: u16,
    range: VolumeRange,
    max_volume: Option<u16>,
) -> Option<u16> {
    let limit = max_volume.map_or(range.max, |max| max.min(range.max));
    let new = match check {
        VolumeCheck::Exactly(start) => start.min(limit).max(range.min),
        VolumeCheck::AtMost(last) => volume.min(last.max(range.min)),
    };
    (new != volume).then_some(new)
}

/// The new volume, or `None` if there is nothing to change.
fn changed_volume(
    change: VolumeChange,
    volume: u16,
    range: VolumeRange,
    max_volume: Option<u16>,
) -> Option<u16> {
    let limit = max_volume.map_or(range.max, |max| max.min(range.max));
    let new = match change {
        // A volume above the limit stays, because `+` must not make it lower.
        VolumeChange::Up if volume >= limit => volume,
        VolumeChange::Towards(wanted) if wanted > volume => wanted
            .min(volume.saturating_add(MAX_RISE))
            .min(limit)
            .max(volume),
        VolumeChange::Towards(wanted) => wanted.max(range.min).min(volume),
        VolumeChange::Up => volume
            .saturating_add(VOLUME_STEP)
            .clamp(range.min, limit.max(range.min)),
        VolumeChange::Down => volume
            .saturating_sub(VOLUME_STEP)
            .max(range.min)
            .min(volume),
        VolumeChange::To(volume) => volume,
    };
    (new != volume).then_some(new)
}

#[cfg(any(test, fuzzing))]
pub(crate) mod checker;
#[cfg(test)]
pub(crate) mod tests;
