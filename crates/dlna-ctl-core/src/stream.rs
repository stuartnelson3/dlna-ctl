//! What the amp got from us: one or more tracks in a row.
//!
//! The amp reports one position for the whole stream. The segments turn it
//! into a track and a position in that track.

use std::time::Duration;

use dlna_ctl_upnp::address::HttpUrl;
use dlna_ctl_upnp::av_transport::TransportState;
use dlna_ctl_upnp::flac_track::FlacTrackError;

use crate::pacing::Progress;
use crate::queue::{Entry, EntryId};

/// How close to the end the last position must be, for the end of the stream
/// to be the reason why the amp does not play. The SA2 leaves `PLAYING` up to
/// 3.6 s before the end. The rest is for whole seconds and for a slow poll.
const NEAR_END: Duration = Duration::from_secs(7);

/// The SA2 leaves `PLAYING` before the last sound. This is the extra time that
/// the last sound gets.
const END_MARGIN: Duration = Duration::from_secs(1);

/// Why a track cannot follow in a joined stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unfit {
    OtherFormat,
    /// The server said that it is FLAC, but it is not.
    NotFlac,
}

/// One track in a stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub entry: Entry,
    /// Where the track begins in the stream.
    pub start: Duration,
    /// Where the segment begins in the track.
    pub offset: Duration,
}

/// A track and a position in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub entry: Entry,
    pub position: Duration,
}

/// Who gives the audio to the amp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// This program, as one FLAC stream. More tracks can follow.
    Joined,
    /// The media server. The amp gets the file by itself.
    Direct,
}

/// What ended a stream too early.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The first audio that is not in the stream.
    pub place: Place,
    pub error: FlacTrackError,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    pub source: Source,
    /// Missing until the port of a joined stream is open.
    pub url: Option<HttpUrl>,
    /// Never empty, and in the order of `start`.
    segments: Vec<Segment>,
    /// The length of everything that the amp gets. For a joined stream, it is
    /// missing until the last track is sent. For a direct one, until the amp
    /// or the media server gives the length.
    pub end: Option<Duration>,
    /// The end came too early, because a track could not be read.
    pub failure: Option<Failure>,
    /// The track that could not follow, and why.
    pub unfit: Option<(EntryId, Unfit)>,
}

impl Stream {
    pub fn new(source: Source, entry: Entry, offset: Duration) -> Self {
        let resource = &entry.track.resource;
        let (url, end) = match source {
            Source::Joined => (None, None),
            Source::Direct => (Some(resource.url.clone()), resource.duration),
        };
        Self {
            source,
            url,
            segments: vec![Segment {
                entry,
                start: Duration::ZERO,
                offset,
            }],
            end,
            failure: None,
            unfit: None,
        }
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// The place in the queue where the stream started.
    pub fn first_place(&self) -> Option<Place> {
        self.segments.first().map(|segment| Place {
            entry: segment.entry.clone(),
            position: segment.offset,
        })
    }

    /// Notes where a track really begins. The first one is already known, but
    /// it can begin a little after the place that was asked for.
    pub fn track_started(&mut self, segment: Segment) {
        match self.segments.last_mut() {
            Some(last) if last.entry.id == segment.entry.id => *last = segment,
            _ => self.segments.push(segment),
        }
    }

    /// The stream goes on with this segment, also if it is the same track
    /// again. Gives its number.
    pub fn went_on(&mut self, segment: Segment) -> usize {
        self.segments.push(segment);
        self.segments.len() - 1
    }

    /// The stream ends at `end`, because it got no more of this track.
    pub fn fail(&mut self, entry: Entry, error: FlacTrackError, end: Duration) {
        let position = match self.segments.last() {
            Some(last) if last.entry.id == entry.id => last.offset + end.saturating_sub(last.start),
            // The track never began.
            _ => Duration::ZERO,
        };
        self.end = Some(end);
        self.failure = Some(Failure {
            place: Place { entry, position },
            error,
        });
    }

    /// The number of the segment that plays at `position`.
    pub fn segment_at(&self, position: Duration) -> usize {
        // The first one starts at zero, so there always is one.
        self.segments
            .iter()
            .rposition(|segment| segment.start <= position)
            .unwrap_or(0)
    }

    /// The track that plays at `position`, and the position in it.
    pub fn place_at(&self, position: Duration) -> Option<Place> {
        let segment = self.segments.get(self.segment_at(position))?;
        Some(Place {
            entry: segment.entry.clone(),
            position: segment.offset + position.saturating_sub(segment.start),
        })
    }

    /// Whether the last position was so late that the amp probably reached the
    /// end. If the amp gives no position, only the time can tell.
    pub fn is_near_end(&self, last: &LastPosition, now: Duration) -> bool {
        let Some(end) = self.end else {
            return false;
        };
        match last.reported {
            Some(progress) => end.saturating_sub(progress.position) <= NEAR_END,
            None => now.saturating_sub(last.playing_since) + NEAR_END >= end,
        }
    }

    /// Whether the music is over, so that the next track can start.
    pub fn is_over(&self, last: &LastPosition, state: TransportState, now: Duration) -> bool {
        let can_be_over = match self.source {
            // A long stream never gives `STOPPED` on the SA2.
            Source::Joined => state != TransportState::Playing,
            Source::Direct => {
                matches!(state, TransportState::Stopped | TransportState::NoMedia)
            }
        };
        let Some(end) = self.end else {
            return false;
        };
        let progress = last.progress();
        let rest = end.saturating_sub(progress.position);
        let had_time = now.saturating_sub(progress.at) >= rest + END_MARGIN;
        can_be_over && self.is_near_end(last, now) && had_time
    }
}

/// How far the amp is, as far as anyone knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastPosition {
    /// The last real value, on the time line of the stream. Never an estimate.
    pub reported: Option<Progress>,
    /// When the first `PLAYING` arrived.
    pub playing_since: Duration,
}

