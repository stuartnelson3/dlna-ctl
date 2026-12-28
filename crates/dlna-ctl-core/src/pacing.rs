//! How far ahead of the sound to send a stream.
//!
//! All audio that the amp has plays before a change to the queue, and before a
//! skip. So the amp gets only what it needs to go on without a break. The SA2
//! seems to count compressed bytes and not seconds: a quiet passage needs more
//! seconds than a loud one. See "How little audio the amp needs" in
//! `docs/SA2.md`.

use std::collections::VecDeque;
use std::time::Duration;

/// The amp always gets this much. The SA2 played 16-bit/44.1 kHz with 2.8 s.
const LEAST_AHEAD: Duration = Duration::from_secs(4);
/// And at least this many bytes for each hertz of the sample rate. The SA2 ran
/// dry with 5.9 at 44.1 kHz, and with 5.5 at 192 kHz.
const LEAST_BYTES_PER_HERTZ: usize = 8;
/// The amp never gets more than this, also if it is silence.
pub const MOST_AHEAD: Duration = Duration::from_secs(15);
/// A start needs more. The SA2 begins with the position 1 s, and once ran dry
/// after a start with 4 s.
const START_AHEAD: Duration = Duration::from_secs(6);
/// If the amp does not play after this time, it can be waiting for more audio.
const START_PATIENCE: Duration = Duration::from_secs(10);

/// How far the estimate can be ahead of a report. The amp cuts off the part of
/// a second, and the rest is for a slow reply.
const ROUNDING: Duration = Duration::from_millis(1500);

/// Where the sound of a stream is at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// The position in the stream.
    pub position: Duration,
    /// The moment, on the clock of the player.
    pub at: Duration,
}

impl Progress {
    /// An estimate. Use it only to send audio. It must not move the queue, and
    /// nobody should see it.
    ///
    /// It also moves while the amp fills its buffer, because the SA2 then
    /// waits for new audio.
    pub fn estimate(&self, now: Duration) -> Duration {
        self.position.saturating_add(now.saturating_sub(self.at))
    }

    /// The better base for estimates: this one, or a new report.
    ///
    /// The SA2 gives whole seconds, so each report is up to a second late.
    /// Sound moves at the speed of time. So a report that is only a little
    /// behind the estimate says nothing new.
    pub fn corrected(self, report: Self) -> Self {
        let expected = self.estimate(report.at);
        let is_confirmed =
            report.position <= expected && expected.saturating_sub(report.position) <= ROUNDING;
        if is_confirmed { self } else { report }
    }
}

/// What the player knows about the needs of the amp.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pace {
    /// Missing until the amp plays.
    pub sound: Option<Progress>,
    /// The amp ran out of audio in the middle of a stream before.
    pub has_run_dry: bool,
}

/// The audio that was sent and is not yet played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ahead {
    pub time: Duration,
    pub bytes: usize,
}

/// What was sent, frame by frame.
#[derive(Debug, Default)]
pub struct Sent {
    length: Duration,
    /// Where each frame ends in the stream, and its size. Without the frames
    /// that already played.
    frames: VecDeque<(Duration, usize)>,
    bytes: usize,
}

impl Sent {
    /// Adds a frame that ends at `end` in the stream.
    pub fn add(&mut self, end: Duration, bytes: usize) {
        self.length = end;
        self.bytes += bytes;
        self.frames.push_back((end, bytes));
    }

    /// What the amp still has when the sound is at `sound`.
    pub fn ahead(&mut self, sound: Duration) -> Ahead {
        while let Some((end, bytes)) = self.frames.front()
            && *end <= sound
        {
            self.bytes -= bytes;
            self.frames.pop_front();
        }
        Ahead {
            time: self.length.saturating_sub(sound),
            bytes: self.bytes,
        }
    }
}

