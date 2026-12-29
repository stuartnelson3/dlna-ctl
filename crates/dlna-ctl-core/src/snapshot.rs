//! What a frontend can show. Plain values, and no text.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::player::{Halt, Phase, PlayerError, PlayerState};
use crate::queue::{Cursor, Entry, Track};
use crate::stream::{Place, Source, Stream, Unfit};

/// Everything about the player at one moment. It never changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub playback: Playback,
    /// The amp does not answer. The rest is what we last knew.
    pub is_offline: bool,
    /// The track that plays, or that `Play` would continue.
    pub current: Option<CurrentTrack>,
    pub queue: Arc<Vec<Entry>>,
    /// The place of the current track in the queue. The track can play also
    /// when it is no longer there.
    pub queue_index: Option<usize>,
    /// Where `Play` starts if nothing plays. During a skip, this is already the
    /// new track.
    pub cursor: Cursor,
    /// Where the music goes on in some seconds, after a skip or a seek. Until
    /// then, `current` plays on.
    pub coming: Option<Place>,
    /// The position at the first of the seeks that lead to `coming`. `None`
    /// if `coming` is in another track than the one that plays.
    pub seek_from: Option<Duration>,
    pub next: NextTrack,
    pub volume: Option<u16>,
    /// The loudest that the amp can be.
    pub amp_max_volume: Option<u16>,
    /// The last problem. The next command removes it.
    pub error: Option<PlayerError>,
    /// How many containers and tracks are on their way into the queue.
    pub adding: usize,
    /// How often the user cleared or replaced the queue.
    pub clears: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Playback {
    /// Nothing from us is on the amp.
    Idle,
    /// The amp needs some seconds before the first sound.
    Starting,
    /// The media server is away. The music goes on when it is back.
    Waiting,
    Playing,
    Paused,
    Stopped,
    /// Another app uses the amp.
    OtherApp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentTrack {
    pub entry: Entry,
    /// Missing if the amp did not report one.
    pub position: Option<Position>,
    /// Missing if nobody knows it.
    pub duration: Option<Duration>,
}

/// A position in a track, and when the amp reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub reported: Duration,
    pub at: Instant,
    pub is_moving: bool,
}

impl Position {
    /// An estimate, for a progress bar that moves between two reports.
    pub fn estimate(&self, now: Instant) -> Duration {
        if self.is_moving {
            self.reported + now.saturating_duration_since(self.at)
        } else {
            self.reported
        }
    }
}

