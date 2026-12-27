//! How far ahead of the sound to send a stream.
//!
//! An amp takes audio as fast as it can, and all of that plays before a change
//! to the queue. So the player sends only what the amp needs soon.

use std::time::Duration;

/// How much audio the amp gets before it needs it.
pub const SEND_AHEAD: Duration = Duration::from_secs(15);

/// What the amp last said about the stream that it plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// The position in the stream.
    pub position: Duration,
    /// When the amp said it, on the same clock as `now` in [`send_limit`].
    pub at: Duration,
    /// False on pause, and while the amp fills its buffer.
    pub is_playing: bool,
}

/// Up to which position in the stream to send now. `progress` is missing until
/// the amp gives its first position.
///
/// This estimates the position between two reports. Use it only here. It must
/// not move the queue, and nobody should see it.
pub fn send_limit(progress: Option<Progress>, now: Duration) -> Duration {
    let position = match progress {
        None => Duration::ZERO,
        Some(progress) if progress.is_playing => {
            let since = now.saturating_sub(progress.at);
            progress.position.saturating_add(since)
        }
        Some(progress) => progress.position,
    };
    position.saturating_add(SEND_AHEAD)
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    const PLAYING: Progress = Progress {
        position: seconds(60),
        at: seconds(100),
        is_playing: true,
    };

    #[test]
    fn the_start_of_a_stream_does_not_wait_for_the_amp() {
        assert_eq!(send_limit(None, seconds(0)), SEND_AHEAD);
        // An amp that never starts gets no more than that.
        assert_eq!(send_limit(None, seconds(1000)), SEND_AHEAD);
    }

    #[test]
    fn the_limit_moves_with_the_sound() {
        assert_eq!(send_limit(Some(PLAYING), seconds(100)), seconds(75));
        assert_eq!(send_limit(Some(PLAYING), seconds(104)), seconds(79));
    }

    #[test]
    fn the_limit_does_not_move_on_pause() {
        let paused = Progress {
            is_playing: false,
            ..PLAYING
        };
        for now in [100, 104, 100_000] {
            assert_eq!(send_limit(Some(paused), seconds(now)), seconds(75));
        }
    }

    #[test]
    fn a_strange_time_does_no_harm() {
        assert_eq!(send_limit(Some(PLAYING), seconds(0)), seconds(75));
        let far = Progress {
            position: Duration::MAX,
            ..PLAYING
        };
        assert_eq!(send_limit(Some(far), seconds(200)), Duration::MAX);
    }
}
