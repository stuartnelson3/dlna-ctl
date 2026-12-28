//! Keeps the queue in a file until the next start.
//!
//! This is a frontend of its own, with its own [`Handle`]. The program also
//! works without it.
//!
//! The file is plain text, with a tab between two fields:
//!
//! ```text
//! dlna-ctl queue 1
//! server  ADDRESS  UDN
//! at  INDEX  MILLISECONDS      or: before  INDEX
//! track  ID  MILLISECONDS  TITLE
//! ```

use std::fmt::Write as _;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write as _};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use dlna_ctl_core::controller::Handle;
use dlna_ctl_core::protocol::HttpUrl;
use dlna_ctl_core::queue::{Cursor, Entry, MAX_ENTRIES};
use dlna_ctl_core::saved::{self, RestoreError, SavedQueue, SavedTrack, ServerIdentity};
use dlna_ctl_core::snapshot::Snapshot;

use crate::control::{read_id, write_id};

const HEADER: &str = "dlna-ctl queue 1";
/// A full queue with long IDs and titles needs less.
const MAX_SIZE: u64 = 32 * 1024 * 1024;
/// How often to look for a change of the queue.
const LOOK: Duration = Duration::from_secs(1);
/// How old the position in the file can be. A quit writes the exact one.
const POSITION_AGE: Duration = Duration::from_secs(30);
/// The media server can need minutes for its first scan.
const TRY_AGAIN: Duration = Duration::from_secs(10);
const MAX_TRIES: u32 = 60;

/// The file with the queue. No other `dlna-ctl` uses it at the same time.
#[derive(Debug)]
pub struct Store {
    path: PathBuf,
    /// To drop this gives the file to the next program.
    _lock: File,
    saved: Option<SavedQueue>,
}

/// Why there is no [`Store`].
#[derive(Debug)]
pub enum StoreError {
    /// Another `dlna-ctl` uses the file.
    Busy,
    Io(io::Error),
}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl Store {
    /// Reads the file. It does not have to exist, but another file is never
    /// overwritten.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(directory) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(directory)?;
        }
        let lock = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(with_ending(path, ".lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(StoreError::Busy),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let saved = match File::open(path) {
            Ok(file) => read_file(file)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path: path.to_path_buf(),
            _lock: lock,
            saved,
        })
    }

    /// After a power cut, there is the old file or the new one.
    fn write(&self, queue: &SavedQueue) -> io::Result<()> {
        let new = with_ending(&self.path, ".new");
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&new)?;
        file.write_all(write(queue).as_bytes())?;
        file.sync_all()?;
        std::fs::rename(new, &self.path)
    }
}

fn with_ending(path: &Path, ending: &str) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(ending);
    path.into()
}

/// `None` if the file is empty or damaged.
fn read_file(file: File) -> io::Result<Option<SavedQueue>> {
    let mut content = Vec::new();
    file.take(MAX_SIZE).read_to_end(&mut content)?;
    let content = String::from_utf8_lossy(&content);
    if !content.is_empty() && content.lines().next() != Some(HEADER) {
        return Err(io::Error::other("this file is not a queue of this version"));
    }
    let queue = read(&content);
    if queue.is_none() && !content.is_empty() {
        log::warn!("the file with the queue is damaged");
    }
    Ok(queue)
}

/// Fills the queue from the file, and then keeps the file up to date.
#[derive(Debug, Clone)]
pub struct Memory(Arc<Mutex<Keeper>>);

#[derive(Debug)]
struct Keeper {
    store: Store,
    server: ServerIdentity,
    /// An empty queue is not what the user wants, so the file stays. This is
    /// so until there was something in the queue, or until a clear.
    is_untouched: bool,
    written: Option<Written>,
    is_finished: bool,
}

/// What the file has.
#[derive(Debug)]
struct Written {
    queue: Arc<Vec<Entry>>,
    cursor: Cursor,
    position: Duration,
    at: Instant,
}