impl LastPosition {
    /// The base for estimates. An amp that gives no position started at zero.
    pub fn progress(&self) -> Progress {
        self.reported.unwrap_or(Progress {
            position: Duration::ZERO,
            at: self.playing_since,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Queue;
    use crate::test_support::{mp3, tracks};
    use dlna_ctl_upnp::track_reader::TrackError;

    const fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn entries() -> Vec<Entry> {
        let mut queue = Queue::default();
        queue.add(tracks(3));
        queue.entries().to_vec()
    }

    /// Track 0 from 0:50, track 1 at 0:10 of the stream, track 2 at 0:40.
    fn stream() -> Stream {
        let entries = entries();
        let mut stream = Stream::new(Source::Joined, entries[0].clone(), seconds(50));
        for (entry, start) in entries.into_iter().zip([0, 10, 40]).skip(1) {
            stream.track_started(Segment {
                entry,
                start: seconds(start),
                offset: Duration::ZERO,
            });
        }
        stream
    }

    fn at(position: u64, at: u64) -> LastPosition {
        LastPosition {
            reported: Some(Progress {
                position: seconds(position),
                at: seconds(at),
            }),
            playing_since: Duration::ZERO,
        }
    }

    const NO_POSITION: LastPosition = LastPosition {
        reported: None,
        playing_since: seconds(100),
    };

    #[test]
    fn a_position_has_a_track() {
        let stream = stream();
        for (position, track, in_track) in [
            (0, 0, 50),
            (9, 0, 59),
            (10, 1, 0),
            (39, 1, 29),
            (40, 2, 0),
            (900, 2, 860),
        ] {
            let place = stream.place_at(seconds(position)).unwrap();
            assert_eq!(place.entry, entries()[track], "{position}");
            assert_eq!(place.position, seconds(in_track), "{position}");
        }
    }

    #[test]
    fn a_failure_has_the_place_of_the_missing_audio() {
        let error = FlacTrackError::File(TrackError::Status(503));
        for (track, end, position) in [(2, 65, 25), (1, 40, 0)] {
            let mut stream = stream();
            let entry = entries()[track].clone();
            stream.fail(entry.clone(), error.clone(), seconds(end));
            let position = seconds(position);
            assert_eq!(stream.failure.unwrap().place, Place { entry, position });
        }
        // The first track began in the middle.
        let entry = entries()[0].clone();
        let mut stream = Stream::new(Source::Joined, entry.clone(), seconds(50));
        stream.fail(entry, error, Duration::ZERO);
        assert_eq!(stream.failure.unwrap().place.position, seconds(50));
    }

    #[test]
    fn a_track_can_begin_a_little_later_than_asked_for() {
        let mut stream = Stream::new(Source::Joined, entries()[0].clone(), seconds(50));
        let real = Segment {
            offset: Duration::from_millis(50_080),
            ..stream.segments()[0].clone()
        };
        stream.track_started(real.clone());
        assert_eq!(stream.segments(), [real]);
    }

    #[test]
    fn an_empty_track_never_plays() {
        let entries = entries();
        let mut stream = Stream::new(Source::Joined, entries[0].clone(), seconds(0));
        stream.track_started(Segment {
            entry: entries[1].clone(),
            start: Duration::ZERO,
            offset: Duration::ZERO,
        });
        assert_eq!(stream.place_at(seconds(0)).unwrap().entry, entries[1]);
    }

    #[test]
    fn a_stream_is_over_when_the_rest_had_time_to_play() {
        use TransportState::{Paused, Playing, Stopped, Transitioning};
        let mut stream = stream();
        assert!(!stream.is_over(&at(59, 100), Stopped, seconds(500)));
        stream.end = Some(seconds(60));
        for (last, state, now, expected) in [
            (at(59, 100), Transitioning, 101, false),
            (at(59, 100), Transitioning, 102, true),
            (at(59, 100), Paused, 102, true),
            (at(59, 100), Stopped, 102, true),
            (at(59, 100), Playing, 200, false),
            // Someone stopped it before the end.
            (at(52, 100), Stopped, 200, false),
            (at(53, 100), Stopped, 107, false),
            (at(53, 100), Stopped, 108, true),
            // The amp played past the length that we know.
            (at(61, 100), Stopped, 101, true),
        ] {
            let is_over = stream.is_over(&last, state, seconds(now));
            assert_eq!(is_over, expected, "{last:?} {state:?} {now}");
        }
    }

    #[test]
    fn without_a_position_the_time_tells() {
        let mut stream = stream();
        stream.end = Some(seconds(60));
        let stopped = TransportState::Stopped;
        assert!(!stream.is_near_end(&NO_POSITION, seconds(130)));
        assert!(!stream.is_over(&NO_POSITION, stopped, seconds(160)));
        assert!(stream.is_over(&NO_POSITION, stopped, seconds(161)));
    }

    #[test]
    fn a_pause_is_not_the_end_of_a_direct_track() {
        let mut queue = Queue::default();
        queue.add(vec![mp3("a")]);
        let entry = queue.get(0).unwrap().clone();
        let stream = Stream::new(Source::Direct, entry, Duration::ZERO);
        assert_eq!(stream.end, Some(seconds(200)));
        assert!(!stream.is_over(&at(199, 0), TransportState::Paused, seconds(900)));
        assert!(!stream.is_over(&at(199, 0), TransportState::Transitioning, seconds(900)));
        assert!(stream.is_over(&at(199, 0), TransportState::Stopped, seconds(900)));
    }
}
