use std::io::ErrorKind;
use std::time::Instant;

use dlna_ctl_upnp::flac::FlacError;
use dlna_ctl_upnp::track_reader::TrackError;
use proptest::prelude::*;

use super::checker::{Event, check};
use super::*;
use crate::queue::Cursor;
use crate::snapshot::Playback;
use crate::test_support::{flac, mp3, tracks, url};
use TransportState::{Paused, Playing, Stopped, Transitioning};

const fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

const RANGE: VolumeRange = VolumeRange { min: 0, max: 100 };
const FAULT: Result<Reply, AmpError> = Err(AmpError::Fault(Some(701)));
const NO_REPLY: Result<Reply, AmpError> = Err(AmpError::NoReply);

/// The player, and a clock that the test moves.
pub(crate) struct Sim {
    pub(crate) state: PlayerState,
    pub(crate) now: Duration,
    /// The player reads the volume at regular times. Most tests are about
    /// something else, so this is off for them.
    pub(crate) looks_at_volume: bool,
}

impl Sim {
    pub(crate) fn new(tracks: Vec<Track>) -> Self {
        let mut sim = Self {
            state: PlayerState::new(VolumeRules::default()),
            now: Duration::ZERO,
            looks_at_volume: true,
        };
        // The first poll and the first look at the volume.
        assert_eq!(
            sim.send(Input::Tick),
            [Effect::Request(1, AmpRequest::Poll)]
        );
        sim.poll(Stopped, None, None);
        sim.volume(Some(24));
        sim.looks_at_volume = false;
        assert_eq!(sim.command(Command::Add(tracks)), []);
        sim
    }

    /// A player whose joined stream plays from track 0.
    pub(crate) fn joined(tracks: Vec<Track>) -> Self {
        let mut sim = Self::new(tracks);
        sim.command(Command::Play);
        sim.start_joined();
        sim
    }

    /// A player whose direct track plays.
    pub(crate) fn direct(tracks: Vec<Track>) -> Self {
        let mut sim = Self::new(tracks);
        assert_eq!(sim.requests_of(Command::Play), ["SetUri"]);
        sim.start_direct();
        sim
    }

    pub(crate) fn send(&mut self, input: Input) -> Vec<Effect> {
        let mut state = self.state.clone();
        if !self.looks_at_volume {
            state.read_volume_at = self.now + READ_VOLUME;
        }
        let (state, effects) = step(state, self.now, input);
        self.state = state;
        assert!(self.state.queue.is_valid());
        effects
    }

    pub(crate) fn command(&mut self, command: Command) -> Vec<Effect> {
        self.send(Input::Command(command))
    }

    /// The names of the requests that a command causes at once.
    pub(crate) fn requests_of(&mut self, command: Command) -> Vec<String> {
        names(&self.command(command))
    }

    pub(crate) fn reply(&mut self, result: Result<Reply, AmpError>) -> Vec<Effect> {
        let number = self.state.in_flight.as_ref().expect("a request").number;
        self.send(Input::Done(number, result))
    }

    pub(crate) fn accept(&mut self) -> Vec<Effect> {
        self.reply(Ok(Reply::Accepted))
    }

    pub(crate) fn volume(&mut self, volume: Option<u16>) -> Vec<Effect> {
        let range = Some(RANGE);
        self.reply(Ok(Reply::Volume { volume, range }))
    }

    pub(crate) fn poll(
        &mut self,
        state: TransportState,
        track_uri: Option<&str>,
        position: Option<u64>,
    ) -> Vec<Effect> {
        self.reply(Ok(Reply::Poll(Poll {
            state,
            track_uri: track_uri.map(str::to_string),
            position: position.map(seconds),
            duration: None,
        })))
    }

    /// Waits until a poll is in flight. Answers a look at the volume.
    pub(crate) fn wait_for_poll(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        for _ in 0..200 {
            match self.in_flight() {
                Some(AmpRequest::Poll) => return effects,
                Some(AmpRequest::GetVolume) => effects.extend(self.volume(Some(24))),
                Some(other) => panic!("{other:?} is in flight"),
                None => {
                    self.now += Duration::from_millis(250);
                    effects.extend(self.send(Input::Tick));
                }
            }
        }
        panic!("no poll");
    }

    /// The next poll says this about our own music.
    pub(crate) fn hears(&mut self, state: TransportState, position: u64) -> Vec<Effect> {
        self.wait_for_poll();
        let uri = self.state.loaded.clone();
        self.poll(state, uri.as_ref().map(HttpUrl::as_str), Some(position))
    }

    pub(crate) fn in_flight(&self) -> Option<AmpRequest> {
        self.state
            .in_flight
            .as_ref()
            .map(|flight| flight.request.clone())
    }

    pub(crate) fn news(&mut self, news: News) -> Vec<Effect> {
        self.send(Input::Stream(self.state.generation, news))
    }

    pub(crate) fn port(&self) -> HttpUrl {
        url(&format!("{}.flac", self.state.generation))
    }

    /// Goes from the open port to the first `PLAYING`.
    pub(crate) fn start_joined(&mut self) {
        self.start_joined_at(Some(0));
    }

    pub(crate) fn start_joined_at(&mut self, position: Option<u64>) {
        let port = self.port();
        assert_eq!(names(&self.news(News::Ready(port.clone()))), ["SetUri"]);
        assert_eq!(names(&self.accept()), ["Play"]);
        assert_eq!(names(&self.accept()), ["Poll"]);
        assert_eq!(self.news(News::Opened), []);
        self.poll(Transitioning, Some(port.as_str()), position);
        self.wait_for_poll();
        let effects = self.poll(Playing, Some(port.as_str()), position);
        assert_eq!(effects, [Effect::ClosePort]);
        self.following();
    }

    /// Waits for an error, while the amp says that it will play soon.
    pub(crate) fn wait_for_error(&mut self) -> PlayerError {
        for _ in 0..200 {
            match (&self.state.error, self.in_flight()) {
                (Some(error), _) => return error.clone(),
                (None, Some(AmpRequest::Poll)) => {
                    self.poll(Transitioning, None, None);
                }
                (None, Some(_)) => {
                    self.volume(Some(24));
                }
                (None, None) => {
                    self.now += Duration::from_millis(250);
                    self.send(Input::Tick);
                }
            }
        }
        panic!("no error");
    }

    pub(crate) fn start_direct(&mut self) {
        assert_eq!(names(&self.accept()), ["Play"]);
        assert_eq!(names(&self.accept()), ["Poll"]);
        let loaded = self.state.loaded.clone().unwrap();
        self.poll(Transitioning, Some(loaded.as_str()), Some(0));
        self.hears(Playing, 0);
        self.following();
    }

    pub(crate) fn following(&self) -> &Following {
        match &self.state.phase {
            Phase::Following(following) => following,
            other => panic!("{other:?}"),
        }
    }

    pub(crate) fn entry(&self, index: usize) -> Entry {
        self.state.queue.get(index).unwrap().clone()
    }

    /// The feeder sent track `index`, which ends at `end` in the stream.
    pub(crate) fn sent(&mut self, end: u64) -> Option<Entry> {
        match self.news(News::TrackSent(seconds(end))).as_slice() {
            [Effect::Append(next)] => next.clone(),
            other => panic!("{other:?}"),
        }
    }

    /// The feeder joins the next track at `start`.
    pub(crate) fn append(&mut self, start: u64) -> EntryId {
        let entry = self.sent(start).expect("a next track");
        let id = entry.id;
        self.news(News::TrackStarted(Segment {
            entry,
            start: seconds(start),
            offset: Duration::ZERO,
        }));
        id
    }

    /// Waits for the next key press, and gives the change that the feeder then
    /// gets.
    pub(crate) fn ordered(&mut self) -> (u64, Place) {
        self.now += KEY_PAUSE;
        let effects = self.send(Input::Tick);
        assert_eq!(changes(&effects), [""; 0]);
        let mut orders = effects.into_iter().filter_map(|effect| match effect {
            Effect::GoOn { number, place } => Some((number, place)),
            _ => None,
        });
        orders.next().expect("a change inside the stream")
    }

    /// The change is in the stream from `start` on.
    pub(crate) fn went_on(&mut self, (number, place): (u64, Place), start: u64) -> Vec<Effect> {
        self.news(News::WentOn {
            number,
            segment: Segment {
                entry: place.entry,
                start: seconds(start),
                offset: place.position,
            },
        })
    }

    pub(crate) fn cursor(&self) -> Cursor {
        self.state.queue.cursor()
    }

    /// The place at which a stream starts now.
    pub(crate) fn opened_at(&self, effects: &[Effect]) -> (EntryId, Duration) {
        let places: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::OpenStream { place, generation } => {
                    assert_eq!(*generation, self.state.generation);
                    Some((place.entry.id, place.position))
                }
                _ => None,
            })
            .collect();
        match places.as_slice() {
            [place] => *place,
            _ => panic!("{effects:?}"),
        }
    }
}

/// The names of the requests, without the other effects.
fn names(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Request(_, request) => {
                let name = format!("{request:?}");
                Some(name.split('(').next().unwrap().to_string())
            }
            _ => None,
        })
        .collect()
}

fn changes(effects: &[Effect]) -> Vec<String> {
    let mut names = names(effects);
    names.retain(|name| name != "Poll" && name != "GetVolume");
    names
}

// A normal start

#[test]
fn a_flac_track_starts_as_a_joined_stream() {
    let mut sim = Sim::new(tracks(2));
    let effects = sim.command(Command::Play);
    let id = sim.entry(0).id;
    assert_eq!(sim.opened_at(&effects), (id, Duration::ZERO));
    // `Stop` is not needed, because the amp plays nothing.
    assert_eq!(names(&effects), [""; 0]);
    sim.start_joined();
    assert_eq!(sim.cursor(), Cursor::At(0));
}

#[test]
fn another_file_type_starts_as_a_direct_track() {
    let mut sim = Sim::new(vec![mp3("a")]);
    let entry = sim.entry(0);
    let resource = entry.track.resource.url.clone();
    assert_eq!(
        sim.command(Command::Play),
        [Effect::Request(3, AmpRequest::SetUri(resource, entry))]
    );
    sim.start_direct();
}

#[test]
fn an_empty_queue_has_nothing_to_play() {
    let mut sim = Sim::new(vec![]);
    assert_eq!(sim.command(Command::Play), []);
    assert_eq!(sim.command(Command::Next), []);
    assert_eq!(sim.command(Command::Previous), []);
    assert_eq!(sim.state.phase, Phase::Idle);
}

#[test]
fn an_added_track_does_not_start_the_music() {
    let mut sim = Sim::new(vec![]);
    assert_eq!(sim.command(Command::Add(tracks(1))), []);
    assert_eq!(sim.state.phase, Phase::Idle);
}

