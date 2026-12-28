//! The queue in a form that a frontend can keep until the next start. The
//! frontend decides where. This part has no I/O.

use std::time::Duration;

use dlna_ctl_upnp::didl::ObjectId;

use crate::queue::{Cursor, Track};
use crate::snapshot::Snapshot;

/// Which media server a queue belongs to. The IDs of one server mean nothing
/// on another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerIdentity {
    /// The address of its description. It is only for the comparison.
    pub location: String,
    /// The name that UPnP calls `UDN`, if the server gives one.
    pub udn: Option<String>,
}

impl ServerIdentity {
    /// The `UDN` stays when the address changes. But some servers make a new
    /// one at each start, and then the address must do.
    pub fn is_same(&self, other: &Self) -> bool {
        let has_same_udn = self.udn.is_some() && self.udn == other.udn;
        has_same_udn || self.location == other.location
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedQueue {
    pub server: ServerIdentity,
    pub tracks: Vec<SavedTrack>,
    /// Points into `tracks`, by the rules of [`Cursor`].
    pub cursor: Cursor,
    /// The position in the current track.
    pub position: Duration,
}

/// Enough to ask the server for the track, and to see that it is the same one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedTrack {
    pub id: ObjectId,
    pub title: String,
    pub duration: Option<Duration>,
}

/// What came back from a [`SavedQueue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Restored {
    pub tracks: usize,
    /// How many tracks are no longer on the server.
    pub missing: usize,
}

/// Why nothing came back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreError {
    /// The queue belongs to another media server.
    OtherServer,
    /// There is already something in the queue.
    NotEmpty,
    /// The server does not answer, or has none of the tracks. It can be busy
    /// with its first scan, so a later try can work.
    NotReady,
}

impl SavedQueue {
    pub fn new(server: ServerIdentity, now: &Snapshot) -> Self {
        Self {
            server,
            tracks: now
                .queue
                .iter()
                .map(|entry| SavedTrack::new(&entry.track))
                .collect(),
            cursor: now.cursor,
            position: position(now),
        }
    }

    /// The tracks that the server still has, and the place among them. `found`
    /// has one value for each saved track.
    pub(crate) fn remaining(&self, found: Vec<Option<Track>>) -> SavedPlace {
        let (index, is_current) = match self.cursor {
            Cursor::At(index) => (index, true),
            Cursor::Before(index) => (index, false),
        };
        let is_there = matches!(found.get(index), Some(Some(_)));
        let before = found.iter().take(index).flatten().count();
        let is_current = is_current && is_there;
        SavedPlace {
            tracks: found.into_iter().flatten().collect(),
            cursor: if is_current {
                Cursor::At(before)
            } else {
                Cursor::Before(before)
            },
            position: if is_current {
                self.position
            } else {
                Duration::ZERO
            },
        }
    }
}

/// The place where the music goes on. After a skip or a seek, this is the
/// target, although the old track still plays.
pub fn position(now: &Snapshot) -> Duration {
    let current = now.current.as_ref();
    match &now.coming {
        Some(place) => place.position,
        None => current
            .and_then(|current| current.position)
            .map_or(Duration::ZERO, |position| position.reported),
    }
}

/// Real tracks for the queue, and where to go on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedPlace {
    pub tracks: Vec<Track>,
    pub cursor: Cursor,
    pub position: Duration,
}

impl SavedTrack {
    fn new(track: &Track) -> Self {
        Self {
            id: track.item.id.clone(),
            title: track.item.title.as_str().to_string(),
            duration: track.resource.duration,
        }
    }

    /// Whether the server still means this track with the ID. Some servers
    /// give an old ID to another file. A better tag changes only the title,
    /// and a better file changes only the length.
    pub(crate) fn is(&self, track: &Track) -> bool {
        let has_same_length = self.duration.is_some() && self.duration == track.resource.duration;
        self.id == track.item.id && (self.title == track.item.title.as_str() || has_same_length)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{flac, tracks};

    fn server(location: &str, udn: Option<&str>) -> ServerIdentity {
        ServerIdentity {
            location: location.to_string(),
            udn: udn.map(str::to_string),
        }
    }

    #[test]
    fn a_server_has_the_same_name_or_the_same_address() {
        let saved = server("a", Some("1"));
        for (other, expected) in [
            (server("a", Some("1")), true),
            // It has a new address.
            (server("b", Some("1")), true),
            // It makes a new name at each start.
            (server("a", Some("2")), true),
            (server("a", None), true),
            (server("b", Some("2")), false),
            (server("b", None), false),
        ] {
            assert_eq!(saved.is_same(&other), expected, "{other:?}");
        }
        assert!(!server("a", None).is_same(&server("b", None)));
    }

    #[test]
    fn a_track_can_get_a_better_tag_or_a_better_file() {
        let saved = SavedTrack::new(&flac("a"));
        let with = |title: &str, seconds| {
            let mut track = flac(title);
            track.item.id = ObjectId::new("a");
            track.resource.duration = Some(Duration::from_secs(seconds));
            track
        };
        assert!(saved.is(&with("a", 200)));
        assert!(saved.is(&with("A", 200)));
        assert!(saved.is(&with("a", 201)));
        assert!(!saved.is(&with("b", 201)), "the ID names another file");
        assert!(!saved.is(&flac("b")));
        // Nobody knows the length, so the title must be the same.
        let no_length = SavedTrack {
            duration: None,
            ..saved
        };
        let mut other = with("b", 1);
        other.resource.duration = None;
        assert!(!no_length.is(&other));
    }

    #[test]
    fn a_track_that_is_gone_moves_the_cursor() {
        let position = Duration::from_secs(50);
        for (cursor, gone, expected, left) in [
            (Cursor::At(1), None, Cursor::At(1), position),
            (Cursor::At(1), Some(0), Cursor::At(0), position),
            (Cursor::At(1), Some(2), Cursor::At(1), position),
            // The one after it is next, from its start.
            (Cursor::At(1), Some(1), Cursor::Before(1), Duration::ZERO),
            (
                Cursor::Before(3),
                Some(0),
                Cursor::Before(2),
                Duration::ZERO,
            ),
        ] {
            let mut found: Vec<_> = tracks(3).into_iter().map(Some).collect();
            let saved = SavedQueue {
                server: server("a", None),
                tracks: tracks(3).iter().map(SavedTrack::new).collect(),
                cursor,
                position,
            };
            if let Some(gone) = gone {
                found[gone] = None;
            }
            let place = saved.remaining(found);
            assert_eq!(
                (place.cursor, place.position),
                (expected, left),
                "{cursor:?} {gone:?}"
            );
        }
    }
}