/// Whether the amp needs more audio now. `since_open` is the age of the stream.
pub fn needs_more(ahead: Ahead, sample_rate: u32, pace: Pace, since_open: Duration) -> bool {
    let is_slow_start = pace.sound.is_none() && since_open >= START_PATIENCE;
    let least = if pace.has_run_dry || is_slow_start {
        MOST_AHEAD
    } else if pace.sound.is_none() {
        START_AHEAD
    } else {
        LEAST_AHEAD
    };
    let least_bytes = LEAST_BYTES_PER_HERTZ.saturating_mul(sample_rate as usize);
    ahead.time < MOST_AHEAD && (ahead.time < least || ahead.bytes < least_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    const fn milliseconds(milliseconds: u64) -> Duration {
        Duration::from_millis(milliseconds)
    }

    const PLAYING: Pace = Pace {
        sound: Some(Progress {
            position: seconds(60),
            at: seconds(100),
        }),
        has_run_dry: false,
    };
    const STARTING: Pace = Pace {
        sound: None,
        has_run_dry: false,
    };
    const CD: u32 = 44_100;

    /// How much an amp gets that never plays any of it, in music with this
    /// many bytes for each second.
    fn reserve(bytes: usize, sample_rate: u32, pace: Pace, since_open: Duration) -> Duration {
        let mut sent = Sent::default();
        let mut end = Duration::ZERO;
        while needs_more(sent.ahead(Duration::ZERO), sample_rate, pace, since_open) {
            end += milliseconds(100);
            sent.add(end, bytes / 10);
        }
        end
    }

    #[test]
    fn loud_music_needs_only_some_seconds() {
        assert_eq!(reserve(100_000, CD, PLAYING, seconds(60)), LEAST_AHEAD);
        // More than what the SA2 ran dry with: 1.05 MB.
        let high = reserve(327_000, 192_000, PLAYING, seconds(60));
        assert_eq!(high, milliseconds(4700));
    }

    #[test]
    fn quiet_music_needs_more_seconds_and_silence_the_most() {
        let quiet = reserve(40_000, CD, PLAYING, seconds(60));
        assert_eq!(quiet, milliseconds(8900));
        assert_eq!(reserve(200, CD, PLAYING, seconds(60)), MOST_AHEAD);
    }

    #[test]
    fn a_start_gets_more_and_a_slow_one_the_most() {
        assert_eq!(reserve(100_000, CD, STARTING, seconds(0)), START_AHEAD);
        assert_eq!(reserve(100_000, CD, STARTING, seconds(9)), START_AHEAD);
        assert_eq!(reserve(100_000, CD, STARTING, seconds(10)), MOST_AHEAD);
        // An amp that never starts gets no more than that.
        assert_eq!(reserve(100_000, CD, STARTING, seconds(999)), MOST_AHEAD);
    }

    #[test]
    fn an_amp_that_ran_dry_gets_the_most() {
        let pace = Pace {
            has_run_dry: true,
            ..PLAYING
        };
        assert_eq!(reserve(100_000, CD, pace, seconds(60)), MOST_AHEAD);
    }

    #[test]
    fn a_frame_counts_until_it_played() {
        let mut sent = Sent::default();
        for (end, bytes) in [(1, 100), (2, 20), (3, 3)] {
            sent.add(seconds(end), bytes);
        }
        for (sound, time, bytes) in [(0, 3000, 123), (1500, 1500, 23), (2000, 1000, 3)] {
            let time = milliseconds(time);
            assert_eq!(sent.ahead(milliseconds(sound)), Ahead { time, bytes });
        }
        // The estimate can be past the end.
        let nothing = Ahead {
            time: Duration::ZERO,
            bytes: 0,
        };
        assert_eq!(sent.ahead(seconds(9)), nothing);
        assert_eq!(sent.ahead(Duration::MAX), nothing);
    }

    #[test]
    fn whole_seconds_do_not_move_the_estimate_back() {
        let report = |position, at| Progress {
            position: seconds(position),
            at: milliseconds(at),
        };
        let base = report(2, 10_050);
        // The sound is at 2.9 s, and the amp says 2 s.
        assert_eq!(base.corrected(report(2, 10_950)), base);
        assert_eq!(base.corrected(report(3, 11_100)), base);
        // This one came closer to a full second.
        let better = report(4, 12_010);
        assert_eq!(base.corrected(better), better);
        // The sound stood still, or someone moved it.
        let late = report(3, 13_000);
        assert_eq!(base.corrected(late), late);
    }

    #[test]
    fn a_strange_time_does_no_harm() {
        let base = Progress {
            position: Duration::MAX,
            at: seconds(100),
        };
        assert_eq!(base.estimate(seconds(0)), Duration::MAX);
        assert_eq!(base.estimate(seconds(200)), Duration::MAX);
    }
}