/// How the next track follows the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextTrack {
    /// There is no next track.
    Nothing,
    NoGap,
    Gap(GapReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GapReason {
    OtherFormat,
    /// One of the two files is not FLAC.
    NotFlac,
    /// The end of the stream was already sent.
    ChangedTooLate,
}

/// `start` is the moment at which the time of the state began.
pub(crate) fn snapshot(
    state: &PlayerState,
    start: Instant,
    adding: usize,
    clears: u64,
) -> Snapshot {
    Snapshot {
        playback: playback(state),
        is_offline: state.is_offline(),
        current: current_track(state, start),
        queue: Arc::clone(state.queue.entries()),
        queue_index: queue_index(state),
        cursor: state.queue.cursor(),
        coming: coming(state).map(|(place, _)| place.clone()),
        seek_from: match &state.phase {
            Phase::Following(following) => following.seek_from(),
            _ => None,
        },
        next: next_track(state),
        volume: state.volume,
        amp_max_volume: state.amp_max_volume,
        error: state.error.clone(),
        adding,
        clears,
    }
}

fn coming(state: &PlayerState) -> Option<(&Place, bool)> {
    match &state.phase {
        Phase::Following(following) => following.coming(),
        _ => None,
    }
}

fn queue_index(state: &PlayerState) -> Option<usize> {
    let heard = match &state.phase {
        // The cursor of the queue is already at the track that comes.
        Phase::Following(following) if following.coming().is_some() => following.place(),
        _ => None,
    };
    match heard {
        Some(place) => state.queue.index_of(place.entry.id),
        None => state.queue.current(),
    }
}

fn playback(state: &PlayerState) -> Playback {
    match &state.phase {
        Phase::Idle | Phase::Stopping(Halt::Idle) => Playback::Idle,
        Phase::Starting(starting) if starting.is_waiting() => Playback::Waiting,
        Phase::Starting(_) => Playback::Starting,
        Phase::Following(_) if state.is_playing() => Playback::Playing,
        Phase::Following(_) | Phase::Paused(_) | Phase::Stopping(Halt::Paused(_)) => {
            Playback::Paused
        }
        Phase::Stopped(_) | Phase::Stopping(Halt::Stopped) => Playback::Stopped,
        Phase::Detached if state.has_sound() => Playback::OtherApp,
        Phase::Detached => Playback::Stopped,
    }
}

fn current_track(state: &PlayerState, start: Instant) -> Option<CurrentTrack> {
    let fixed = |place: Place| {
        let position = Position {
            reported: place.position,
            at: start,
            is_moving: false,
        };
        (place.entry, Some(position), None)
    };
    let (entry, position, end) = match &state.phase {
        Phase::Starting(starting) => fixed(starting.stream.first_place()?),
        Phase::Paused(place) | Phase::Stopping(Halt::Paused(place)) => fixed(place.clone()),
        Phase::Following(following) => {
            let stream = &following.stream;
            // A direct track has its own length from the amp.
            let end = stream.end.filter(|_| stream.source == Source::Direct);
            match (following.place(), following.last.reported) {
                (Some(place), Some(progress)) => {
                    let position = Position {
                        reported: place.position,
                        at: start + progress.at,
                        is_moving: state.is_playing() && !following.is_paused,
                    };
                    (place.entry, Some(position), end)
                }
                _ => (stream.first_place()?.entry, None, end),
            }
        }
        Phase::Idle | Phase::Stopped(_) | Phase::Stopping(_) | Phase::Detached => {
            let entry = state.queue.get(state.queue.current()?)?;
            (entry.clone(), None, None)
        }
    };
    let duration = end.or(entry.track.resource.duration);
    Some(CurrentTrack {
        entry,
        position,
        duration,
    })
}

fn next_track(state: &PlayerState) -> NextTrack {
    let next = state.queue.next().and_then(|index| state.queue.get(index));
    let Some(next) = next else {
        return NextTrack::Nothing;
    };
    let (current, reason) = match &state.phase {
        Phase::Starting(starting) => {
            let stream = &starting.stream;
            (stream.first_place(), sent_reason(stream, 0, next))
        }
        Phase::Following(following) => {
            let stream = &following.stream;
            match following.coming() {
                // The feeder did not decide anything about it yet.
                Some((place, false)) => (Some(place.clone()), None),
                Some((place, true)) => {
                    let sent = sent_reason(stream, following.segment(), next);
                    (Some(place.clone()), sent)
                }
                None => {
                    let sent = sent_reason(stream, following.segment(), next);
                    (following.place().or(stream.first_place()), sent)
                }
            }
        }
        Phase::Paused(place) | Phase::Stopping(Halt::Paused(place)) => (Some(place.clone()), None),
        _ => (None, None),
    };
    match (current, reason) {
        (_, Some(next)) => next,
        (Some(place), None) => expected(&place.entry.track, &next.track),
        // No music, so there is nothing to follow.
        (None, None) => NextTrack::Nothing,
    }
}

/// What the stream already decided about the track after segment `playing`.
fn sent_reason(stream: &Stream, playing: usize, next: &Entry) -> Option<NextTrack> {
    if stream.source == Source::Direct {
        return Some(NextTrack::Gap(GapReason::NotFlac));
    }
    if stream.failure.is_some() {
        return Some(NextTrack::Nothing);
    }
    let too_late = NextTrack::Gap(GapReason::ChangedTooLate);
    if let Some(segment) = stream.segments().get(playing + 1) {
        let is_next = segment.entry.id == next.id;
        return Some(if is_next { NextTrack::NoGap } else { too_late });
    }
    stream.end?;
    let unfit = stream.unfit.filter(|(entry, _)| *entry == next.id);
    Some(match unfit {
        Some((_, Unfit::OtherFormat)) => NextTrack::Gap(GapReason::OtherFormat),
        Some((_, Unfit::NotFlac)) => NextTrack::Gap(GapReason::NotFlac),
        None if !next.track.is_flac() => NextTrack::Gap(GapReason::NotFlac),
        None => too_late,
    })
}

/// What the media server lets us expect. Only the files can prove it.
fn expected(current: &Track, next: &Track) -> NextTrack {
    if !current.is_flac() || !next.is_flac() {
        return NextTrack::Gap(GapReason::NotFlac);
    }
    let (a, b) = (current.resource.source_format, next.resource.source_format);
    let differ = |a: Option<u32>, b: Option<u32>| a.is_some() && b.is_some() && a != b;
    let has_other_format = differ(a.sample_frequency_hz, b.sample_frequency_hz)
        || differ(a.bits_per_sample, b.bits_per_sample);
    if has_other_format {
        NextTrack::Gap(GapReason::OtherFormat)
    } else {
        NextTrack::NoGap
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::tests::Sim;
    use crate::player::{AmpError, Command, Input, News, Poll, Reply};
    use crate::test_support::{flac, mp3, tracks};
    use dlna_ctl_upnp::av_transport::TransportState::{Playing, Stopped, Transitioning};
    use dlna_ctl_upnp::flac::FlacError;
    use dlna_ctl_upnp::flac_track::FlacTrackError;
    use dlna_ctl_upnp::stream_server::OpenError;

    fn of(sim: &Sim) -> Snapshot {
        snapshot(&sim.state, Instant::now(), 0, 0)
    }

    fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    /// A track whose server gives a sample rate and a bit depth.
    fn with_format(name: &str, rate: u32, bits: u32) -> Track {
        let mut track = flac(name);
        track.resource.source_format.sample_frequency_hz = Some(rate);
        track.resource.source_format.bits_per_sample = Some(bits);
        track
    }

    #[test]
    fn an_empty_player_shows_nothing() {
        let sim = Sim::new(vec![]);
        assert_eq!(snapshot(&sim.state, Instant::now(), 2, 0).adding, 2);
        let now = of(&sim);
        assert_eq!(now.playback, Playback::Idle);
        assert_eq!((now.current, now.queue_index), (None, None));
        assert_eq!(now.next, NextTrack::Nothing);
    }

    #[test]
    fn the_current_track_has_its_own_position() {
        let mut sim = Sim::joined(tracks(2));
        sim.append(200);
        sim.sent(400);
        sim.hears(Playing, 230);
        let start = Instant::now();
        let now = snapshot(&sim.state, start, 0, 0);
        assert_eq!(now.playback, Playback::Playing);
        assert_eq!(now.queue_index, Some(1));
        let current = now.current.unwrap();
        assert_eq!(current.entry.id, sim.entry(1).id);
        // The length comes from the media server, and not from the stream.
        assert_eq!(current.duration, sim.entry(1).track.resource.duration);
        let position = current.position.unwrap();
        assert_eq!(position.reported, seconds(30));
        assert_eq!(position.at, start + sim.now);
        assert_eq!(position.estimate(position.at + seconds(2)), seconds(32));
        // A clock that is behind does no harm.
        assert_eq!(position.estimate(start), seconds(30));
    }

    #[test]
    fn a_skip_shows_what_plays_and_what_comes() {
        let mut sim = Sim::joined(vec![flac("a"), flac("b"), flac("c"), mp3("d")]);
        sim.append(200);
        sim.hears(Playing, 30);
        sim.command(Command::Jump(sim.entry(2).id));
        let change = sim.ordered();
        for is_sent in [false, true] {
            if is_sent {
                sim.went_on(change.clone(), 35);
            }
            let now = of(&sim);
            assert_eq!(now.playback, Playback::Playing);
            assert_eq!(now.queue_index, Some(0));
            assert_eq!(now.current.unwrap().entry, sim.entry(0));
            assert_eq!(now.coming.unwrap().entry, sim.entry(2));
            // This is about the track after the one that comes.
            assert_eq!(now.next, NextTrack::Gap(GapReason::NotFlac));
        }
        sim.hears(Playing, 36);
        let now = of(&sim);
        assert_eq!((now.coming, now.queue_index), (None, Some(2)));
        assert_eq!(now.current.unwrap().entry, sim.entry(2));
    }

    #[test]
    fn several_seeks_have_one_start() {
        let mut sim = Sim::joined(vec![flac("a"), flac("b")]);
        sim.append(200);
        sim.hears(Playing, 30);
        let mut soon = |command, heard| {
            sim.hears(Playing, heard);
            sim.command(command);
            let now = of(&sim);
            (now.coming.map(|place| place.position), now.seek_from)
        };
        let half = seconds(30);
        let from = Some(seconds(30));
        let forward = Command::SeekForward(half);
        assert_eq!(soon(forward.clone(), 30), (Some(seconds(60)), from));
        // The old sound plays on between two key presses.
        assert_eq!(soon(forward.clone(), 32), (Some(seconds(90)), from));
        let back = Command::SeekBack(seconds(80));
        assert_eq!(soon(back, 33), (Some(seconds(10)), from));
        // Another track has no distance from this one.
        assert_eq!(soon(Command::Next, 34), (Some(seconds(0)), None));
        assert_eq!(soon(forward, 34), (Some(half), None));
    }

    #[test]
    fn a_pause_keeps_the_position() {
        let mut sim = Sim::joined(tracks(1));
        sim.hears(Playing, 30);
        sim.command(Command::Pause);
        assert_eq!(of(&sim).playback, Playback::Paused);
        sim.accept();
        let now = of(&sim);
        assert_eq!(now.playback, Playback::Paused);
        let position = now.current.unwrap().position.unwrap();
        assert_eq!(position.reported, seconds(30));
        assert_eq!(position.estimate(position.at + seconds(9)), seconds(30));
    }

    #[test]
    fn a_direct_track_has_the_length_that_the_amp_gives() {
        let mut sim = Sim::direct(vec![mp3("a")]);
        let duration = |sim: &Sim| of(sim).current.unwrap().duration;
        assert_eq!(duration(&sim), Some(seconds(200)));
        sim.wait_for_poll();
        sim.reply(Ok(Reply::Poll(Poll {
            state: Playing,
            track_uri: None,
            position: Some(seconds(9)),
            duration: Some(seconds(201)),
        })));
        assert_eq!(duration(&sim), Some(seconds(201)));
    }

    #[test]
    fn the_estimate_does_not_count_the_time_of_a_pause() {
        let mut sim = Sim::direct(vec![mp3("a")]);
        sim.hears(Playing, 30);
        sim.command(Command::Pause);
        sim.accept();
        assert_eq!(of(&sim).playback, Playback::Paused);
        let position = |sim: &Sim| {
            let start = Instant::now();
            let now = snapshot(&sim.state, start, 0, 0);
            let position = now.current.unwrap().position.unwrap();
            position.estimate(start + sim.now)
        };
        sim.now += seconds(60);
        assert_eq!(position(&sim), seconds(30));
        sim.command(Command::Play);
        sim.accept();
        assert_eq!(position(&sim), seconds(30));
        sim.now += seconds(2);
        assert_eq!(position(&sim), seconds(32));
    }

    #[test]
    fn nothing_is_left_after_a_clear() {
        let mut sim = Sim::joined(tracks(2));
        sim.command(Command::Clear);
        sim.accept();
        let now = of(&sim);
        assert_eq!((now.queue.len(), now.queue_index), (0, None));
        assert_eq!((now.playback, now.current), (Playback::Idle, None));
        assert_eq!(now.next, NextTrack::Nothing);
    }

    #[test]
    fn the_next_track_is_expected_from_what_the_server_says() {
        let cases = [
            (flac("a"), flac("b"), NextTrack::NoGap),
            (flac("a"), mp3("b"), NextTrack::Gap(GapReason::NotFlac)),
            (mp3("a"), flac("b"), NextTrack::Gap(GapReason::NotFlac)),
            // An unknown value is not another value.
            (flac("a"), with_format("b", 96_000, 24), NextTrack::NoGap),
            (
                with_format("a", 96_000, 24),
                with_format("b", 96_000, 24),
                NextTrack::NoGap,
            ),
            (
                with_format("a", 96_000, 24),
                with_format("b", 96_000, 16),
                NextTrack::Gap(GapReason::OtherFormat),
            ),
            (
                with_format("a", 96_000, 24),
                with_format("b", 44_100, 24),
                NextTrack::Gap(GapReason::OtherFormat),
            ),
        ];
        for (current, next, expected) in cases {
            let mut sim = Sim::new(vec![current, next]);
            assert_eq!(of(&sim).next, NextTrack::Nothing, "nothing plays");
            sim.command(Command::Play);
            assert_eq!(of(&sim).playback, Playback::Starting);
            assert_eq!(of(&sim).next, expected);
        }
    }

    #[test]
    fn the_file_decides_and_not_the_server() {
        let mut sim = Sim::joined(tracks(2));
        let next = sim.sent(200).unwrap();
        sim.news(News::DoesNotFit {
            entry: next.id,
            reason: Unfit::OtherFormat,
            end: seconds(200),
        });
        assert_eq!(of(&sim).next, NextTrack::Gap(GapReason::OtherFormat));
        // Another next track is also too late now.
        sim.command(Command::Remove(next.id));
        assert_eq!(of(&sim).next, NextTrack::Nothing);
        sim.command(Command::Add(vec![flac("late")]));
        assert_eq!(of(&sim).next, NextTrack::Gap(GapReason::ChangedTooLate));
    }

    #[test]
    fn a_direct_track_never_continues_without_a_gap() {
        // The server says FLAC, and the file is something else.
        let mut sim = Sim::new(tracks(2));
        sim.command(Command::Play);
        sim.news(News::Ready(sim.port()));
        sim.news(News::DoesNotFit {
            entry: sim.entry(0).id,
            reason: Unfit::NotFlac,
            end: Duration::ZERO,
        });
        assert_eq!(of(&sim).next, NextTrack::Gap(GapReason::NotFlac));
    }

    #[test]
    fn a_stream_that_ends_before_an_mp3_gives_the_reason() {
        let mut sim = Sim::joined(vec![flac("a"), mp3("b")]);
        assert_eq!(sim.sent(200), None);
        assert_eq!(of(&sim).next, NextTrack::Gap(GapReason::NotFlac));
    }

    #[test]
    fn nothing_follows_a_track_that_failed() {
        let mut sim = Sim::joined(tracks(2));
        sim.news(News::TrackFailed {
            entry: sim.entry(0),
            error: FlacTrackError::Flac(FlacError::NotFlac),
            end: seconds(90),
        });
        assert_eq!(of(&sim).next, NextTrack::Nothing);
    }

    #[test]
    fn a_change_after_the_track_was_sent_gives_a_gap() {
        let mut sim = Sim::joined(tracks(3));
        let second = sim.append(200);
        assert_eq!(of(&sim).next, NextTrack::NoGap);
        sim.command(Command::Remove(second));
        assert_eq!(of(&sim).next, NextTrack::Gap(GapReason::ChangedTooLate));
    }

    #[test]
    fn problems_and_other_apps_are_shown() {
        let mut sim = Sim::new(tracks(1));
        sim.send(Input::Problem(PlayerError::NothingToAdd));
        assert_eq!(of(&sim).error, Some(PlayerError::NothingToAdd));
        sim.command(Command::Play);
        assert_eq!(of(&sim).error, None);
        sim.news(News::PortFailed(OpenError::Io(
            std::io::ErrorKind::AddrInUse,
        )));
        let now = of(&sim);
        assert_eq!(now.playback, Playback::Stopped);
        assert!(matches!(now.error, Some(PlayerError::PortFailed(_))));

        let mut sim = Sim::joined(tracks(1));
        sim.wait_for_poll();
        sim.poll(Playing, Some("http://192.168.1.9/other"), Some(5));
        assert_eq!(of(&sim).playback, Playback::OtherApp);
        sim.wait_for_poll();
        sim.poll(Stopped, None, None);
        assert_eq!(of(&sim).playback, Playback::Stopped, "the app is gone");

        let mut sim = Sim::joined(tracks(1));
        sim.hears(Stopped, 0);
        assert_eq!(of(&sim).playback, Playback::Stopped);
        sim.hears(Transitioning, 0);
        sim.wait_for_poll();
        sim.reply(Err(AmpError::NoReply));
        assert!(of(&sim).is_offline);
    }
}