impl Memory {
    pub fn start(mut store: Store, server: &HttpUrl, handle: Handle) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let saved = store.saved.take();
        let memory = Self(Arc::new(Mutex::new(Keeper {
            store,
            server: ServerIdentity {
                location: server.as_str().to_string(),
                udn: None,
            },
            is_untouched: true,
            written: None,
            is_finished: false,
        })));
        let own = memory.clone();
        std::thread::Builder::new()
            .name("memory".to_string())
            .spawn(move || runtime.block_on(own.run(saved, handle)))?;
        Ok(memory)
    }

    /// Writes the last state. Call this before the player ends, because a stop
    /// forgets the position.
    pub fn finish(&self, now: &Snapshot) {
        self.with(|keeper| {
            keeper.keep(now, true);
            keeper.is_finished = true;
        });
    }

    fn with<T>(&self, work: impl FnOnce(&mut Keeper) -> T) -> T {
        work(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    async fn run(self, saved: Option<SavedQueue>, handle: Handle) {
        if let Some(saved) = saved
            && !saved.tracks.is_empty()
            && restore(&handle, saved).await == Restore::Cancelled
        {
            self.with(|keeper| keeper.is_untouched = false);
        }
        let changes = handle.subscribe();
        let mut knows_server = false;
        // The player is gone after an error.
        while changes.has_changed().is_ok() {
            let now = handle.snapshot();
            if !knows_server
                && !now.queue.is_empty()
                && let Ok(Ok(server)) = handle.server().await
            {
                self.with(|keeper| keeper.server = server);
                knows_server = true;
            }
            self.with(|keeper| keeper.keep(&now, false));
            tokio::time::sleep(LOOK).await;
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Restore {
    Done,
    /// The user cleared the queue.
    Cancelled,
}

async fn restore(handle: &Handle, saved: SavedQueue) -> Restore {
    for _ in 0..MAX_TRIES {
        match handle.restore(saved.clone()).await {
            Err(_) => return Restore::Cancelled,
            Ok(Err(RestoreError::NotReady)) => {}
            Ok(result) => {
                log::info!("the queue from last time: {result:?}");
                return Restore::Done;
            }
        }
        tokio::time::sleep(TRY_AGAIN).await;
    }
    log::warn!("the media server has nothing of the queue from last time");
    Restore::Done
}

impl Keeper {
    /// Writes the queue if it is another one than in the file.
    fn keep(&mut self, now: &Snapshot, is_last: bool) {
        if self.is_finished || (now.queue.is_empty() && self.is_untouched) {
            return;
        }
        self.is_untouched = false;
        let position = saved::position(now);
        let is_old = self.written.as_ref().is_none_or(|written| {
            let is_other_queue =
                !Arc::ptr_eq(&written.queue, &now.queue) || written.cursor != now.cursor;
            let is_due = is_last || written.at.elapsed() >= POSITION_AGE;
            is_other_queue || (is_due && written.position != position)
        });
        if !is_old {
            return;
        }
        let queue = SavedQueue::new(self.server.clone(), now);
        if let Err(error) = self.store.write(&queue) {
            log::warn!("the queue is not saved: {error}");
        }
        // Also after an error, so that the next try is not at once.
        self.written = Some(Written {
            queue: Arc::clone(&now.queue),
            cursor: now.cursor,
            position,
            at: Instant::now(),
        });
    }
}

fn write(queue: &SavedQueue) -> String {
    let SavedQueue {
        server,
        tracks,
        cursor,
        position,
    } = queue;
    let udn = server.udn.as_deref().unwrap_or_default();
    let mut text = format!("{HEADER}\nserver\t{}\t{udn}\n", server.location);
    // Writing to a `String` does not fail.
    let _ = match cursor {
        Cursor::At(index) => writeln!(text, "at\t{index}\t{}", position.as_millis()),
        Cursor::Before(index) => writeln!(text, "before\t{index}"),
    };
    for track in tracks {
        let id = write_id(&track.id);
        let duration = track.duration.map(|time| time.as_millis().to_string());
        let duration = duration.unwrap_or_default();
        let _ = writeln!(text, "track\t{id}\t{duration}\t{}", track.title);
    }
    text
}

/// `None` if a line is not valid.
fn read(text: &str) -> Option<SavedQueue> {
    let mut lines = text.lines();
    if lines.next()? != HEADER {
        return None;
    }
    let fields = |line: &'static str, text: &str| -> Option<Vec<String>> {
        let rest = text.strip_prefix(line)?.strip_prefix('\t')?;
        Some(rest.split('\t').map(str::to_string).collect())
    };
    let server = fields("server", lines.next()?)?;
    let [location, udn] = server.as_slice() else {
        return None;
    };
    let place = lines.next()?;
    let (cursor, position) = match (fields("at", place), fields("before", place)) {
        (Some(at), _) => match at.as_slice() {
            [index, position] => (Cursor::At(index.parse().ok()?), millis(position)?),
            _ => return None,
        },
        (_, Some(before)) => match before.as_slice() {
            [index] => (Cursor::Before(index.parse().ok()?), Duration::ZERO),
            _ => return None,
        },
        _ => return None,
    };
    let tracks = lines.take(MAX_ENTRIES).map(|line| {
        let fields = fields("track", line)?;
        let [id, duration, title] = fields.as_slice() else {
            return None;
        };
        let duration = match duration.as_str() {
            "" => None,
            duration => Some(millis(duration)?),
        };
        Some(SavedTrack {
            id: read_id(id).ok()?,
            title: title.clone(),
            duration,
        })
    });
    Some(SavedQueue {
        server: ServerIdentity {
            location: location.clone(),
            udn: (!udn.is_empty()).then(|| udn.clone()),
        },
        tracks: tracks.collect::<Option<_>>()?,
        cursor,
        position,
    })
}

fn millis(text: &str) -> Option<Duration> {
    text.parse().ok().map(Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::snapshot;
    use dlna_ctl_core::protocol::ObjectId;
    use proptest::prelude::*;
    use std::os::unix::fs::PermissionsExt;

    fn queue() -> SavedQueue {
        SavedQueue {
            server: ServerIdentity {
                location: "http://192.168.1.10:8200/description.xml".to_string(),
                udn: Some("uuid:1".to_string()),
            },
            tracks: vec![SavedTrack {
                id: ObjectId::new("albums$1 a\tb\n%"),
                title: "Song % 1".to_string(),
                duration: Some(Duration::from_millis(1234)),
            }],
            cursor: Cursor::At(0),
            position: Duration::from_millis(500),
        }
    }

    fn keeper(path: &Path) -> Keeper {
        Keeper {
            store: Store::open(path).unwrap(),
            server: queue().server,
            is_untouched: true,
            written: None,
            is_finished: false,
        }
    }

    #[test]
    fn the_file_is_readable_text() {
        let expected = "dlna-ctl queue 1\n\
            server\thttp://192.168.1.10:8200/description.xml\tuuid:1\n\
            at\t0\t500\n\
            track\talbums%241%20a%09b%0A%25\t1234\tSong % 1\n";
        assert_eq!(write(&queue()), expected);
        assert_eq!(read(expected), Some(queue()));
    }

    proptest! {
        #[test]
        fn every_queue_survives(
            ids in proptest::collection::vec((".+", "[^\\p{Cc}]*", proptest::option::of(0_u64..9_000_000)), 0..5),
            index in 0_usize..6,
            position in proptest::option::of(0_u64..9_000_000),
            udn in proptest::option::of("[a-z:0-9-]+"),
        ) {
            let saved = SavedQueue {
                server: ServerIdentity { udn, ..queue().server },
                tracks: ids.into_iter().map(|(id, title, duration)| SavedTrack {
                    id: ObjectId::new(id),
                    title,
                    duration: duration.map(Duration::from_millis),
                }).collect(),
                cursor: position.map_or(Cursor::Before(index), |_| Cursor::At(index)),
                position: Duration::from_millis(position.unwrap_or(0)),
            };
            prop_assert_eq!(read(&write(&saved)), Some(saved));
        }

        #[test]
        fn no_file_can_crash_the_program(text in "(dlna-ctl queue 1\n)?(server|at|before|track|\t|\n|%|[0-9]|é)*") {
            let _ = read(&text);
        }
    }

    #[test]
    fn a_damaged_file_is_no_queue() {
        let good = write(&queue());
        for (old, new) in [
            ("queue 1", "queue 2"),
            ("server\t", "server"),
            ("\tuuid:1", ""),
            ("at\t0", "at\t-1"),
            ("at\t0\t500", "near\t0"),
            ("\t1234\t", "\t12x\t"),
            ("%24", "%2G"),
            ("track\t", "song\t"),
        ] {
            assert!(good.contains(old));
            assert_eq!(read(&good.replace(old, new)), None, "{old:?}");
        }
    }

    #[test]
    fn the_file_is_private_and_comes_back() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state/dlna-ctl/queue");
        let store = Store::open(&path).unwrap();
        assert_eq!(store.saved, None);
        store.write(&queue()).unwrap();
        // Another program gets nothing, and cannot overwrite it.
        assert!(matches!(Store::open(&path), Err(StoreError::Busy)));
        drop(store);
        assert_eq!(Store::open(&path).unwrap().saved, Some(queue()));
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }

    #[test]
    fn another_file_is_never_overwritten() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes");
        std::fs::write(&path, "my notes\n").unwrap();
        assert!(matches!(Store::open(&path), Err(StoreError::Io(_))));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "my notes\n");
        // A power cut can leave an empty file.
        std::fs::write(&path, "").unwrap();
        assert_eq!(Store::open(&path).unwrap().saved, None);
    }

    #[test]
    fn an_empty_queue_replaces_the_file_only_after_a_clear() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("queue");
        let content = || read(&std::fs::read_to_string(&path).unwrap()).unwrap();
        Store::open(&path).unwrap().write(&queue()).unwrap();

        // Nothing came back yet, for example from another server.
        let mut keeper = keeper(&path);
        keeper.keep(&snapshot(0), true);
        assert_eq!(content(), queue());

        keeper.keep(&snapshot(3), false);
        assert_eq!(content().tracks.len(), 3);
        keeper.keep(&snapshot(0), false);
        assert_eq!(content().tracks.len(), 0);

        // After the end, a stop must not change it.
        keeper.is_finished = true;
        keeper.keep(&snapshot(2), true);
        assert_eq!(content().tracks.len(), 0);
    }

    #[test]
    fn a_new_position_alone_is_written_only_at_times() {
        use dlna_ctl_core::stream::Place;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("queue");
        let position = || read(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let mut keeper = keeper(&path);
        let mut now = snapshot(1);
        now.cursor = Cursor::At(0);
        let at = |now: &mut Snapshot, seconds| {
            now.coming = Some(Place {
                entry: now.queue[0].clone(),
                position: Duration::from_secs(seconds),
            });
        };
        at(&mut now, 5);
        keeper.keep(&now, false);
        at(&mut now, 6);
        keeper.keep(&now, false);
        assert_eq!(position().position, Duration::from_secs(5));
        keeper.keep(&now, true);
        assert_eq!(position().position, Duration::from_secs(6));
    }
}
