//! Runs random events, and checks what must always be true. The tests and the
//! fuzz target share this.

use super::*;
use crate::queue::Cursor;
use crate::test_support::{flac, mp3, tracks, url};
use TransportState::{Paused, Playing, Stopped, Transitioning};
use dlna_ctl_upnp::flac::FlacError;
use dlna_ctl_upnp::track_reader::TrackError;

const fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

const RANGE: VolumeRange = VolumeRange { min: 0, max: 100 };

#[derive(Debug, Clone)]
pub(crate) enum Event {
    Press(u8),
    /// Milliseconds.
    Wait(u16),
    Answer(u8, u16),
    Feed(u8, u16),
    Shutdown,
}

/// Panics if the events break a rule.
pub(crate) fn check(events: impl IntoIterator<Item = Event>) {
    let mut checker = Checker::new();
    for event in events {
        match event {
            Event::Press(key) => checker.press(key),
            Event::Wait(time) => {
                checker.now += Duration::from_millis(time.into());
                if time.is_multiple_of(97) {
                    checker.now += LONG_SILENCE;
                    checker.volume_reasons += 1;
                }
                checker.send(Input::Tick, false);
            }
            Event::Answer(kind, value) => checker.answer(kind, value),
            Event::Feed(kind, value) => checker.feed(kind, value),
            Event::Shutdown => checker.send(Input::Shutdown, true),
        }
    }
    checker.quit();
}

struct Checker {
    state: PlayerState,
    now: Duration,
    pending: Option<(u64, AmpRequest)>,
    /// The reasons for a new volume: a key press, a start, an outage or a long
    /// silence.
    volume_reasons: usize,
    volume_writes: usize,
    volume_presses: usize,
    /// The writes while nothing of ours is on the amp.
    quiet_writes: usize,
    /// Whether the player looked at the volume since the last outage.
    knows_volume: bool,
    is_port_open: bool,
    has_stream: bool,
    /// The number of the last change inside a stream.
    change: u64,
    stops_after_shutdown: usize,
    is_shutdown: bool,
    is_finished: bool,
}

impl Checker {
    fn new() -> Self {
        Self {
            state: PlayerState::new(VolumeRules {
                start: Some(20),
                max: Some(60),
            }),
            now: Duration::ZERO,
            pending: None,
            volume_reasons: 1,
            volume_writes: 0,
            volume_presses: 0,
            quiet_writes: 0,
            knows_volume: false,
            is_port_open: false,
            has_stream: false,
            change: 0,
            stops_after_shutdown: 0,
            is_shutdown: false,
            is_finished: false,
        }
    }

    fn press(&mut self, key: u8) {
        let entries = self.state.queue.entries();
        let some_id = entries.get(usize::from(key / 16)).map(|entry| entry.id);
        let command = match (key % 20, some_id) {
            (0, _) => Command::Play,
            (1, _) => Command::Pause,
            (2, _) => Command::TogglePause,
            (3, _) => Command::Stop,
            (4, _) => Command::Next,
            (5, _) => Command::Previous,
            (6, Some(id)) => Command::Jump(id),
            (7, Some(id)) => Command::Remove(id),
            (8, _) => Command::SeekForward(seconds(10)),
            (9, _) => Command::SeekBack(seconds(10)),
            (10, _) => Command::VolumeUp,
            (11, _) => Command::VolumeDown,
            (12, _) => Command::Clear,
            (13, _) => Command::Replace(tracks(2)),
            (14, _) => Command::VolumeTowards(u16::from(key)),
            (16, Some(id)) => Command::MoveUp(id),
            (17, Some(id)) => Command::MoveDown(id),
            (18, _) => Command::Restore(SavedPlace {
                tracks: vec![flac("a"), mp3("b")],
                cursor: if key.is_multiple_of(3) {
                    Cursor::Before(usize::from(key / 64))
                } else {
                    Cursor::At(usize::from(key / 64))
                },
                position: seconds(key.into()),
            }),
            (15, _) => Command::AddNext(vec![flac("a"), mp3("b")]),
            _ => Command::Add(vec![flac("a"), mp3("b"), flac("c")]),
        };
        if matches!(
            command,
            Command::VolumeUp | Command::VolumeDown | Command::VolumeTowards(_)
        ) {
            self.volume_reasons += 1;
            self.volume_presses += 1;
        }
        // These change what comes next, and never what plays now.
        let is_order = matches!(
            command,
            Command::Add(_) | Command::AddNext(_) | Command::MoveUp(_) | Command::MoveDown(_)
        );
        let current = |state: &PlayerState| {
            let entry = state
                .queue
                .current()
                .and_then(|index| state.queue.get(index));
            (entry.map(|entry| entry.id), state.generation)
        };
        let before = current(&self.state);
        self.send(Input::Command(command), true);
        assert!(!is_order || current(&self.state) == before);
    }