#[test]
fn a_track_that_plays_next_follows_in_the_stream() {
    let mut sim = Sim::joined(tracks(3));
    sim.hears(Playing, 60);
    assert_eq!(sim.command(Command::AddNext(vec![flac("new")])), []);
    assert_eq!(sim.cursor(), Cursor::At(0));
    let new = sim.entry(1);
    assert_eq!(new.track.item.title.as_str(), "new");
    assert_eq!(sim.append(200), new.id);
    assert_eq!(sim.hears(Playing, 201), []);
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn a_track_that_comes_too_late_to_play_next_needs_a_new_stream() {
    let mut sim = Sim::joined(tracks(2));
    sim.append(200);
    assert_eq!(sim.command(Command::AddNext(vec![flac("new")])), []);
    assert_eq!(names(&sim.hears(Playing, 200)), ["Stop"]);
    let effects = sim.accept();
    assert_eq!(sim.opened_at(&effects).0, sim.entry(1).id);
    assert_eq!(sim.entry(1).track.item.title.as_str(), "new");
}

#[test]
fn a_track_can_play_next_in_every_state() {
    let new = || Command::AddNext(vec![flac("new")]);
    let title = |sim: &Sim, index| sim.entry(index).track.item.title.to_string();
    // Nothing plays, and nothing starts.
    let mut sim = Sim::new(tracks(2));
    assert_eq!(sim.command(new()), []);
    assert_eq!(
        (sim.state.phase.clone(), title(&sim, 0)),
        (Phase::Idle, "new".into())
    );

    // It goes after the track that a skip goes to.
    let mut sim = Sim::joined(tracks(3));
    sim.command(Command::Next);
    assert_eq!(sim.command(new()), []);
    assert_eq!(title(&sim, 2), "new");
    let change = sim.ordered();
    assert_eq!(change.1.entry, sim.entry(1));

    // On pause.
    let mut sim = Sim::joined(tracks(2));
    sim.hears(Playing, 60);
    sim.command(Command::Pause);
    sim.accept();
    assert_eq!(sim.command(new()), []);
    let effects = sim.command(Command::Play);
    assert_eq!(sim.opened_at(&effects), (sim.entry(0).id, seconds(60)));
    assert_eq!(title(&sim, 1), "new");

    // The amp does not need to answer.
    let mut sim = Sim::joined(tracks(2));
    sim.wait_for_poll();
    sim.reply(NO_REPLY);
    assert_eq!(sim.command(new()), []);
    assert_eq!(
        (sim.state.error.clone(), title(&sim, 1)),
        (None, "new".into())
    );
}

#[test]
fn a_track_that_moves_up_follows_in_the_stream() {
    let mut sim = Sim::joined(tracks(3));
    let last = sim.entry(2).id;
    assert_eq!(sim.command(Command::MoveUp(last)), []);
    assert_eq!(sim.append(200), last);
    assert_eq!(sim.hears(Playing, 201), []);
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn the_playing_track_can_move() {
    let mut sim = Sim::joined(tracks(3));
    let (first, last) = (sim.entry(0).id, sim.entry(2).id);
    assert_eq!(sim.command(Command::MoveDown(first)), []);
    assert_eq!(sim.cursor(), Cursor::At(1));
    assert_eq!(sim.append(200), last);
    // It is the last track now, so the music ends after it.
    let mut sim = Sim::joined(tracks(2));
    let first = sim.entry(0).id;
    sim.command(Command::MoveDown(first));
    assert_eq!(sim.sent(200), None);
}

#[test]
fn a_move_that_comes_too_late_needs_a_new_stream() {
    // The second track is already on the amp.
    let mut sim = Sim::joined(tracks(3));
    let second = sim.append(200);
    let third = sim.entry(2).id;
    assert_eq!(sim.command(Command::MoveDown(second)), []);
    assert_eq!(names(&sim.hears(Playing, 200)), ["Stop"]);
    let effects = sim.accept();
    assert_eq!(sim.opened_at(&effects).0, third);

    // It moves back in time, so nothing happens.
    let mut sim = Sim::joined(tracks(3));
    let second = sim.append(200);
    sim.command(Command::MoveDown(second));
    sim.command(Command::MoveUp(second));
    assert_eq!(sim.hears(Playing, 200), []);
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn a_track_can_move_without_an_answer_from_the_amp() {
    let mut sim = Sim::joined(tracks(2));
    sim.wait_for_poll();
    sim.reply(NO_REPLY);
    let first = sim.entry(0).id;
    assert_eq!(sim.command(Command::MoveDown(first)), []);
    assert_eq!(
        (sim.state.error.clone(), sim.cursor()),
        (None, Cursor::At(1))
    );
}

#[test]
fn a_skip_goes_to_its_track_also_if_that_one_moves() {
    let mut sim = Sim::joined(tracks(3));
    sim.command(Command::Next);
    let target = sim.entry(1).id;
    assert_eq!(sim.command(Command::MoveDown(target)), []);
    let change = sim.ordered();
    assert_eq!(change.1.entry.id, target);
    sim.went_on(change, 6);
    assert_eq!(sim.hears(Playing, 7), []);
    assert_eq!(sim.cursor(), Cursor::At(2));
}

#[test]
fn the_state_before_our_music_does_not_count() {
    // The amp still reports the old music just after `Play`.
    let mut sim = Sim::new(tracks(1));
    sim.command(Command::Play);
    let port = sim.port();
    sim.news(News::Ready(port.clone()));
    sim.accept();
    sim.accept();
    sim.news(News::Opened);
    assert_eq!(sim.poll(Playing, Some(port.as_str()), Some(9)), []);
    assert!(matches!(sim.state.phase, Phase::Starting(_)));
    assert_eq!(sim.hears(Stopped, 0), []);
    assert_eq!(sim.hears(Playing, 0), [Effect::ClosePort]);
}

#[test]
fn an_amp_that_never_changes_its_state_starts_after_a_while() {
    let mut sim = Sim::new(tracks(1));
    sim.command(Command::Play);
    let port = sim.port();
    sim.news(News::Ready(port));
    sim.accept();
    sim.accept();
    sim.news(News::Opened);
    for _ in 0..3 {
        assert_eq!(sim.hears(Playing, 0), []);
    }
    assert_eq!(sim.hears(Playing, 3), [Effect::ClosePort]);
}

// Section 4.2 of the brief

#[test]
fn a_matching_track_continues_the_stream() {
    let mut sim = Sim::joined(tracks(3));
    let second = sim.append(200);
    assert_eq!(second, sim.entry(1).id);
    assert_eq!(sim.hears(Playing, 199), []);
    assert_eq!(sim.cursor(), Cursor::At(0));
    // The amp gets no command at the change.
    assert_eq!(sim.hears(Playing, 200), []);
    assert_eq!(sim.cursor(), Cursor::At(1));
    assert_eq!(sim.append(400), sim.entry(2).id);
    assert_eq!(sim.hears(Playing, 401), []);
    assert_eq!(sim.cursor(), Cursor::At(2));
    assert_eq!(sim.sent(600), None);
}

#[test]
fn several_short_tracks_can_be_sent_before_the_first_ends() {
    let mut sim = Sim::joined(tracks(4));
    sim.append(3);
    sim.append(6);
    assert_eq!(sim.append(9), sim.entry(3).id);
    // One slow poll can miss a track.
    assert_eq!(sim.hears(Playing, 7), []);
    assert_eq!(sim.cursor(), Cursor::At(2));
}

#[test]
fn a_track_of_another_type_starts_after_the_end() {
    let mut sim = Sim::joined(vec![flac("a"), mp3("b")]);
    assert_eq!(sim.sent(200), None);
    assert_eq!(sim.hears(Playing, 199), []);
    // The rest of the audio needs its time.
    assert_eq!(sim.hears(Transitioning, 0), []);
    let effects = sim.hears(Transitioning, 0);
    assert_eq!(changes(&effects), ["Stop"]);
    assert_eq!(names(&sim.accept()), ["SetUri"]);
    sim.start_direct();
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn a_track_of_another_format_starts_after_the_end() {
    let mut sim = Sim::joined(tracks(2));
    let next = sim.sent(200).unwrap();
    let news = News::DoesNotFit {
        entry: next.id,
        reason: Unfit::OtherFormat,
        end: seconds(200),
    };
    assert_eq!(sim.news(news), []);
    sim.hears(Playing, 199);
    sim.hears(Stopped, 0);
    let effects = sim.hears(Stopped, 0);
    assert_eq!(sim.opened_at(&effects), (next.id, Duration::ZERO));
    assert_eq!(names(&effects), [""; 0]);
}

#[test]
fn the_same_track_twice_is_two_parts() {
    let mut sim = Sim::joined(vec![flac("a"), flac("a")]);
    sim.append(200);
    assert_eq!(sim.hears(Playing, 201), []);
    assert_eq!(sim.cursor(), Cursor::At(1));
    assert_eq!(sim.following().place().unwrap().position, seconds(1));
}

#[test]
fn a_change_before_the_next_track_is_sent_is_free() {
    let mut sim = Sim::joined(tracks(3));
    let second = sim.entry(1).id;
    assert_eq!(sim.command(Command::Remove(second)), []);
    assert_eq!(sim.append(200), sim.entry(1).id);
    assert_eq!(sim.hears(Playing, 201), []);
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn a_change_after_the_next_track_is_sent_starts_a_new_stream() {
    let mut sim = Sim::joined(tracks(3));
    let second = sim.append(200);
    let third = sim.entry(2).id;
    sim.command(Command::Remove(second));
    assert_eq!(sim.hears(Playing, 199), []);
    assert_eq!(changes(&sim.hears(Playing, 200)), ["Stop"]);
    let effects = sim.accept();
    assert_eq!(sim.opened_at(&effects), (third, Duration::ZERO));
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn a_wrong_track_stops_if_there_is_no_other() {
    let mut sim = Sim::joined(tracks(2));
    let second = sim.append(200);
    sim.command(Command::Remove(second));
    assert_eq!(changes(&sim.hears(Playing, 200)), ["Stop"]);
    assert_eq!(sim.accept(), [Effect::CloseStream]);
    assert_eq!(sim.state.phase, Phase::Idle);
}

#[test]
fn the_next_track_plays_when_the_current_one_is_removed() {
    let mut sim = Sim::joined(tracks(3));
    let (first, second) = (sim.entry(0).id, sim.entry(1).id);
    assert_eq!(names(&sim.command(Command::Remove(first))), [""; 0]);
    let change = sim.ordered();
    assert_eq!((change.1.entry.id, change.1.position), (second, seconds(0)));
    assert_eq!(sim.cursor(), Cursor::At(0));

    // The same during a start.
    let third = sim.entry(1).id;
    sim.news(News::CannotGoOn(change.0));
    sim.accept();
    sim.command(Command::Remove(second));
    assert!(matches!(sim.state.phase, Phase::Starting(_)));
    assert_eq!((sim.cursor(), sim.entry(0).id), (Cursor::At(0), third));
    // There is no other one, and the amp is silent already.
    sim.command(Command::Remove(third));
    assert_eq!(sim.state.phase, Phase::Idle);
}

#[test]
fn the_music_stops_when_the_last_track_is_removed() {
    let mut sim = Sim::joined(tracks(2));
    let second = sim.append(200);
    sim.hears(Playing, 201);
    assert_eq!(names(&sim.command(Command::Remove(second))), ["Stop"]);
    assert_eq!(sim.accept(), [Effect::CloseStream]);
    assert_eq!(sim.state.phase, Phase::Idle);
}

#[test]
fn a_clear_stops_the_music() {
    let mut sims = [
        Sim::joined(tracks(3)),
        Sim::direct(vec![mp3("a"), mp3("b")]),
    ];
    for sim in &mut sims {
        assert_eq!(names(&sim.command(Command::Clear)), ["Stop"]);
        sim.accept();
        assert_eq!(sim.state.phase, Phase::Idle);
        // The new tracks play, and not the old one.
        sim.command(Command::Add(vec![flac("new")]));
        let effects = sim.command(Command::Play);
        assert_eq!(sim.opened_at(&effects), (sim.entry(0).id, Duration::ZERO));
    }
}

#[test]
fn a_remove_during_a_pause_makes_no_sound() {
    let mut joined = Sim::joined(tracks(2));
    joined.hears(Playing, 60);
    joined.command(Command::Pause);
    joined.accept();
    let mut direct = Sim::direct(vec![mp3("a"), flac("b")]);
    direct.command(Command::Pause);
    direct.accept();
    for sim in [&mut joined, &mut direct] {
        let (first, second) = (sim.entry(0).id, sim.entry(1).id);
        let effects = sim.command(Command::Remove(first));
        if changes(&effects) == ["Stop"] {
            sim.accept();
        }
        assert_eq!(sim.state.phase, Phase::Stopped(None));
        // The user must see what comes next.
        assert_eq!(sim.state.queue.current(), Some(0));
        let effects = sim.command(Command::Play);
        assert_eq!(sim.opened_at(&effects), (second, Duration::ZERO));
    }
}

#[test]
fn an_amp_that_does_not_answer_keeps_the_current_track_in_the_queue() {
    let mut sim = Sim::joined(tracks(3));
    let (first, second) = (sim.entry(0).id, sim.entry(1).id);
    sim.wait_for_poll();
    sim.reply(Err(AmpError::NoReply));
    assert!(sim.state.is_offline());
    for command in [Command::Remove(first), Command::Clear] {
        assert_eq!(changes(&sim.command(command)), [""; 0]);
        assert_eq!(sim.state.error, Some(PlayerError::Offline));
        assert_eq!(sim.state.queue.entries().len(), 3);
    }
    // The others need no amp.
    sim.command(Command::Remove(second));
    assert_eq!(sim.state.error, None);
    assert_eq!(sim.state.queue.entries().len(), 2);
}

#[test]
fn a_remove_during_a_pause_needs_no_amp() {
    let mut sim = Sim::joined(tracks(2));
    sim.command(Command::Pause);
    sim.accept();
    sim.wait_for_poll();
    sim.reply(Err(AmpError::NoReply));
    assert!(sim.state.is_offline());
    let first = sim.entry(0).id;
    assert_eq!(changes(&sim.command(Command::Remove(first))), [""; 0]);
    assert_eq!(sim.state.error, None);
    assert_eq!(sim.state.phase, Phase::Stopped(None));
}

#[test]
fn a_removed_track_whose_play_got_lost_does_not_come_back() {
    for is_clear in [false, true] {
        let mut sim = Sim::new(vec![mp3("a"), mp3("b")]);
        let command = if is_clear {
            Command::Clear
        } else {
            Command::Remove(sim.entry(0).id)
        };
        sim.command(Command::Play);
        sim.accept();
        assert_eq!(sim.reply(NO_REPLY), []);
        // The amp can play it now, and nobody knows.
        sim.command(command.clone());
        assert_eq!(sim.state.error, Some(PlayerError::Offline));
        assert_eq!(sim.state.queue.entries().len(), 2);
        // It is back, and the next poll does not tell.
        sim.hears(Transitioning, 0);
        assert_eq!(changes(&sim.command(command)), ["Stop"]);
        sim.accept();
        assert_eq!(sim.hears(Playing, 3), []);
        assert!(matches!(
            sim.state.phase,
            Phase::Idle | Phase::Stopped(None)
        ));
    }
}

#[test]
fn a_track_that_someone_stopped_and_the_user_removed_is_not_ours() {
    let mut sim = Sim::direct(vec![mp3("a"), mp3("b")]);
    sim.hears(Playing, 50);
    sim.now += seconds(5);
    sim.hears(Stopped, 0);
    assert!(matches!(sim.state.phase, Phase::Stopped(Some(_))));
    let first = sim.entry(0).id;
    assert_eq!(changes(&sim.command(Command::Remove(first))), [""; 0]);
    sim.hears(Playing, 3);
    assert_eq!(sim.state.phase, Phase::Stopped(None));
}

#[test]
fn a_lost_play_belongs_to_its_own_stream() {
    let mut sim = Sim::new(vec![flac("a"), mp3("b")]);
    sim.command(Command::Play);
    sim.news(News::Ready(sim.port()));
    sim.accept();
    assert_eq!(sim.in_flight(), Some(AmpRequest::Play));
    // The user skips while the amp is silent.
    sim.command(Command::Next);
    sim.reply(NO_REPLY);
    assert_eq!(sim.state.phase, Phase::Stopped(None));
}

#[test]
fn a_direct_track_has_no_news() {
    let mut sim = Sim::direct(vec![mp3("a")]);
    let entry = sim.entry(0).id;
    let news = News::DoesNotFit {
        entry,
        reason: Unfit::NotFlac,
        end: Duration::ZERO,
    };
    assert_eq!(sim.news(news), []);
    assert_eq!(sim.following().stream.source, Source::Direct);
    assert_eq!(sim.following().stream.unfit, None);
}

#[test]
fn a_remove_does_not_touch_the_music_of_another_app() {
    let mut sim = Sim::joined(tracks(3));
    sim.wait_for_poll();
    sim.poll(Playing, Some("http://10.0.0.9/other"), Some(5));
    assert_eq!(sim.state.phase, Phase::Detached);
    let current = sim.entry(0).id;
    assert_eq!(changes(&sim.command(Command::Remove(current))), [""; 0]);
    assert_eq!(changes(&sim.command(Command::Clear)), [""; 0]);
    assert_eq!(sim.state.phase, Phase::Detached);
}

// A change inside a joined stream

/// The place that the user hears soon.
fn coming(sim: &Sim) -> Option<(usize, Duration)> {
    let (place, _) = sim.following().coming()?;
    let index = sim.state.queue.index_of(place.entry.id).unwrap();
    Some((index, place.position))
}

#[test]
fn a_skip_stays_in_the_stream() {
    let mut sim = Sim::joined(tracks(5));
    let mut start = 5;
    let jump = Command::Jump(sim.entry(2).id);
    for (command, index) in [(jump, 2), (Command::Next, 3), (Command::Previous, 2)] {
        sim.hears(Playing, start);
        let before = sim.following().place().unwrap().entry;
        // The amp gets no request, and the old track plays on.
        assert_eq!(names(&sim.command(command)), [""; 0]);
        assert_eq!(coming(&sim), Some((index, Duration::ZERO)));
        let change = sim.ordered();
        assert_eq!(change.1.entry, sim.entry(index));
        start += 5;
        assert_eq!(sim.went_on(change, start), []);
        sim.hears(Playing, start - 1);
        assert_eq!(sim.following().place().unwrap().entry, before);
        assert_eq!(coming(&sim), Some((index, Duration::ZERO)));
        // The sound arrives.
        assert_eq!(sim.hears(Playing, start + 1), []);
        let place = sim.following().place().unwrap();
        assert_eq!(
            (place.entry, place.position),
            (sim.entry(index), seconds(1))
        );
        assert_eq!(coming(&sim), None);
        assert_eq!(sim.cursor(), Cursor::At(index));
    }
    // The track after it follows as always.
    assert_eq!(sim.append(300), sim.entry(3).id);
    sim.hears(Playing, 301);
    assert_eq!(sim.cursor(), Cursor::At(3));
}

#[test]
fn several_presses_are_one_change() {
    let mut sim = Sim::joined(tracks(4));
    for _ in 0..3 {
        sim.command(Command::Next);
        sim.now += KEY_PAUSE / 2;
        assert_eq!(names(&sim.send(Input::Tick)), [""; 0]);
    }
    let (number, place) = sim.ordered();
    assert_eq!(place.entry, sim.entry(3));

    // One more press, while the feeder opens the track.
    sim.command(Command::Previous);
    let newer = sim.ordered();
    assert_eq!(newer.1.entry, sim.entry(2));
    // The old answers have no effect on the newer wish.
    sim.news(News::CannotGoOn(number));
    sim.went_on((number, place), 9);
    assert_eq!(coming(&sim), Some((2, Duration::ZERO)));
    sim.hears(Playing, 10);
    assert_eq!(sim.following().place().unwrap().entry, sim.entry(3));
    assert_eq!(sim.cursor(), Cursor::At(2));
    sim.went_on(newer, 11);
    sim.hears(Playing, 11);
    assert_eq!((coming(&sim), sim.cursor()), (None, Cursor::At(2)));
    assert_eq!(sim.following().place().unwrap().entry, sim.entry(2));
}

#[test]
fn a_seek_stays_in_the_stream() {
    let mut sim = Sim::joined(tracks(2));
    sim.hears(Playing, 60);
    let ten = seconds(10);
    // Each press counts from the target of the one before it.
    sim.command(Command::SeekForward(ten));
    sim.command(Command::SeekForward(ten));
    sim.command(Command::SeekBack(seconds(5)));
    let change = sim.ordered();
    assert_eq!(
        (change.1.entry.id, change.1.position),
        (sim.entry(0).id, seconds(75))
    );
    // The sound is not there yet, and the next press counts from 1:15 too.
    sim.went_on(change, 66);
    sim.hears(Playing, 63);
    assert_eq!(sim.following().place().unwrap().position, seconds(63));
    sim.command(Command::SeekForward(ten));
    let change = sim.ordered();
    assert_eq!(change.1.position, seconds(85));
    sim.went_on(change, 67);
    sim.hears(Playing, 69);
    assert_eq!(sim.following().place().unwrap().position, seconds(87));
    assert_eq!(sim.cursor(), Cursor::At(0));
}

#[test]
fn a_seek_stays_inside_the_track() {
    let mut sim = Sim::joined(tracks(2));
    sim.command(Command::SeekTo(seconds(900)));
    assert_eq!(coming(&sim), Some((0, seconds(199))));
    sim.command(Command::SeekBack(seconds(900)));
    assert_eq!(coming(&sim), Some((0, Duration::ZERO)));
    assert_eq!(sim.cursor(), Cursor::At(0));
}

/// A skip that needs a new stream.
fn skips_with_a_new_stream(mut sim: Sim) {
    assert_eq!(names(&sim.command(Command::Next)), ["Stop"]);
    let effects = sim.accept();
    assert_eq!(sim.opened_at(&effects), (sim.entry(1).id, Duration::ZERO));
    sim.start_joined();
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn a_stream_that_was_sent_to_its_end_cannot_change() {
    let mut sim = Sim::joined(vec![flac("a"), mp3("b"), flac("c")]);
    assert_eq!(sim.sent(200), None);
    let third = sim.entry(2).id;
    assert_eq!(names(&sim.command(Command::Jump(third))), ["Stop"]);
    let effects = sim.accept();
    assert_eq!(sim.opened_at(&effects).0, third);
}

#[test]
fn an_amp_without_a_position_gets_a_new_stream() {
    let mut sim = Sim::new(tracks(2));
    sim.command(Command::Play);
    sim.start_joined_at(None);
    skips_with_a_new_stream(sim);
}

#[test]
fn an_amp_that_ran_dry_gets_a_new_stream() {
    // It has up to 15 s of audio, and a new stream is faster.
    let mut sim = Sim::joined(tracks(2));
    sim.hears(Transitioning, 5);
    sim.hears(Playing, 5);
    skips_with_a_new_stream(sim);
}

#[test]
fn another_file_type_gets_a_new_start() {
    let mut sim = Sim::joined(vec![flac("a"), mp3("b")]);
    assert_eq!(names(&sim.command(Command::Next)), ["Stop"]);
    assert_eq!(names(&sim.accept()), ["SetUri"]);
}

#[test]
fn a_change_that_the_feeder_refuses_gets_a_new_stream() {
    let mut sim = Sim::joined(tracks(2));
    sim.command(Command::SeekTo(seconds(50)));
    let (number, place) = sim.ordered();
    assert_eq!(names(&sim.news(News::CannotGoOn(number))), ["Stop"]);
    let effects = sim.accept();
    assert_eq!(sim.opened_at(&effects), (place.entry.id, place.position));
    assert_eq!(sim.state.error, None);
}

#[test]
fn a_stream_that_ends_before_the_change_gets_a_new_one() {
    let entry = |sim: &Sim| sim.entry(0);
    let end = seconds(9);
    let does_not_fit = |sim: &Sim| News::DoesNotFit {
        entry: entry(sim).id,
        reason: Unfit::OtherFormat,
        end,
    };
    let failed = |sim: &Sim| News::TrackFailed {
        entry: entry(sim),
        error: FlacTrackError::Flac(FlacError::Truncated),
        end,
    };
    let cases: [&dyn Fn(&Sim) -> News; 2] = [&does_not_fit, &failed];
    for news in cases {
        let mut sim = Sim::joined(tracks(3));
        sim.command(Command::Next);
        sim.ordered();
        let news = news(&sim);
        assert_eq!(names(&sim.news(news)), ["Stop"]);
        let effects = sim.accept();
        assert_eq!(sim.opened_at(&effects).0, sim.entry(1).id);
        // The user did not want the track that failed.
        assert_eq!(sim.state.error, None);
    }
}

#[test]
fn the_next_track_does_not_follow_while_a_change_is_on_its_way() {
    let mut sim = Sim::joined(tracks(4));
    sim.command(Command::Jump(sim.entry(3).id));
    // The feeder sent all of the first track before it got the order.
    assert_eq!(sim.news(News::TrackSent(seconds(200))), []);
    let change = sim.ordered();
    // Then the end of the new one is the end of the queue.
    sim.went_on(change, 200);
    assert_eq!(sim.sent(400), None);
    assert_eq!(sim.following().stream.end, Some(seconds(400)));
}

#[test]
fn an_old_track_does_not_move_the_cursor_during_a_change() {
    let mut sim = Sim::joined(tracks(4));
    sim.append(200);
    sim.hears(Playing, 199);
    sim.command(Command::Jump(sim.entry(3).id));
    let change = sim.ordered();
    // The second track begins before the change is ready.
    assert_eq!(sim.hears(Playing, 201), []);
    assert_eq!(sim.cursor(), Cursor::At(3));
    sim.went_on(change, 206);
    sim.hears(Playing, 207);
    assert_eq!((coming(&sim), sim.cursor()), (None, Cursor::At(3)));
}

#[test]
fn a_pause_during_a_change_goes_on_at_the_new_place() {
    let mut sim = Sim::joined(tracks(2));
    sim.command(Command::Next);
    let change = sim.ordered();
    sim.went_on(change, 6);
    sim.hears(Playing, 3);
    assert_eq!(names(&sim.command(Command::Pause)), ["Stop"]);
    assert_eq!(sim.accept(), [Effect::CloseStream]);
    let effects = sim.command(Command::Play);
    assert_eq!(sim.opened_at(&effects), (sim.entry(1).id, Duration::ZERO));
}

#[test]
fn a_stop_or_a_quit_during_a_change_ends_it() {
    for input in [Input::Command(Command::Stop), Input::Shutdown] {
        let mut sim = Sim::joined(tracks(2));
        sim.command(Command::Next);
        assert_eq!(names(&sim.send(input)), ["Stop"]);
        sim.now += KEY_PAUSE;
        assert_eq!(sim.send(Input::Tick), []);
        assert_eq!(sim.accept().first(), Some(&Effect::CloseStream));
    }
}

#[test]
fn a_change_needs_no_answer_from_the_amp() {
    let mut sim = Sim::joined(tracks(2));
    sim.command(Command::Next);
    sim.wait_for_poll();
    sim.reply(NO_REPLY);
    assert!(sim.state.is_offline());
    // The key press came before that, and the audio still flows.
    assert!(coming(&sim).is_some());
    // A new one has no effect.
    sim.command(Command::Previous);
    assert_eq!(sim.state.error, Some(PlayerError::Offline));
    assert_eq!(coming(&sim), Some((1, Duration::ZERO)));
}

#[test]
fn a_removed_target_gives_way_to_the_next_track() {
    let mut sim = Sim::joined(tracks(3));
    sim.command(Command::Next);
    let change = sim.ordered();
    sim.went_on(change, 6);
    sim.command(Command::Remove(sim.entry(1).id));
    let change = sim.ordered();
    assert_eq!(change.1.entry, sim.entry(1));
    // The track that still plays can go too, and nothing else happens.
    sim.command(Command::Remove(sim.entry(0).id));
    sim.went_on(change, 7);
    assert_eq!(sim.hears(Playing, 8), []);
    assert_eq!(sim.cursor(), Cursor::At(0));
}

#[test]
fn an_amp_that_never_opens_the_stream_is_reported() {
    let mut sim = Sim::new(tracks(1));
    sim.command(Command::Play);
    let port = sim.port();
    sim.news(News::Ready(port));
    sim.accept();
    sim.accept();
    let started = sim.now;
    assert_eq!(sim.wait_for_error(), PlayerError::NeverOpened);
    assert_eq!(sim.now - started, START_LIMIT);
    assert_eq!(sim.in_flight(), Some(AmpRequest::Stop));
    assert_eq!(sim.accept().first(), Some(&Effect::CloseStream));
    assert_eq!(sim.state.phase, Phase::Stopped(None));
}

#[test]
fn an_amp_that_opens_the_stream_but_does_not_play_is_another_error() {
    let mut sim = Sim::new(vec![mp3("a")]);
    sim.command(Command::Play);
    sim.accept();
    sim.accept();
    assert_eq!(sim.wait_for_error(), PlayerError::DidNotStart);
}

#[test]
fn a_failed_media_server_ends_the_queue() {
    let mut sim = Sim::joined(tracks(3));
    let entry = sim.entry(0);
    let error = FlacTrackError::Flac(FlacError::Truncated);
    let failed = PlayerError::TrackFailed(entry.clone(), error.clone());
    let end = seconds(90);
    assert_eq!(sim.news(News::TrackFailed { entry, error, end }), []);
    assert_eq!(sim.state.error, Some(failed.clone()));
    // What the amp has still plays. The next track does not.
    assert_eq!(sim.hears(Playing, 88), []);
    sim.hears(Transitioning, 0);
    sim.hears(Transitioning, 0);
    assert_eq!(changes(&sim.hears(Transitioning, 0)), ["Stop"]);
    assert_eq!(sim.accept(), [Effect::CloseStream]);
    assert_eq!(sim.state.phase, Phase::Stopped(None));
    assert_eq!(sim.state.error, Some(failed));
}

/// The media server is away, before `end` in the stream.
fn outage(sim: &mut Sim, index: usize, end: u64) -> Vec<Effect> {
    let entry = sim.entry(index);
    let error = FlacTrackError::File(TrackError::Status(503));
    let end = seconds(end);
    sim.news(News::TrackFailed { entry, error, end })
}

fn is_waiting(sim: &Sim) -> bool {
    matches!(&sim.state.phase, Phase::Starting(starting) if starting.is_waiting())
}

/// A player that heard 1:30 of the first track, and waits for the server.
fn waiting_at_1_30() -> Sim {
    let mut sim = Sim::joined(tracks(3));
    assert_eq!(outage(&mut sim, 0, 90), []);
    // The amp still plays, so there is nothing to say yet.
    assert_eq!(sim.state.error, None);
    assert_eq!(sim.hears(Playing, 88), []);
    sim.hears(Transitioning, 0);
    sim.hears(Transitioning, 0);
    assert_eq!(changes(&sim.hears(Transitioning, 0)), ["Stop"]);
    sim.accept();
    assert!(is_waiting(&sim));
    sim
}

/// Waits for the next try. Another app does nothing in the meantime.
fn next_try(sim: &mut Sim) -> Vec<Effect> {
    for _ in 0..40 {
        if sim.in_flight() == Some(AmpRequest::Poll) {
            sim.poll(Stopped, None, None);
        }
        sim.now += Duration::from_millis(250);
        let effects = sim.send(Input::Tick);
        assert_eq!(changes(&effects), [""; 0]);
        let is_open = |effect: &Effect| matches!(effect, Effect::OpenStream { .. });
        if effects.iter().any(is_open) {
            if sim.in_flight() == Some(AmpRequest::Poll) {
                sim.poll(Stopped, None, None);
            }
            return effects;
        }
    }
    panic!("no try: {:?}", sim.state.phase);
}

#[test]
fn the_music_goes_on_at_the_same_place_after_an_outage() {
    let mut sim = waiting_at_1_30();
    let place = (sim.entry(0).id, seconds(90));
    for _ in 0..3 {
        let effects = next_try(&mut sim);
        assert_eq!(sim.opened_at(&effects), place);
        assert_eq!(changes(&outage(&mut sim, 0, 0)), [""; 0]);
        assert!(is_waiting(&sim));
    }
    next_try(&mut sim);
    sim.start_joined();
    assert_eq!(sim.following().place().unwrap().position, seconds(90));
    assert_eq!((sim.cursor(), &sim.state.error), (Cursor::At(0), &None));
}

#[test]
fn the_wait_for_the_media_server_has_an_end() {
    let mut sim = waiting_at_1_30();
    let start = sim.now;
    let mut tries = 0;
    while is_waiting(&sim) {
        if sim.in_flight() == Some(AmpRequest::Poll) {
            sim.poll(Stopped, None, None);
        }
        sim.now += Duration::from_millis(250);
        let effects = sim.send(Input::Tick);
        let is_open = |effect: &Effect| matches!(effect, Effect::OpenStream { .. });
        if effects.iter().any(is_open) {
            tries += 1;
            outage(&mut sim, 0, 0);
        }
    }
    assert_eq!(sim.now - start, SERVER_LIMIT);
    assert!((40..=60).contains(&tries), "{tries}");
    assert_eq!(sim.state.phase, Phase::Stopped(None));
    assert!(matches!(
        sim.state.error,
        Some(PlayerError::TrackFailed(..))
    ));
    assert_eq!(sim.state.queue.entries().len(), 3);
}

#[test]
fn a_track_that_never_answers_does_not_make_the_wait_longer() {
    let mut sim = waiting_at_1_30();
    next_try(&mut sim);
    sim.now += SERVER_LIMIT;
    sim.send(Input::Tick);
    assert!(sim.state.error.is_some() && !is_waiting(&sim));
}

#[test]
fn a_start_also_waits_for_the_media_server() {
    let mut sim = Sim::new(tracks(2));
    sim.command(Command::Play);
    assert_eq!(changes(&outage(&mut sim, 0, 0)), [""; 0]);
    assert!(is_waiting(&sim));
    let effects = next_try(&mut sim);
    assert_eq!(sim.opened_at(&effects), (sim.entry(0).id, seconds(0)));
}

#[test]
fn an_outage_between_two_tracks_starts_with_the_next_one() {
    let mut sim = Sim::joined(tracks(3));
    sim.sent(200);
    outage(&mut sim, 1, 200);
    // The user changes their mind in the meantime.
    let removed = sim.entry(1).id;
    sim.command(Command::Remove(removed));
    let wanted = sim.entry(1).id;
    sim.hears(Playing, 198);
    sim.hears(Transitioning, 0);
    sim.hears(Transitioning, 0);
    assert_eq!(changes(&sim.hears(Transitioning, 0)), ["Stop"]);
    let effects = sim.accept();
    assert_eq!(sim.opened_at(&effects), (wanted, Duration::ZERO));
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn the_user_can_end_the_wait_for_the_media_server() {
    let mut sim = waiting_at_1_30();
    sim.command(Command::Stop);
    assert_eq!(sim.state.phase, Phase::Stopped(None));

    let mut sim = waiting_at_1_30();
    sim.command(Command::Pause);
    let place = Place {
        entry: sim.entry(0),
        position: seconds(90),
    };
    assert_eq!(sim.state.phase, Phase::Paused(place));

    // Another track gets a try at once.
    let mut sim = waiting_at_1_30();
    if sim.in_flight() == Some(AmpRequest::Poll) {
        sim.poll(Stopped, None, None);
    }
    let effects = sim.command(Command::Next);
    assert_eq!(sim.opened_at(&effects), (sim.entry(1).id, Duration::ZERO));
}

#[test]
fn the_wait_for_the_media_server_respects_another_app() {
    let mut sim = waiting_at_1_30();
    sim.wait_for_poll();
    sim.poll(Playing, Some("http://192.168.1.9/other"), Some(3));
    assert_eq!(sim.state.phase, Phase::Detached);
    sim.now += SERVER_PAUSE;
    assert_eq!(changes(&sim.send(Input::Tick)), [""; 0]);
}

#[test]
fn an_amp_that_goes_away_during_the_wait_keeps_the_place() {
    let mut sim = waiting_at_1_30();
    sim.wait_for_poll();
    sim.reply(NO_REPLY);
    assert!(matches!(&sim.state.phase, Phase::Paused(place) if place.position == seconds(90)));
    assert_eq!(sim.state.error, Some(PlayerError::Offline));
}

#[test]
fn a_track_that_fails_before_its_first_sound_stops_the_start() {
    let mut sim = Sim::new(tracks(2));
    sim.command(Command::Play);
    let entry = sim.entry(0);
    let error = FlacTrackError::Flac(FlacError::Malformed);
    let end = Duration::ZERO;
    let effects = sim.news(News::TrackFailed { entry, error, end });
    assert_eq!(effects, [Effect::CloseStream]);
    assert_eq!(sim.state.phase, Phase::Stopped(None));
}

#[test]
fn a_file_that_is_not_flac_plays_direct() {
    let mut sim = Sim::new(tracks(1));
    sim.command(Command::Play);
    let port = sim.port();
    sim.news(News::Ready(port));
    let news = News::DoesNotFit {
        entry: sim.entry(0).id,
        reason: Unfit::NotFlac,
        end: Duration::ZERO,
    };
    assert_eq!(sim.news(news), []);
    // The result of the old `SetUri` frees the way.
    let entry = sim.entry(0);
    let resource = entry.track.resource.url.clone();
    let effects = sim.accept();
    assert!(effects.contains(&Effect::CloseStream));
    assert_eq!(sim.in_flight(), Some(AmpRequest::SetUri(resource, entry)));
    sim.start_direct();
}

#[test]
fn another_app_takes_over() {
    let mut sim = Sim::joined(tracks(2));
    sim.wait_for_poll();
    let effects = sim.poll(Playing, Some("http://10.0.0.9/other"), Some(3));
    assert_eq!(effects, [Effect::CloseStream]);
    assert_eq!(sim.state.phase, Phase::Detached);
    // Nothing goes to the amp without the user.
    for command in [
        Command::Stop,
        Command::Pause,
        Command::SeekForward(seconds(10)),
    ] {
        assert_eq!(changes(&sim.command(command)), [""; 0]);
    }
    for _ in 0..3 {
        sim.wait_for_poll();
        let effects = sim.poll(Playing, Some("http://10.0.0.9/other"), Some(3));
        assert_eq!(changes(&effects), [""; 0]);
    }
    // The user takes the amp back.
    assert_eq!(names(&sim.command(Command::Play)), ["Stop"]);
    let effects = sim.accept();
    assert_eq!(sim.opened_at(&effects).0, sim.entry(0).id);
}

#[test]
fn another_app_takes_over_at_the_end_of_a_stream() {
    let mut sim = Sim::joined(tracks(1));
    sim.sent(200);
    sim.hears(Playing, 199);
    sim.now += seconds(60);
    sim.send(Input::Tick);
    sim.wait_for_poll();
    let effects = sim.poll(Stopped, Some("other"), Some(0));
    assert_eq!(changes(&effects), [""; 0]);
    assert_eq!(sim.state.phase, Phase::Detached);
}

#[test]
fn a_stop_in_the_middle_is_told_to_the_user() {
    // Another remote, or a lost connection. The amp does not say which.
    let mut joined = Sim::joined(tracks(2));
    let mut direct = Sim::direct(vec![mp3("a")]);
    for sim in [&mut joined, &mut direct] {
        sim.hears(Playing, 50);
        sim.hears(Stopped, 0);
        assert_eq!(sim.state.error, Some(PlayerError::StoppedEarly));
        sim.command(Command::Play);
        assert_eq!(sim.state.error, None);
    }
}

#[test]
fn a_stop_in_the_middle_is_a_stop_of_the_user() {
    let mut sim = Sim::joined(tracks(2));
    sim.append(200);
    sim.hears(Playing, 100);
    assert_eq!(sim.hears(Stopped, 0), [Effect::CloseStream]);
    assert_eq!(sim.state.phase, Phase::Stopped(None));
    assert_eq!(sim.cursor(), Cursor::At(0));
    // The same track starts again.
    let effects = sim.command(Command::Play);
    assert_eq!(sim.opened_at(&effects).0, sim.entry(0).id);
}

#[test]
fn a_fault_after_the_url_gets_three_retries() {
    let mut sim = Sim::new(vec![mp3("a")]);
    sim.command(Command::Play);
    for _ in 0..3 {
        assert_eq!(sim.reply(FAULT), []);
        assert_eq!(sim.send(Input::Tick), []);
        sim.now += RETRY_AFTER;
        assert_eq!(names(&sim.send(Input::Tick)), ["SetUri"]);
    }
    assert_eq!(sim.reply(FAULT), []);
    assert_eq!(sim.state.error, Some(PlayerError::Refused(Some(701))));
    assert_eq!(sim.state.phase, Phase::Stopped(None));
}

#[test]
fn a_retry_that_works_gives_play_its_own_retries() {
    let mut sim = Sim::new(vec![mp3("a")]);
    sim.command(Command::Play);
    for expected in ["SetUri", "SetUri", "SetUri"] {
        sim.reply(FAULT);
        sim.now += RETRY_AFTER;
        assert_eq!(names(&sim.send(Input::Tick)), [expected]);
    }
    assert_eq!(names(&sim.accept()), ["Play"]);
    sim.reply(Err(AmpError::Fault(Some(705))));
    assert_eq!(sim.state.error, None);
    sim.now += RETRY_AFTER;
    assert_eq!(names(&sim.send(Input::Tick)), ["Play"]);
}

#[test]
fn any_other_fault_is_reported_at_once() {
    let mut sim = Sim::new(vec![mp3("a"), mp3("b")]);
    sim.command(Command::Play);
    sim.reply(Err(AmpError::Fault(Some(714))));
    assert_eq!(sim.state.error, Some(PlayerError::Refused(Some(714))));
    // It does not skip to the next track.
    assert_eq!(sim.cursor(), Cursor::At(0));
    assert_eq!(sim.state.phase, Phase::Stopped(None));
}

#[test]
fn an_amp_that_does_not_answer_gets_fewer_polls() {
    let mut sim = Sim::joined(tracks(2));
    let mut waits = Vec::new();
    for _ in 0..7 {
        sim.wait_for_poll();
        let sent = sim.now;
        assert_eq!(sim.reply(NO_REPLY), []);
        assert!(sim.state.is_offline());
        sim.wait_for_poll();
        waits.push((sim.now - sent).as_secs());
    }
    assert_eq!(waits, [1, 2, 4, 8, 16, 30, 30]);
    // The music went on, and so does the stream.
    assert!(sim.state.pace().sound.is_some());
    assert_eq!(sim.append(200), sim.entry(1).id);
    sim.hears(Playing, 90);
    assert!(!sim.state.is_offline());
    assert_eq!(sim.following().place().unwrap().position, seconds(90));
}

#[test]
fn a_refused_command_looks_for_the_amp_at_once() {
    let mut sim = Sim::new(tracks(1));
    for _ in 0..7 {
        sim.wait_for_poll();
        sim.reply(NO_REPLY);
    }
    // The amp is off for hours, and the next try is up to 30 s away. Then
    // someone switches it on and presses play.
    sim.now += seconds(3);
    assert_eq!(sim.requests_of(Command::Play), ["Poll"]);
    assert_eq!(sim.state.error, Some(PlayerError::Offline));
    // It is still busy with its own start.
    let mut waits = Vec::new();
    for _ in 0..3 {
        let sent = sim.now;
        sim.reply(NO_REPLY);
        sim.wait_for_poll();
        waits.push((sim.now - sent).as_secs());
    }
    assert_eq!(waits, [1, 2, 4]);
    // The old command does not come back.
    assert_eq!(changes(&sim.poll(Stopped, None, None)), [""; 0]);
    assert_eq!(sim.state.phase, Phase::Idle);
    // The next one works, and the amp kept its volume.
    assert_eq!(volume_of_start(&mut sim, Some(24)), None);
}

#[test]
fn a_held_key_does_not_flood_an_amp_that_is_off() {
    let mut sim = Sim::new(tracks(1));
    sim.wait_for_poll();
    sim.reply(NO_REPLY);
    let start = sim.now;
    let mut tries = 0;
    while sim.now < start + seconds(10) {
        sim.now += Duration::from_millis(30);
        if !sim.command(Command::VolumeUp).is_empty() {
            sim.reply(NO_REPLY);
            tries += 1;
        }
    }
    assert!((8..=10).contains(&tries), "{tries}");
}

#[test]
fn a_report_in_whole_seconds_does_not_hold_the_audio_back() {
    let mut sim = Sim::joined(tracks(1));
    sim.hears(Playing, 1);
    let sound = sim.state.pace().sound.unwrap();
    // The polls come a little later in each second.
    for position in 2..20 {
        sim.now += Duration::from_millis(30);
        sim.hears(Playing, position);
        let estimate = sim.state.pace().sound.unwrap().estimate(sim.now);
        assert_eq!(estimate, sound.estimate(sim.now), "{position}");
    }
}

#[test]
fn an_amp_that_ran_dry_gets_more_audio_from_then_on() {
    let mut sim = Sim::joined(tracks(2));
    sim.hears(Playing, 30);
    assert!(!sim.state.pace().has_run_dry);
    sim.hears(Transitioning, 30);
    assert!(sim.state.pace().has_run_dry);
    // The sound stood still, and the estimate starts again.
    sim.now += seconds(4);
    sim.hears(Playing, 31);
    let sound = sim.state.pace().sound.unwrap();
    assert_eq!(sound.estimate(sim.now), seconds(31));
    // Also in the next stream.
    sim.command(Command::Stop);
    sim.accept();
    sim.command(Command::Play);
    assert!(sim.state.pace().has_run_dry);
}

#[test]
fn the_end_of_the_music_is_not_a_lack_of_audio() {
    let mut sim = Sim::joined(tracks(1));
    assert_eq!(sim.sent(200), None);
    sim.hears(Playing, 198);
    sim.hears(Transitioning, 198);
    assert!(!sim.state.pace().has_run_dry);
}

#[test]
fn an_amp_without_a_position_still_reaches_the_next_track() {
    let mut sim = Sim::new(vec![flac("a"), mp3("b")]);
    sim.command(Command::Play);
    sim.start_joined_at(None);
    sim.sent(200);
    for _ in 0..150 {
        sim.wait_for_poll();
        assert_eq!(changes(&sim.poll(Playing, None, None)), [""; 0]);
    }
    assert_eq!(sim.following().place(), None);
    // The feeder needs an estimate, or the amp gets no more audio.
    assert!(sim.state.pace().sound.is_some());
    sim.now += seconds(52);
    sim.wait_for_poll();
    assert_eq!(changes(&sim.poll(Transitioning, None, None)), ["Stop"]);
}

// Pause

#[test]
fn a_pause_of_a_joined_stream_is_a_stop_and_a_new_stream() {
    let mut sim = Sim::joined(tracks(3));
    let second = sim.append(200);
    sim.hears(Playing, 230);
    assert_eq!(names(&sim.command(Command::Pause)), ["Stop"]);
    assert_eq!(sim.accept(), [Effect::CloseStream]);
    assert!(matches!(sim.state.phase, Phase::Paused(_)));
    // The queue can change in the meantime.
    let first = sim.entry(0).id;
    sim.command(Command::Remove(first));
    let effects = sim.command(Command::Play);
    assert_eq!(sim.opened_at(&effects), (second, seconds(30)));
    sim.start_joined();
    assert_eq!(sim.append(170), sim.entry(1).id);
}

#[test]
fn a_seek_during_a_pause_moves_the_place() {
    let mut sim = Sim::joined(tracks(1));
    sim.hears(Playing, 60);
    sim.command(Command::TogglePause);
    sim.accept();
    assert_eq!(
        changes(&sim.command(Command::SeekBack(seconds(20)))),
        [""; 0]
    );
    let effects = sim.command(Command::TogglePause);
    assert_eq!(sim.opened_at(&effects).1, seconds(40));
}

#[test]
fn a_pause_during_the_start_keeps_the_place() {
    let mut sim = Sim::new(tracks(1));
    sim.command(Command::Play);
    assert_eq!(sim.command(Command::Pause), [Effect::CloseStream]);
    assert!(matches!(&sim.state.phase, Phase::Paused(place) if place.position.is_zero()));

    // The `Play` is on its way, so a `Stop` must follow it.
    sim.command(Command::Play);
    let port = sim.port();
    sim.news(News::Ready(port));
    sim.accept();
    assert_eq!(sim.command(Command::Pause), []);
    assert_eq!(sim.accept(), []);
    sim.now += STOP_AFTER_PLAY;
    assert_eq!(names(&sim.send(Input::Tick)), ["Stop"]);
}

#[test]
fn a_pause_of_another_remote_ends_a_joined_stream() {
    let mut sim = Sim::joined(tracks(1));
    sim.hears(Playing, 60);
    assert_eq!(names(&sim.hears(Paused, 61)), ["Stop"]);
    sim.accept();
    assert!(matches!(&sim.state.phase, Phase::Paused(place) if place.position == seconds(60)));
}

#[test]
fn a_direct_track_uses_the_pause_of_the_amp() {
    let mut sim = Sim::direct(vec![mp3("a")]);
    sim.hears(Playing, 20);
    assert_eq!(names(&sim.command(Command::TogglePause)), ["Pause"]);
    assert!(!sim.state.is_playing() || sim.in_flight().is_some());
    sim.accept();
    // An old state does not count.
    sim.hears(Playing, 21);
    assert!(sim.following().is_paused);
    for _ in 0..3 {
        sim.hears(Paused, 21);
        assert!(sim.following().is_paused);
    }
    assert_eq!(names(&sim.command(Command::TogglePause)), ["Play"]);
    sim.accept();
    sim.hears(Paused, 21);
    assert!(!sim.following().is_paused);
}

#[test]
fn another_remote_can_pause_a_direct_track() {
    let mut sim = Sim::direct(vec![mp3("a")]);
    sim.hears(Playing, 20);
    sim.hears(Paused, 21);
    assert!(sim.following().is_paused);
    sim.hears(Playing, 21);
    assert!(!sim.following().is_paused);
}

#[test]
fn a_seek_in_a_direct_track_goes_to_the_amp() {
    let mut sim = Sim::direct(vec![mp3("a")]);
    sim.hears(Playing, 20);
    let ten = seconds(10);
    assert_eq!(
        sim.command(Command::SeekForward(ten)).last(),
        Some(&Effect::Request(
            sim.state.requests,
            AmpRequest::Seek(seconds(30))
        ))
    );
    // Two presses during the request are one more seek.
    sim.command(Command::SeekForward(ten));
    sim.command(Command::SeekForward(ten));
    sim.accept();
    assert_eq!(sim.in_flight(), Some(AmpRequest::Seek(seconds(50))));
    // The next one counts from there, also before the amp says so.
    sim.accept();
    sim.command(Command::SeekBack(ten));
    assert_eq!(sim.in_flight(), Some(AmpRequest::Seek(seconds(40))));
}

// The end

#[test]
fn a_stream_that_never_says_stopped_ends_the_queue() {
    let mut sim = Sim::joined(tracks(1));
    assert_eq!(sim.sent(200), None);
    sim.hears(Playing, 198);
    // The SA2 reports a wrong position now.
    sim.hears(Transitioning, 185);
    sim.hears(Transitioning, 185);
    assert_eq!(changes(&sim.hears(Transitioning, 185)), ["Stop"]);
    assert_eq!(sim.accept(), [Effect::CloseStream]);
    assert_eq!(sim.state.phase, Phase::Idle);
    assert_eq!(sim.cursor(), Cursor::Before(1));
    // `Play` starts the queue again.
    let effects = sim.command(Command::Play);
    assert_eq!(sim.opened_at(&effects).0, sim.entry(0).id);
}

#[test]
fn the_last_position_can_be_some_seconds_before_the_end() {
    // From a real run on the SA2. It left `PLAYING` 3.6 s before the end, and
    // the position is in whole seconds.
    let mut sim = Sim::joined(vec![flac("a"), mp3("b")]);
    assert_eq!(sim.sent(200), None);
    sim.hears(Playing, 196);
    let last = sim.now;
    let mut wrong_position = 197;
    while changes(&sim.hears(Transitioning, wrong_position)) != ["Stop"] {
        assert!(sim.now - last < seconds(8), "the end was not noticed");
        wrong_position -= 1;
    }
    // The last sound must not be cut off.
    assert!(sim.now - last >= seconds(4));

    // The same with a direct track, which ends with `STOPPED`.
    let mut sim = Sim::direct(vec![mp3("a"), mp3("b")]);
    sim.hears(Playing, 196);
    sim.hears(Transitioning, 0);
    while changes(&sim.hears(Stopped, 0)) != ["SetUri"] {
        assert!(sim.now - last < seconds(300), "the end was not noticed");
    }
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn a_last_track_that_no_poll_saw_does_not_play_again() {
    // The second track is too short for the time between two polls. Or the amp
    // never gives a position.
    let mut sim = Sim::joined(tracks(2));
    sim.append(200);
    assert_eq!(sim.sent(201), None);
    sim.hears(Playing, 199);
    assert_eq!(sim.cursor(), Cursor::At(0));
    sim.now += seconds(4);
    assert_eq!(changes(&sim.hears(Transitioning, 201)), ["Stop"]);
    assert_eq!(sim.cursor(), Cursor::Before(2));
    assert_eq!(sim.accept(), [Effect::CloseStream]);
    assert!(matches!(sim.state.phase, Phase::Idle));
}

#[test]
fn a_direct_track_ends_with_stopped() {
    let mut sim = Sim::direct(vec![mp3("a"), mp3("b")]);
    sim.hears(Playing, 199);
    // The SA2 drops the URL at the end.
    sim.wait_for_poll();
    sim.poll(Stopped, None, Some(0));
    sim.wait_for_poll();
    assert_eq!(names(&sim.poll(Stopped, None, Some(0))), ["SetUri"]);
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn a_direct_track_of_unknown_length_ends_the_queue() {
    let mut track = mp3("a");
    track.resource.duration = None;
    let mut sim = Sim::direct(vec![track, mp3("b")]);
    sim.hears(Playing, 199);
    sim.hears(Stopped, 0);
    assert_eq!(sim.state.error, Some(PlayerError::LengthUnknown));
    assert_eq!(sim.cursor(), Cursor::At(0));
    assert!(matches!(sim.state.phase, Phase::Stopped(_)));
}

#[test]
fn next_after_the_last_track_stops() {
    let mut sim = Sim::joined(tracks(1));
    assert_eq!(names(&sim.command(Command::Next)), ["Stop"]);
    sim.accept();
    assert_eq!(sim.state.phase, Phase::Idle);
}

// Old and lost results

#[test]
fn an_old_result_frees_the_way() {
    let mut sim = Sim::joined(vec![flac("a"), mp3("b")]);
    sim.wait_for_poll();
    assert_eq!(sim.command(Command::Next), []);
    // The poll belongs to the stream before this one.
    assert_eq!(names(&sim.poll(Stopped, None, Some(0))), ["Stop"]);
    assert_eq!(names(&sim.accept()), ["SetUri"]);
}

#[test]
fn news_of_an_old_stream_has_no_effect() {
    let mut sim = Sim::joined(tracks(2));
    let old = sim.state.generation;
    sim.command(Command::Stop);
    sim.accept();
    sim.command(Command::Play);
    assert_eq!(
        sim.send(Input::Stream(old, News::TrackSent(seconds(9)))),
        []
    );
    assert_eq!(sim.send(Input::Stream(old, News::Opened)), []);
}

#[test]
fn a_second_result_for_one_request_has_no_effect() {
    let mut sim = Sim::new(vec![mp3("a")]);
    sim.command(Command::Play);
    let number = sim.state.requests;
    sim.accept();
    assert_eq!(sim.send(Input::Done(number, Ok(Reply::Accepted))), []);
    assert_eq!(sim.in_flight(), Some(AmpRequest::Play));
}

#[test]
fn a_direct_track_whose_play_got_lost_is_found_again() {
    let mut sim = Sim::new(vec![mp3("a")]);
    sim.command(Command::Play);
    sim.accept();
    sim.reply(NO_REPLY);
    assert_eq!(sim.state.error, Some(PlayerError::Offline));
    assert!(matches!(sim.state.phase, Phase::Stopped(Some(_))));
    sim.hears(Playing, 4);
    assert_eq!(sim.following().place().unwrap().position, seconds(4));
}

#[test]
fn an_old_key_press_has_no_effect_when_the_amp_comes_back() {
    let mut sim = Sim::direct(vec![mp3("a")]);
    sim.hears(Playing, 20);
    sim.wait_for_poll();
    sim.command(Command::VolumeUp);
    sim.command(Command::Pause);
    sim.command(Command::SeekForward(seconds(10)));
    assert_eq!(sim.reply(NO_REPLY), []);
    for command in [Command::VolumeUp, Command::Pause, Command::Next] {
        assert_eq!(changes(&sim.command(command)), [""; 0]);
        assert_eq!(sim.state.error, Some(PlayerError::Offline));
    }
    for _ in 0..3 {
        assert_eq!(changes(&sim.hears(Playing, 30)), [""; 0]);
    }
}

#[test]
fn a_stop_without_an_answer_is_reported() {
    let mut sim = Sim::joined(tracks(1));
    assert_eq!(names(&sim.command(Command::Stop)), ["Stop"]);
    assert_eq!(sim.reply(NO_REPLY), [Effect::CloseStream]);
    assert_eq!(sim.state.error, Some(PlayerError::StopNotConfirmed));
    // The rest of our own audio is not another app.
    sim.hears(Playing, 9);
    assert_eq!(sim.state.phase, Phase::Stopped(None));
}

#[test]
fn a_pause_keeps_its_place_while_another_app_plays() {
    let mut sim = Sim::joined(tracks(1));
    sim.hears(Playing, 60);
    sim.command(Command::Pause);
    sim.accept();
    sim.wait_for_poll();
    sim.poll(Playing, Some("other"), Some(3));
    assert_eq!(names(&sim.command(Command::Play)), ["Stop"]);
    let effects = sim.accept();
    assert_eq!(sim.opened_at(&effects).1, seconds(60));
}

#[test]
fn a_stop_does_not_reach_another_app() {
    let mut sim = Sim::joined(tracks(1));
    sim.wait_for_poll();
    assert_eq!(sim.command(Command::Stop), []);
    let effects = sim.poll(Playing, Some("other"), Some(3));
    assert_eq!(effects, [Effect::CloseStream]);
    assert_eq!(sim.state.phase, Phase::Detached);
}

#[test]
fn a_stream_that_the_amp_did_not_open_does_not_play() {
    let mut sim = Sim::new(tracks(1));
    sim.command(Command::Play);
    let port = sim.port();
    sim.news(News::Ready(port));
    sim.accept();
    sim.accept();
    sim.hears(Transitioning, 0);
    assert_eq!(sim.hears(Playing, 0), []);
    sim.news(News::Opened);
    assert_eq!(sim.hears(Playing, 0), [Effect::ClosePort]);
}

#[test]
fn a_pause_just_after_play_still_sends_stop() {
    let mut sim = Sim::new(vec![mp3("a")]);
    sim.command(Command::Play);
    sim.accept();
    sim.accept();
    // The SA2 can report this for some seconds, and then it plays.
    sim.hears(Stopped, 0);
    sim.now += STOP_AFTER_PLAY;
    assert_eq!(names(&sim.command(Command::Pause)), ["Stop"]);
}

#[test]
fn a_length_from_the_amp_is_enough() {
    let mut track = mp3("a");
    track.resource.duration = None;
    let mut sim = Sim::direct(vec![track, mp3("b")]);
    sim.wait_for_poll();
    let uri = sim
        .state
        .loaded
        .as_ref()
        .map(|url| url.as_str().to_string());
    sim.reply(Ok(Reply::Poll(Poll {
        state: Playing,
        track_uri: uri,
        position: Some(seconds(89)),
        duration: Some(seconds(90)),
    })));
    sim.hears(Stopped, 0);
    assert_eq!(names(&sim.hears(Stopped, 0)), ["SetUri"]);
    assert_eq!(sim.cursor(), Cursor::At(1));
}

#[test]
fn next_after_the_last_track_ends_a_pause() {
    let mut sim = Sim::joined(tracks(1));
    sim.command(Command::Pause);
    sim.accept();
    sim.command(Command::Next);
    assert_eq!(sim.state.phase, Phase::Idle);
}

#[test]
fn a_quit_stops_a_direct_track_whose_play_got_lost() {
    let mut sim = Sim::new(vec![mp3("a")]);
    sim.command(Command::Play);
    sim.accept();
    sim.reply(NO_REPLY);
    assert_eq!(names(&sim.send(Input::Shutdown)), ["Stop"]);
}

// Volume

fn volume_after(start: Option<u16>, command: Command, max_volume: Option<u16>) -> Option<u16> {
    let mut sim = Sim::new(vec![]);
    sim.state.volume_rules.max = max_volume;
    assert_eq!(sim.requests_of(command), ["GetVolume"]);
    match sim.volume(start).as_slice() {
        [Effect::Request(_, AmpRequest::SetVolume(volume))] => Some(*volume),
        [] => None,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_key_press_is_one_step_of_volume() {
    for (start, up, down) in [
        (24, Some(26), Some(22)),
        (0, Some(2), None),
        (1, Some(3), Some(0)),
        (99, Some(100), Some(97)),
        (100, None, Some(98)),
        (59, Some(61), Some(57)),
    ] {
        let start = Some(start);
        assert_eq!(volume_after(start, Command::VolumeUp, None), up);
        assert_eq!(volume_after(start, Command::VolumeDown, None), down);
    }
    for (start, up) in [(57, Some(59)), (59, Some(60)), (60, None), (80, None)] {
        assert_eq!(volume_after(Some(start), Command::VolumeUp, Some(60)), up);
    }
    // From above the limit, it goes down by one step and not at once.
    assert_eq!(
        volume_after(Some(80), Command::VolumeDown, Some(60)),
        Some(78)
    );
}

/// A player with these rules, one track, and an amp that is quiet.
fn with_rules(rules: VolumeRules) -> Sim {
    let mut sim = Sim {
        state: PlayerState::new(rules),
        now: Duration::ZERO,
        looks_at_volume: true,
    };
    sim.command(Command::Add(tracks(1)));
    sim.poll(Stopped, None, None);
    sim
}

const START_AT_20: VolumeRules = VolumeRules {
    start: Some(20),
    max: None,
};

/// Answers everything for a time in which the amp is quiet. Gives the
/// requests that change something.
fn stay_quiet(sim: &mut Sim, time: Duration, volume: u16) -> Vec<String> {
    let end = sim.now + time;
    let mut sent = Vec::new();
    while sim.now < end {
        let effects = match sim.in_flight() {
            Some(AmpRequest::Poll) => sim.poll(Stopped, None, None),
            Some(AmpRequest::GetVolume) => sim.volume(Some(volume)),
            Some(_) => sim.accept(),
            None => {
                sim.now += time / 20;
                sim.send(Input::Tick)
            }
        };
        sent.extend(changes(&effects));
    }
    while sim.in_flight().is_some() {
        sim.volume(Some(volume));
    }
    sent
}

/// Presses play. Gives the new volume, if the player sets one before it opens
/// the stream.
fn volume_of_start(sim: &mut Sim, volume: Option<u16>) -> Option<u16> {
    let mut effects = sim.command(Command::Play);
    let mut new = None;
    for _ in 0..4 {
        effects = match sim.in_flight() {
            Some(AmpRequest::GetVolume) => sim.volume(volume),
            Some(AmpRequest::SetVolume(volume)) => {
                assert_eq!(new.replace(volume), None);
                sim.accept()
            }
            Some(AmpRequest::Poll) => sim.poll(Stopped, None, None),
            Some(other) => panic!("{other:?}"),
            None => break,
        };
    }
    assert_eq!(sim.opened_at(&effects).0, sim.entry(0).id);
    new
}

/// What a new player sets before its first sound, if the amp has this volume.
fn first_volume(volume: Option<u16>, rules: VolumeRules) -> Option<u16> {
    volume_of_start(&mut with_rules(rules), volume)
}

#[test]
fn a_start_sets_the_volume() {
    let rules = |start, max| VolumeRules {
        start: Some(start),
        max,
    };
    assert_eq!(first_volume(Some(40), rules(20, None)), Some(20));
    assert_eq!(first_volume(Some(12), rules(20, None)), Some(20));
    assert_eq!(first_volume(Some(20), rules(20, None)), None);
    assert_eq!(first_volume(Some(40), rules(20, Some(15))), Some(15));
    assert_eq!(first_volume(Some(40), rules(500, None)), Some(100));
    assert_eq!(first_volume(None, rules(20, None)), None);
}

#[test]
fn a_player_that_plays_nothing_leaves_the_volume_alone() {
    // A record plays on the amp, and the player starts.
    let mut sim = with_rules(START_AT_20);
    assert_eq!(stay_quiet(&mut sim, seconds(60), 45), [""; 0]);
    assert_eq!(sim.state.volume, Some(45));
    // Its first sound still gets the volume of the start.
    assert_eq!(volume_of_start(&mut sim, Some(45)), Some(20));
}

/// The amp goes away at this volume, and comes back while nothing of ours
/// plays.
fn go_away(sim: &mut Sim, volume: u16) {
    sim.looks_at_volume = true;
    sim.wait_for_poll();
    sim.state.volume = Some(volume);
    sim.reply(NO_REPLY);
    sim.wait_for_poll();
    sim.poll(Stopped, None, None);
}

#[test]
fn an_amp_that_comes_back_louder_gets_its_old_volume_before_the_next_sound() {
    // From a real run on the SA2. Its UPnP service stopped, and came back with
    // a volume of 40 in place of 12.
    for (now, expected) in [(40, Some(12)), (12, None), (8, None)] {
        let mut sim = Sim::joined(tracks(1));
        sim.command(Command::Pause);
        sim.accept();
        go_away(&mut sim, 12);
        // Until then, someone can listen to a record.
        assert_eq!(stay_quiet(&mut sim, seconds(60), now), [""; 0]);
        assert_eq!(volume_of_start(&mut sim, Some(now)), expected);
    }
}

#[test]
fn the_lowest_volume_before_an_outage_counts() {
    let mut sim = Sim::new(tracks(1));
    for volume in [12, 40, 8, 40] {
        go_away(&mut sim, volume);
    }
    assert_eq!(volume_of_start(&mut sim, Some(40)), Some(8));
}

#[test]
fn an_amp_that_comes_back_louder_during_our_music_gets_its_old_volume_at_once() {
    let mut sim = Sim::joined(tracks(1));
    sim.state.volume = Some(12);
    for _ in 0..2 {
        sim.wait_for_poll();
        sim.reply(NO_REPLY);
        let port = sim.port();
        sim.wait_for_poll();
        let effects = sim.poll(Playing, Some(port.as_str()), Some(20));
        assert_eq!(names(&effects), ["GetVolume"]);
        sim.volume(Some(40));
        assert_eq!(sim.in_flight(), Some(AmpRequest::SetVolume(12)));
        // It goes away again, so the next try comes later.
        sim.reply(NO_REPLY);
    }
}

#[test]
fn another_app_keeps_its_volume_until_it_stops() {
    let mut sim = with_rules(START_AT_20);
    sim.volume(Some(10));
    sim.wait_for_poll();
    sim.poll(Playing, Some("other"), Some(5));
    sim.now += seconds(5);
    for _ in 0..4 {
        match sim.in_flight() {
            Some(AmpRequest::Poll) => sim.poll(Playing, Some("other"), Some(9)),
            Some(_) => sim.volume(Some(10)),
            None => sim.send(Input::Tick),
        };
    }
    while sim.in_flight().is_some() {
        sim.volume(Some(10));
    }
    // The other app is quiet, so the volume of our start is louder. First it
    // must stop.
    assert_eq!(sim.requests_of(Command::Play), ["Stop"]);
    assert_eq!(names(&sim.accept()), ["GetVolume"]);
    sim.volume(Some(10));
    assert_eq!(sim.in_flight(), Some(AmpRequest::SetVolume(20)));
}

#[test]
fn a_volume_that_someone_chose_stays() {
    // The amp was away at 12, and comes back with 40.
    for (command, chosen) in [
        (Command::VolumeUp, Some(42)),
        (Command::VolumeDown, Some(38)),
        (Command::VolumeTowards(15), Some(15)),
        // The person saw this value and wants it.
        (Command::VolumeTowards(40), None),
    ] {
        let mut sim = Sim::new(tracks(1));
        go_away(&mut sim, 12);
        stay_quiet(&mut sim, seconds(10), 40);
        assert_eq!(sim.requests_of(command.clone()), ["GetVolume"]);
        sim.volume(Some(40));
        let new = match sim.in_flight() {
            Some(AmpRequest::SetVolume(volume)) => Some(volume),
            _ => None,
        };
        assert_eq!(new, chosen, "{command:?}");
        if new.is_some() {
            sim.accept();
        }
        let now = Some(new.unwrap_or(40));
        assert_eq!(volume_of_start(&mut sim, now), None, "{command:?}");
    }
}

#[test]
fn a_start_after_a_long_silence_is_not_loud() {
    let quiet = |hours: u64, volume, command: Option<Command>| {
        let mut sim = with_rules(START_AT_20);
        volume_of_start(&mut sim, Some(20));
        sim.start_joined();
        // The evening gets louder, and ends.
        sim.command(Command::Pause);
        sim.accept();
        if let Some(command) = command {
            stay_quiet(&mut sim, seconds(3 * 3600), volume);
            sim.command(command);
            while sim.in_flight().is_some() {
                sim.volume(Some(volume));
            }
        }
        assert_eq!(stay_quiet(&mut sim, seconds(hours * 3600), volume), [""; 0]);
        volume_of_start(&mut sim, Some(volume))
    };
    assert_eq!(quiet(5, 45, None), None);
    assert_eq!(quiet(7, 45, None), Some(20));
    // It never gets louder by itself.
    assert_eq!(quiet(7, 8, None), None);
    // A person who touches the volume starts the time again.
    let same = Some(Command::VolumeTowards(45));
    assert_eq!(quiet(5, 45, same.clone()), None);
    assert_eq!(quiet(7, 45, same), Some(20));
}

#[test]
fn long_music_is_no_silence() {
    let mut sim = with_rules(START_AT_20);
    volume_of_start(&mut sim, Some(20));
    sim.start_joined();
    sim.looks_at_volume = false;
    for hour in 0..8 {
        sim.now += seconds(3600);
        sim.send(Input::Tick);
        let port = sim.port();
        sim.poll(Playing, Some(port.as_str()), Some(hour * 3600));
    }
    assert_eq!(sim.state.volume_check, None);
}

#[test]
fn a_wanted_volume_is_low_at_once_and_high_in_steps() {
    for (start, wanted, max, expected) in [
        (24, 100, None, Some(29)),
        (24, 27, None, Some(27)),
        (24, 24, None, None),
        (24, 0, None, Some(0)),
        (24, u16::MAX, Some(26), Some(26)),
        // From above the limit, only down.
        (80, 90, Some(60), None),
        (80, 70, Some(60), Some(70)),
        (98, 200, None, Some(100)),
    ] {
        let command = Command::VolumeTowards(wanted);
        let new = volume_after(Some(start), command, max);
        assert_eq!(new, expected, "{start} {wanted}");
    }
}

#[test]
fn the_last_wish_of_a_slider_counts() {
    let mut sim = Sim::new(vec![]);
    sim.command(Command::VolumeTowards(20));
    sim.command(Command::VolumeTowards(18));
    sim.volume(Some(24));
    assert_eq!(sim.in_flight(), Some(AmpRequest::SetVolume(18)));
    sim.command(Command::VolumeTowards(10));
    assert_eq!(names(&sim.accept()), ["GetVolume"]);
    sim.volume(Some(18));
    assert_eq!(sim.in_flight(), Some(AmpRequest::SetVolume(10)));
    assert_eq!(sim.accept(), []);
}

#[test]
fn an_old_volume_just_after_a_change_does_not_count() {
    // The SA2 reports the old value for up to 0.4 s.
    let mut sim = Sim::new(vec![]);
    sim.command(Command::VolumeTowards(5));
    sim.volume(Some(24));
    sim.accept();
    sim.now += Duration::from_millis(400);
    sim.command(Command::VolumeUp);
    sim.volume(Some(24));
    assert_eq!(sim.in_flight(), Some(AmpRequest::SetVolume(7)));
    sim.accept();
    // Later, someone can have changed it at the amp.
    sim.now += seconds(2);
    sim.command(Command::VolumeUp);
    if sim.in_flight() == Some(AmpRequest::Poll) {
        sim.poll(Stopped, None, None);
    }
    sim.volume(Some(30));
    assert_eq!(sim.in_flight(), Some(AmpRequest::SetVolume(32)));
}

#[test]
fn an_unknown_volume_does_not_change() {
    assert_eq!(volume_after(None, Command::VolumeUp, None), None);
    let mut sim = Sim::new(vec![]);
    sim.command(Command::VolumeUp);
    let no_range = Reply::Volume {
        volume: Some(24),
        range: None,
    };
    assert_eq!(sim.reply(Ok(no_range)), []);
    assert_eq!(sim.state.error, Some(PlayerError::VolumeUnknown));
}

#[test]
fn a_held_key_does_not_build_up() {
    let mut sim = Sim::new(vec![]);
    sim.command(Command::VolumeUp);
    sim.command(Command::VolumeDown);
    sim.volume(Some(24));
    sim.command(Command::VolumeUp);
    assert_eq!(sim.in_flight(), Some(AmpRequest::SetVolume(26)));
    assert_eq!(sim.accept(), []);
    assert_eq!(sim.state.volume, Some(26));
}

#[test]
fn a_failed_change_is_not_sent_again() {
    let mut sim = Sim::new(vec![]);
    sim.command(Command::VolumeUp);
    sim.volume(Some(24));
    assert_eq!(sim.reply(FAULT), []);
    assert_eq!(sim.state.volume, Some(24));
    assert_eq!(sim.state.error, Some(PlayerError::Refused(Some(701))));
}

// Quit

fn finished(result: StopResult) -> Effect {
    Effect::Finished(result)
}

#[test]
fn a_quit_stops_the_music_first() {
    let mut sim = Sim::joined(tracks(2));
    assert_eq!(names(&sim.send(Input::Shutdown)), ["Stop"]);
    assert_eq!(sim.command(Command::Play), []);
    assert_eq!(
        sim.accept(),
        [Effect::CloseStream, finished(StopResult::Stopped)]
    );
    assert_eq!(sim.command(Command::Play), []);
    sim.now += seconds(60);
    assert_eq!(sim.send(Input::Tick), []);
}

#[test]
fn a_quit_does_not_wait_for_a_poll() {
    let mut sim = Sim::joined(tracks(1));
    sim.wait_for_poll();
    let old = sim.state.requests;
    assert_eq!(names(&sim.send(Input::Shutdown)), ["Stop"]);
    assert_eq!(sim.send(Input::Done(old, NO_REPLY)), []);
    assert_eq!(sim.accept().last(), Some(&finished(StopResult::Stopped)));
}

#[test]
fn a_quit_lets_a_command_finish() {
    let mut sim = Sim::new(vec![mp3("a")]);
    sim.command(Command::Play);
    sim.accept();
    assert_eq!(sim.in_flight(), Some(AmpRequest::Play));
    assert_eq!(sim.send(Input::Shutdown), []);
    // The amp may have got the `Play`.
    assert_eq!(names(&sim.reply(NO_REPLY)), ["Stop"]);
    assert_eq!(sim.accept(), [finished(StopResult::Stopped)]);
}

#[test]
fn a_quit_sends_nothing_if_nothing_plays() {
    let nothing = [finished(StopResult::NothingToStop)];
    let mut sim = Sim::new(tracks(1));
    assert_eq!(sim.send(Input::Shutdown), nothing);

    let mut sim = Sim::joined(tracks(1));
    sim.command(Command::Pause);
    sim.accept();
    assert_eq!(sim.send(Input::Shutdown), nothing);

    let mut sim = Sim::joined(tracks(1));
    sim.wait_for_poll();
    sim.poll(Playing, Some("other"), None);
    assert_eq!(sim.send(Input::Shutdown), nothing);

    // Only the port is open so far.
    let mut sim = Sim::new(tracks(1));
    sim.command(Command::Play);
    let effects = sim.send(Input::Shutdown);
    assert_eq!(effects, [Effect::CloseStream, nothing[0].clone()]);
}

#[test]
fn a_quit_tries_once_if_the_amp_is_offline() {
    let mut sim = Sim::joined(tracks(1));
    sim.wait_for_poll();
    sim.reply(NO_REPLY);
    assert_eq!(names(&sim.send(Input::Shutdown)), ["Stop"]);
    assert_eq!(
        sim.reply(NO_REPLY),
        [Effect::CloseStream, finished(StopResult::NotConfirmed)]
    );
}

#[test]
fn a_refused_stop_is_not_a_success() {
    let mut sim = Sim::joined(tracks(1));
    sim.send(Input::Shutdown);
    let effects = sim.reply(FAULT);
    assert_eq!(effects.last(), Some(&finished(StopResult::NotConfirmed)));
}

#[test]
fn a_port_that_does_not_open_is_reported() {
    let mut sim = Sim::new(tracks(1));
    sim.command(Command::Play);
    let error = OpenError::Io(ErrorKind::AddrInUse);
    assert_eq!(sim.news(News::PortFailed(error)), [Effect::CloseStream]);
    assert_eq!(sim.state.error, Some(PlayerError::PortFailed(error)));
}

#[test]
fn replace_plays_the_new_tracks() {
    let mut sim = Sim::joined(tracks(3));
    assert_eq!(sim.command(Command::Replace(tracks(2))), []);
    assert_eq!(sim.state.queue.entries().len(), 2);
    let change = sim.ordered();
    assert_eq!(change.1.entry, sim.entry(0));
    sim.went_on(change, 6);
    sim.hears(Playing, 7);
    assert_eq!(sim.cursor(), Cursor::At(0));
    // Without a stream that runs, it starts one.
    sim.command(Command::Stop);
    sim.accept();
    let effects = sim.command(Command::Replace(tracks(1)));
    assert_eq!(sim.opened_at(&effects).0, sim.entry(0).id);
}

// Random sequences

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        6 => any::<u8>().prop_map(Event::Press),
        6 => (0..4000_u16).prop_map(Event::Wait),
        12 => (any::<u8>(), 0..300_u16).prop_map(|(kind, value)| Event::Answer(kind, value)),
        6 => (any::<u8>(), 0..300_u16).prop_map(|(kind, value)| Event::Feed(kind, value)),
        1 => Just(Event::Shutdown),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 2000,
        // A failure prints its events. Turn them into a test above.
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn random_events_break_no_rule(events in prop::collection::vec(event(), 1..150)) {
        check(events);
    }
}

#[test]
fn a_stop_that_failed_can_be_tried_again() {
    for result in [FAULT, NO_REPLY] {
        let mut sim = Sim::direct(vec![mp3("a")]);
        assert_eq!(changes(&sim.command(Command::Stop)), ["Stop"]);
        sim.reply(result);
        assert_eq!(sim.state.phase, Phase::Stopped(None));
        // The amp reads the file by itself, so it plays on.
        sim.hears(Playing, 30);
        if sim.in_flight() == Some(AmpRequest::GetVolume) {
            sim.volume(Some(24));
        }
        if sim.in_flight() == Some(AmpRequest::Poll) {
            sim.hears(Playing, 31);
        }
        assert_eq!(changes(&sim.command(Command::Stop)), ["Stop"]);
        sim.accept();
        assert_eq!(changes(&sim.command(Command::Stop)), [""; 0]);
    }
}

#[test]
fn a_quit_stops_the_music_after_a_stop_that_failed() {
    let mut sim = Sim::direct(vec![mp3("a")]);
    sim.command(Command::Stop);
    sim.reply(FAULT);
    assert_eq!(changes(&sim.send(Input::Shutdown)), ["Stop"]);

    // Not the music of another app.
    let mut sim = Sim::direct(vec![mp3("a")]);
    sim.command(Command::Stop);
    sim.reply(FAULT);
    sim.wait_for_poll();
    sim.poll(Playing, Some("http://192.168.1.9/other"), Some(5));
    assert_eq!(changes(&sim.send(Input::Shutdown)), [""; 0]);
}

#[test]
fn a_second_press_counts_while_the_first_is_on_its_way() {
    let mut sim = Sim::direct(vec![mp3("a")]);
    assert_eq!(changes(&sim.command(Command::TogglePause)), ["Pause"]);
    assert_eq!(changes(&sim.command(Command::TogglePause)), [""; 0]);
    // The SA2 ignores a command that comes too soon after the one before it.
    assert_eq!(changes(&sim.accept()), [""; 0]);
    let now = crate::snapshot::snapshot(&sim.state, Instant::now(), 0, 0);
    assert_eq!(now.playback, Playback::Playing, "the last wish");
    let position = now.current.and_then(|current| current.position);
    assert!(!position.unwrap().is_moving, "nothing plays yet");
    sim.now += PAUSE_GAP - Duration::from_millis(1);
    assert_eq!(changes(&sim.send(Input::Tick)), [""; 0]);
    if sim.in_flight() == Some(AmpRequest::Poll) {
        sim.hears(Paused, 3);
    }
    sim.now += Duration::from_millis(1);
    assert_eq!(changes(&sim.send(Input::Tick)), ["Play"]);
    assert_eq!(changes(&sim.command(Command::Pause)), [""; 0]);
    assert_eq!(changes(&sim.accept()), [""; 0]);
    sim.now += PAUSE_GAP;
    assert_eq!(changes(&sim.send(Input::Tick)), ["Pause"]);
    // The third press takes the second one back.
    sim.command(Command::Play);
    sim.command(Command::Pause);
    sim.accept();
    sim.now += PAUSE_GAP;
    assert_eq!(changes(&sim.send(Input::Tick)), [""; 0]);
    assert!(sim.following().is_paused);
}

#[test]
fn a_seek_before_a_direct_track_starts_does_nothing() {
    let mut sim = Sim::new(vec![mp3("a")]);
    sim.command(Command::Play);
    sim.command(Command::Pause);
    sim.accept();
    sim.command(Command::SeekForward(seconds(30)));
    let Phase::Paused(place) = &sim.state.phase else {
        panic!("{:?}", sim.state.phase);
    };
    // The amp would play the file from its beginning.
    assert_eq!(place.position, Duration::ZERO);
}

#[test]
fn an_app_that_takes_the_amp_during_our_start_keeps_it() {
    let mut sim = Sim::new(tracks(1));
    sim.command(Command::Play);
    sim.news(News::Ready(sim.port()));
    sim.accept();
    sim.accept();
    sim.news(News::Opened);
    let mut effects = Vec::new();
    while matches!(sim.state.phase, Phase::Starting(_)) {
        effects.extend(sim.wait_for_poll());
        if sim.in_flight() == Some(AmpRequest::Poll) {
            effects.extend(sim.poll(Playing, Some("http://192.168.1.9/other"), Some(5)));
        }
        sim.now += seconds(1);
        effects.extend(sim.send(Input::Tick));
        assert!(sim.now < seconds(60));
    }
    assert_eq!(sim.state.phase, Phase::Detached);
    assert_eq!(changes(&effects), [""; 0]);
    assert_eq!(sim.state.error, None);
}

#[test]
fn a_start_after_the_end_of_a_track_goes_to_the_next_one() {
    // The feeder found no audio after the place where it had to start.
    let start = |tracks| {
        let mut sim = Sim::new(tracks);
        sim.command(Command::Play);
        sim
    };
    let mut sim = start(vec![flac("a"), mp3("b")]);
    let effects = sim.news(News::TrackSent(Duration::ZERO));
    assert_eq!(changes(&effects), ["SetUri"]);
    assert_eq!(sim.cursor(), Cursor::At(1));

    let mut sim = start(vec![flac("a"), flac("b")]);
    let second = sim.sent(0).unwrap().id;
    let effects = sim.news(News::DoesNotFit {
        entry: second,
        reason: Unfit::NotFlac,
        end: Duration::ZERO,
    });
    assert_eq!(sim.opened_at(&effects), (second, Duration::ZERO));

    let mut sim = start(vec![flac("a")]);
    sim.news(News::TrackSent(Duration::ZERO));
    assert_eq!(sim.state.phase, Phase::Idle);
    assert_eq!(sim.state.error, None);
}

#[test]
fn a_pause_or_play_that_comes_too_soon_is_sent_again() {
    let mut sim = Sim::direct(vec![mp3("a")]);
    sim.command(Command::TogglePause);
    sim.accept();
    sim.now += PAUSE_GAP;
    assert_eq!(changes(&sim.command(Command::TogglePause)), ["Play"]);
    // The SA2 is still busy with the pause.
    assert_eq!(changes(&sim.reply(FAULT)), [""; 0]);
    assert!(sim.state.is_playing());
    assert_eq!(sim.state.error, None);
    sim.now += RETRY_AFTER;
    // A look at the amp can be on its way.
    let mut effects = sim.send(Input::Tick);
    if sim.in_flight() == Some(AmpRequest::Poll) {
        effects.extend(sim.hears(Paused, 3));
    }
    assert_eq!(changes(&effects), ["Play"]);
    sim.accept();
    assert!(!sim.following().is_paused);

    // Another press during the wait takes the wish back.
    sim.now += PAUSE_GAP;
    assert_eq!(changes(&sim.command(Command::TogglePause)), ["Pause"]);
    sim.reply(FAULT);
    sim.command(Command::TogglePause);
    sim.now += seconds(1);
    assert_eq!(changes(&sim.send(Input::Tick)), [""; 0]);

    // An amp that always refuses.
    let mut sim = Sim::direct(vec![mp3("a")]);
    let mut count = 0;
    sim.command(Command::Pause);
    while sim.state.error.is_none() {
        match sim.in_flight() {
            Some(AmpRequest::Pause) => {
                count += 1;
                sim.reply(FAULT);
            }
            Some(AmpRequest::Poll) => {
                sim.hears(Playing, 3);
            }
            Some(_) => {
                sim.volume(Some(24));
            }
            None => {
                sim.now += Duration::from_millis(250);
                sim.send(Input::Tick);
            }
        }
    }
    assert_eq!(sim.state.error, Some(PlayerError::Refused(Some(701))));
    assert_eq!(count, 1 + MAX_RETRIES);
    assert!(sim.state.is_playing());
}

#[test]
fn a_stop_waits_until_the_amp_can_hear_it() {
    let play = || {
        let mut sim = Sim::new(vec![mp3("a")]);
        sim.command(Command::Play);
        sim.accept();
        assert_eq!(names(&sim.accept()), ["Poll"]);
        sim
    };
    let mut sim = play();
    assert_eq!(changes(&sim.command(Command::Stop)), [""; 0]);
    sim.hears(Transitioning, 0);
    sim.now += STOP_AFTER_PLAY;
    assert_eq!(changes(&sim.send(Input::Tick)), ["Stop"]);

    let mut sim = play();
    assert_eq!(sim.send(Input::Shutdown), []);
    sim.now += STOP_AFTER_PLAY;
    assert_eq!(names(&sim.send(Input::Tick)), ["Stop"]);
    assert_eq!(sim.accept(), [Effect::Finished(StopResult::Stopped)]);
}

#[test]
fn a_change_at_the_amp_shows_after_two_seconds() {
    for is_playing in [false, true] {
        let mut sim = if is_playing {
            Sim::direct(vec![mp3("a")])
        } else {
            Sim::new(vec![])
        };
        sim.looks_at_volume = true;
        let (mut volumes, mut polls) = (0, 0);
        let start = sim.now;
        while sim.now < start + seconds(20) {
            match sim.in_flight() {
                Some(AmpRequest::GetVolume) => {
                    volumes += 1;
                    sim.volume(Some(20));
                }
                Some(AmpRequest::Poll) => {
                    polls += 1;
                    sim.hears(if is_playing { Playing } else { Stopped }, 3);
                }
                Some(other) => panic!("{other:?}"),
                None => {
                    sim.now += Duration::from_millis(250);
                    sim.send(Input::Tick);
                }
            }
        }
        assert!((9..=11).contains(&volumes), "{volumes} reads of the volume");
        let expected = if is_playing { 19..=21 } else { 9..=11 };
        assert!(expected.contains(&polls), "{polls} polls, {is_playing}");
    }
}

// The queue from the last time

fn restore(sim: &mut Sim, tracks: Vec<Track>, cursor: Cursor, position: u64) -> Vec<Effect> {
    sim.command(Command::Restore(SavedPlace {
        tracks,
        cursor,
        position: seconds(position),
    }))
}

#[test]
fn a_restored_queue_goes_on_at_its_place_when_the_user_says_so() {
    let mut sim = Sim::new(vec![]);
    assert_eq!(restore(&mut sim, tracks(3), Cursor::At(1), 50), []);
    let place = Place {
        entry: sim.entry(1),
        position: seconds(50),
    };
    assert_eq!(sim.state.phase, Phase::Paused(place));
    sim.wait_for_poll();
    sim.poll(Stopped, None, None);
    let effects = sim.command(Command::Play);
    assert_eq!(sim.opened_at(&effects), (sim.entry(1).id, seconds(50)));
}

#[test]
fn a_restored_queue_keeps_its_cursor_without_a_current_track() {
    let mut sim = Sim::new(vec![]);
    restore(&mut sim, tracks(3), Cursor::Before(2), 0);
    assert_eq!(
        (&sim.state.phase, sim.cursor()),
        (&Phase::Idle, Cursor::Before(2))
    );
    let effects = sim.command(Command::Play);
    assert_eq!(sim.opened_at(&effects).0, sim.entry(2).id);
}

#[test]
fn a_restored_place_is_possible() {
    // Only a joined stream can start in the middle, and never after the end.
    for (track, position, expected) in [(mp3("a"), 50, 0), (flac("a"), 900, 199)] {
        let mut sim = Sim::new(vec![]);
        restore(&mut sim, vec![track], Cursor::At(0), position);
        assert!(matches!(&sim.state.phase, Phase::Paused(place)
            if place.position == seconds(expected)));
    }
    let mut sim = Sim::new(vec![]);
    restore(&mut sim, tracks(1), Cursor::At(9), 0);
    assert_eq!(sim.cursor(), Cursor::Before(1));
}

#[test]
fn a_restored_queue_never_takes_the_place_of_another() {
    let mut sim = Sim::joined(tracks(1));
    assert_eq!(restore(&mut sim, tracks(3), Cursor::At(1), 50), []);
    assert_eq!(sim.state.queue.entries().len(), 1);
    sim.following();
}

#[test]
fn a_queue_comes_back_also_when_the_amp_is_offline() {
    let mut sim = Sim::new(vec![]);
    sim.wait_for_poll();
    sim.reply(NO_REPLY);
    restore(&mut sim, tracks(2), Cursor::At(0), 5);
    assert_eq!(sim.state.queue.entries().len(), 2);
}
