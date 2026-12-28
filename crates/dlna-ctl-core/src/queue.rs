//! The list of tracks to play, and the place in it.

use std::sync::Arc;

use dlna_ctl_upnp::didl::{Item, Resource, Unplayable};
use dlna_ctl_upnp::source_format::FileType;

/// The most entries that a queue has. A hostile server could otherwise fill
/// the memory.
pub const MAX_ENTRIES: usize = 10_000;

/// A track with a file that the amp can play.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub item: Item,
    pub resource: Resource,
}

impl Track {
    pub fn new(item: Item) -> Result<Self, Unplayable> {
        let resource = item.resource.clone()?;
        Ok(Self { item, resource })
    }

    /// Whether the server says that this is a FLAC file. Only the file itself
    /// can prove it.
    pub fn is_flac(&self) -> bool {
        self.resource.source_format.file_type == Some(FileType::Flac)
    }
}

/// Names one entry, also after the queue changed. The same track can be in the
/// queue twice, with two of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntryId(u64);

impl EntryId {
    /// For a frontend that needs a name for the entry in another program.
    pub fn number(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: EntryId,
    pub track: Arc<Track>,
}

/// The place of the current track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cursor {
    /// This entry is the current track.
    At(usize),
    /// The current track is not in the queue. This entry comes next. It can be
    /// one past the end.
    Before(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queue {
    /// Shared with each snapshot. A change copies the list if a frontend still
    /// has the old one.
    entries: Arc<Vec<Entry>>,
    cursor: Cursor,
    next_id: u64,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            entries: Arc::default(),
            cursor: Cursor::Before(0),
            next_id: 0,
        }
    }
}

impl Queue {
    pub fn entries(&self) -> &Arc<Vec<Entry>> {
        &self.entries
    }

    pub fn cursor(&self) -> Cursor {
        self.cursor
    }

    pub fn get(&self, index: usize) -> Option<&Entry> {
        self.entries.get(index)
    }