    fn answer(&mut self, kind: u8, value: u16) {
        let Some((number, request)) = self.pending.take() else {
            return;
        };
        let result = match (kind % 8, &request) {
            (0, _) => Err(AmpError::NoReply),
            (1, _) => Err(AmpError::Fault(Some(701))),
            (_, AmpRequest::Poll) => {
                let states = [Playing, Playing, Stopped, Paused, Transitioning];
                let loaded = self
                    .state
                    .loaded
                    .as_ref()
                    .map(|url| url.as_str().to_string());
                Ok(Reply::Poll(Poll {
                    state: states[usize::from(kind) % states.len()],
                    track_uri: match kind % 11 {
                        0 => Some("other".to_string()),
                        1 => None,
                        _ => loaded,
                    },
                    position: (!kind.is_multiple_of(7)).then(|| seconds(value.into())),
                    duration: None,
                }))
            }
            (_, AmpRequest::GetVolume) => Ok(Reply::Volume {
                volume: Some(value % 101),
                range: Some(RANGE),
            }),
            _ => Ok(Reply::Accepted),
        };
        if result == Err(AmpError::NoReply) {
            self.volume_reasons += 1;
            self.knows_volume = false;
        }
        self.send(Input::Done(number, result), false);
    }

    fn feed(&mut self, kind: u8, value: u16) {
        let entries = self.state.queue.entries();
        let entry = entries.get(usize::from(kind / 16)).cloned();
        let end = seconds(value.into());
        // Sometimes it answers an old change.
        let number = self
            .change
            .saturating_sub(u64::from(value.is_multiple_of(3)));
        let news = match (kind % 10, entry) {
            (0, _) => News::Ready(url(&format!("{}.flac", self.state.generation))),
            (1 | 2, _) => News::Opened,
            (3 | 4, Some(entry)) => News::TrackStarted(Segment {
                entry,
                start: end,
                offset: Duration::ZERO,
            }),
            (5, Some(entry)) => News::DoesNotFit {
                entry: entry.id,
                reason: Unfit::NotFlac,
                end,
            },
            (6, Some(entry)) => News::TrackFailed {
                entry,
                // The second one is an outage of the media server.
                error: if value.is_multiple_of(2) {
                    FlacTrackError::Flac(FlacError::Truncated)
                } else {
                    FlacTrackError::File(TrackError::Status(503))
                },
                // Often, the track fails before any audio.
                end: if value.is_multiple_of(4) || value % 4 == 1 {
                    Duration::ZERO
                } else {
                    end
                },
            },
            (7, Some(entry)) => News::WentOn {
                number,
                segment: Segment {
                    entry,
                    start: end,
                    offset: Duration::ZERO,
                },
            },
            (8, _) => News::CannotGoOn(number),
            _ => News::TrackSent(end),
        };
        // Sometimes it comes from an old stream.
        let generation = self
            .state
            .generation
            .saturating_sub(u64::from(value.is_multiple_of(5)));
        self.send(Input::Stream(generation, news), false);
    }