    pub fn index_of(&self, id: EntryId) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }

    /// The index of the current track, if it is in the queue.
    pub fn current(&self) -> Option<usize> {
        match self.cursor {
            Cursor::At(index) => Some(index),
            Cursor::Before(_) => None,
        }
    }

    /// The index of the track after the current one.
    pub fn next(&self) -> Option<usize> {
        let index = match self.cursor {
            Cursor::At(index) => index + 1,
            Cursor::Before(index) => index,
        };
        (index < self.entries.len()).then_some(index)
    }

    /// The index of the track before the current one. The first track has
    /// itself.
    pub fn previous(&self) -> Option<usize> {
        match self.cursor {
            Cursor::At(index) => Some(index.saturating_sub(1)),
            Cursor::Before(index) => index.checked_sub(1),
        }
    }

    /// Where to start if nothing plays: at the current track, or at the first
    /// one that did not play yet. After the end, at the first one.
    pub fn resume(&self) -> Option<usize> {
        let first = (!self.entries.is_empty()).then_some(0);
        self.current().or_else(|| self.next()).or(first)
    }

    /// Makes this entry the current one. Without such an entry, it does
    /// nothing.
    pub fn go_to(&mut self, index: usize) {
        if index < self.entries.len() {
            self.cursor = Cursor::At(index);
        }
    }

    /// Says that every track played.
    pub fn finish(&mut self) {
        self.cursor = Cursor::Before(self.entries.len());
    }

    /// Fills an empty queue. The cursor stays inside the list.
    pub fn restore(&mut self, tracks: Vec<Track>, cursor: Cursor) {
        if !self.entries.is_empty() {
            return;
        }
        self.insert(0, tracks);
        let length = self.entries.len();
        self.cursor = match cursor {
            Cursor::At(index) if index < length => cursor,
            Cursor::At(index) | Cursor::Before(index) => Cursor::Before(index.min(length)),
        };
    }

    /// Adds to the end. False if the queue had no room for all of them.
    pub fn add(&mut self, tracks: Vec<Track>) -> bool {
        self.insert(self.entries.len(), tracks)
    }

    /// Adds directly after the current track. False if the queue had no room
    /// for all of them.
    pub fn add_next(&mut self, tracks: Vec<Track>) -> bool {
        let index = match self.cursor {
            Cursor::At(index) => index + 1,
            Cursor::Before(index) => index,
        };
        self.insert(index, tracks)
    }

    /// `index` must be after the current track, so that the cursor stays right.
    fn insert(&mut self, index: usize, tracks: Vec<Track>) -> bool {
        let room = MAX_ENTRIES.saturating_sub(self.entries.len());
        let fits = tracks.len() <= room;
        let entries = tracks.into_iter().take(room).map(|track| {
            let id = EntryId(self.next_id);
            self.next_id += 1;
            Entry {
                id,
                track: Arc::new(track),
            }
        });
        Arc::make_mut(&mut self.entries).splice(index..index, entries);
        fits
    }

    /// The track that followed a removed current track still plays next.
    pub fn remove(&mut self, id: EntryId) {
        let Some(removed) = self.index_of(id) else {
            return;
        };
        Arc::make_mut(&mut self.entries).remove(removed);
        self.cursor = match self.cursor {
            Cursor::At(index) if index == removed => Cursor::Before(index),
            Cursor::At(index) if index > removed => Cursor::At(index - 1),
            Cursor::Before(index) if index > removed => Cursor::Before(index - 1),
            cursor => cursor,
        };
    }

    /// Changes places with the entry above. The first one stays.
    pub fn move_up(&mut self, id: EntryId) {
        if let Some(index) = self.index_of(id).filter(|index| *index > 0) {
            self.swap_with_next(index - 1);
        }
    }

    /// Changes places with the entry below. The last one stays.
    pub fn move_down(&mut self, id: EntryId) {
        let last = self.entries.len().saturating_sub(1);
        if let Some(index) = self.index_of(id).filter(|index| *index < last) {
            self.swap_with_next(index);
        }
    }

    /// The current track stays the current one. If it is not in the queue, the
    /// next track is the one that gets into that place.
    fn swap_with_next(&mut self, index: usize) {
        Arc::make_mut(&mut self.entries).swap(index, index + 1);
        self.cursor = match self.cursor {
            Cursor::At(current) if current == index => Cursor::At(index + 1),
            Cursor::At(current) if current == index + 1 => Cursor::At(index),
            cursor => cursor,
        };
    }

    pub fn clear(&mut self) {
        self.entries = Arc::default();
        self.cursor = Cursor::Before(0);
    }

    /// Whether the cursor points into the list.
    #[cfg(any(test, fuzzing))]
    pub(crate) fn is_valid(&self) -> bool {
        match self.cursor {
            Cursor::At(index) => index < self.entries.len(),
            Cursor::Before(index) => index <= self.entries.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{flac, tracks};

    /// A queue with this many tracks.
    fn queue(count: usize) -> Queue {
        let mut queue = Queue::default();
        assert!(queue.add(tracks(count)));
        queue
    }

    fn titles(queue: &Queue) -> Vec<&str> {
        let titles = queue
            .entries
            .iter()
            .map(|entry| entry.track.item.title.as_str());
        titles.collect()
    }

    fn id(queue: &Queue, index: usize) -> EntryId {
        queue.get(index).unwrap().id
    }

    #[test]
    fn a_new_queue_starts_with_its_first_track() {
        assert_eq!(queue(0).resume(), None);
        let queue = queue(3);
        assert_eq!(queue.current(), None);
        assert_eq!(queue.next(), Some(0));
        assert_eq!(queue.previous(), None);
        assert_eq!(queue.resume(), Some(0));
    }

    #[test]
    fn next_and_previous_follow_the_order() {
        let mut queue = queue(3);
        queue.go_to(1);
        assert_eq!((queue.previous(), queue.next()), (Some(0), Some(2)));
        queue.go_to(0);
        assert_eq!((queue.previous(), queue.next()), (Some(0), Some(1)));
        queue.go_to(2);
        assert_eq!((queue.previous(), queue.next()), (Some(1), None));
        queue.go_to(3);
        assert_eq!(queue.current(), Some(2));
    }

    #[test]
    fn the_current_track_can_be_removed() {
        let mut queue = queue(3);
        queue.go_to(1);
        queue.remove(id(&queue, 1));
        assert_eq!(titles(&queue), ["track 0", "track 2"]);
        assert_eq!(queue.cursor(), Cursor::Before(1));
        // The track that followed it.
        assert_eq!(queue.next(), Some(1));
        assert_eq!(queue.previous(), Some(0));
        assert_eq!(queue.resume(), Some(1));
        queue.remove(id(&queue, 1));
        assert_eq!(queue.next(), None);
        assert_eq!(queue.resume(), Some(0));
        assert!(queue.is_valid());
    }

    #[test]
    fn the_cursor_stays_on_its_track_when_another_one_goes() {
        let mut queue = queue(3);
        queue.go_to(1);
        queue.remove(id(&queue, 2));
        assert_eq!(queue.cursor(), Cursor::At(1));
        queue.remove(id(&queue, 0));
        assert_eq!(queue.cursor(), Cursor::At(0));
        assert_eq!(titles(&queue), ["track 1"]);
        // An entry that is already gone.
        let gone = EntryId(0);
        queue.remove(gone);
        assert_eq!(titles(&queue), ["track 1"]);
    }

    #[test]
    fn a_track_that_comes_after_a_clear_plays_next() {
        let mut queue = queue(3);
        queue.go_to(2);
        let old = id(&queue, 0);
        queue.clear();
        assert_eq!(queue.next(), None);
        queue.add(vec![flac("new")]);
        assert_eq!(queue.next(), Some(0));
        assert_ne!(id(&queue, 0), old, "no two entries have the same name");
    }

    #[test]
    fn a_track_that_comes_after_the_end_plays_next() {
        let mut queue = queue(2);
        queue.finish();
        assert_eq!((queue.next(), queue.resume()), (None, Some(0)));
        queue.add(vec![flac("new")]);
        assert_eq!((queue.next(), queue.resume()), (Some(2), Some(2)));
    }

    #[test]
    fn a_track_can_play_next() {
        let mut queue = queue(3);
        queue.go_to(1);
        assert!(queue.add_next(vec![flac("a"), flac("b")]));
        assert!(queue.add_next(vec![flac("c")]));
        let expected = ["track 0", "track 1", "c", "a", "b", "track 2"];
        assert_eq!(titles(&queue), expected);
        assert_eq!(queue.cursor(), Cursor::At(1));
        // The current track is gone.
        queue.remove(id(&queue, 1));
        assert!(queue.add_next(vec![flac("d")]));
        let expected = ["track 0", "d", "c", "a", "b", "track 2"];
        assert_eq!(titles(&queue), expected);
        assert_eq!(queue.cursor(), Cursor::Before(1));
        // Every name is new.
        let mut ids: Vec<_> = queue.entries.iter().map(|entry| entry.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 6);
    }

    #[test]
    fn a_track_for_an_empty_or_finished_queue_plays_next() {
        for count in [0, 2] {
            let mut queue = queue(count);
            queue.finish();
            assert!(queue.add_next(vec![flac("new")]));
            assert_eq!((queue.next(), queue.resume()), (Some(count), Some(count)));
        }
    }

    #[test]
    fn an_entry_moves_by_one_place() {
        let mut queue = queue(3);
        queue.go_to(1);
        let first = id(&queue, 0);
        // The current track moves out of its way.
        queue.move_down(first);
        assert_eq!(titles(&queue), ["track 1", "track 0", "track 2"]);
        assert_eq!(queue.cursor(), Cursor::At(0));
        queue.move_down(first);
        queue.move_down(first);
        assert_eq!(titles(&queue), ["track 1", "track 2", "track 0"]);
        assert_eq!(queue.cursor(), Cursor::At(0));
        for _ in 0..3 {
            queue.move_up(first);
        }
        assert_eq!(titles(&queue), ["track 0", "track 1", "track 2"]);
        assert_eq!(queue.cursor(), Cursor::At(1));
        // An entry that is gone.
        queue.remove(first);
        queue.move_up(first);
        queue.move_down(first);
        assert_eq!(titles(&queue), ["track 1", "track 2"]);
    }

    #[test]
    fn the_current_track_moves_with_the_cursor() {
        let mut queue = queue(3);
        queue.go_to(1);
        let current = id(&queue, 1);
        queue.move_up(current);
        assert_eq!((queue.cursor(), queue.next()), (Cursor::At(0), Some(1)));
        assert_eq!(titles(&queue), ["track 1", "track 0", "track 2"]);
        queue.move_down(current);
        queue.move_down(current);
        assert_eq!((queue.cursor(), queue.next()), (Cursor::At(2), None));
    }

    #[test]
    fn a_move_can_change_what_follows_a_removed_track() {
        let mut queue = queue(3);
        queue.go_to(0);
        queue.remove(id(&queue, 0));
        queue.move_up(id(&queue, 1));
        assert_eq!(titles(&queue), ["track 2", "track 1"]);
        assert_eq!((queue.cursor(), queue.next()), (Cursor::Before(0), Some(0)));
    }

    #[test]
    fn the_queue_has_a_limit() {
        let mut queue = queue(MAX_ENTRIES - 1);
        assert!(!queue.add(tracks(2)));
        assert_eq!(queue.entries().len(), MAX_ENTRIES);
        assert!(!queue.add(tracks(1)));
        assert!(queue.add(vec![]));
        assert!(!queue.add_next(tracks(1)));
        assert_eq!(queue.entries().len(), MAX_ENTRIES);
    }

    #[test]
    fn a_snapshot_does_not_change() {
        let mut queue = queue(1);
        let old = Arc::clone(queue.entries());
        queue.clear();
        assert_eq!(old.len(), 1);
    }
}