    fn send(&mut self, input: Input, is_user: bool) {
        let was_detached = self.state.phase == Phase::Detached;
        // Any reply shows that the amp is back.
        let was_offline = self.state.is_offline() && !matches!(input, Input::Done(..));
        self.is_shutdown |= input == Input::Shutdown;
        if input == Input::Shutdown {
            // The driver drops a read.
            self.pending.take_if(|(_, request)| request.is_read());
        }
        let (state, effects) = step(self.state.clone(), self.now, input);
        self.state = state;
        assert!(self.state.queue.is_valid());
        for effect in effects {
            assert!(!self.is_finished, "{effect:?} after the end");
            match effect {
                Effect::Request(number, request) => {
                    // The write of a volume follows its read, see below.
                    let is_harmless =
                        request.is_read() || matches!(request, AmpRequest::SetVolume(_));
                    assert!(is_harmless || is_user || !was_detached, "{request:?}");
                    if was_offline {
                        assert!(matches!(request, AmpRequest::Poll | AmpRequest::Stop));
                    }
                    if self.is_shutdown {
                        assert_eq!(request, AmpRequest::Stop);
                        self.stops_after_shutdown += 1;
                    }
                    match request {
                        AmpRequest::SetVolume(_) => {
                            self.volume_writes += 1;
                            let is_ours = matches!(
                                self.state.phase,
                                Phase::Starting(_) | Phase::Following(_)
                            );
                            self.quiet_writes += usize::from(!is_ours);
                        }
                        AmpRequest::GetVolume => self.knows_volume = true,
                        AmpRequest::Play => assert!(self.knows_volume),
                        _ => {}
                    }
                    let before = self.pending.replace((number, request));
                    assert_eq!(before, None, "two requests at once");
                }
                Effect::OpenStream { .. } => {
                    self.is_port_open = true;
                    self.has_stream = true;
                }
                Effect::ClosePort => {
                    assert!(self.is_port_open);
                    self.is_port_open = false;
                }
                Effect::CloseStream => {
                    assert!(self.has_stream);
                    self.is_port_open = false;
                    self.has_stream = false;
                }
                Effect::Append(_) => {
                    // The feeder must not send a track that nobody wants.
                    let is_wanted = match &self.state.phase {
                        Phase::Following(following) => {
                            following.coming().is_none_or(|(_, is_sent)| is_sent)
                        }
                        _ => true,
                    };
                    assert!(is_wanted);
                }
                Effect::GoOn { number, .. } => {
                    assert!(self.has_stream && !self.is_port_open);
                    assert!(matches!(self.state.phase, Phase::Following(_)));
                    assert!(number > self.change);
                    self.change = number;
                }
                Effect::Finished(_) => self.is_finished = true,
            }
        }
        assert!(self.volume_writes <= self.volume_reasons);
        assert!(self.quiet_writes <= self.volume_presses);
        assert!(self.stops_after_shutdown <= 1);
        let state = &self.state;
        // A wait for the media server has an end.
        if let Phase::Starting(starting) = &state.phase
            && let Some(outage) = &starting.outage
        {
            assert!(!starting.is_waiting() || self.now < outage.until);
        }
        let is_quiet = matches!(
            state.phase,
            Phase::Idle | Phase::Stopped(_) | Phase::Paused(_) | Phase::Detached
        );
        assert!(!(self.has_stream && is_quiet), "{:?}", state.phase);
        // The list and the sound agree.
        let has_music = matches!(state.phase, Phase::Starting(_) | Phase::Following(_));
        assert!(!has_music || !state.queue.entries().is_empty());
        let can_be_open = matches!(state.phase, Phase::Starting(_) | Phase::Stopping(_));
        assert!(!self.is_port_open || can_be_open, "{:?}", state.phase);
    }

    /// Whatever happened, a quit reaches its end.
    fn quit(mut self) {
        self.send(Input::Shutdown, true);
        for _ in 0..3 {
            self.now += STOP_AFTER_PLAY;
            self.send(Input::Tick, false);
            self.answer(2, 0);
        }
        assert!(self.is_finished);
    }
}
