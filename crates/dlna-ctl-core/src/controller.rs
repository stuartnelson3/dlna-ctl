//! What a frontend uses: commands go in, snapshots come out.
//!
//! The player runs on its own thread. A [`Handle`] is cheap to clone, and
//! several frontends can use one player at the same time, for example a
//! terminal and the media controls of a desktop.

use std::io;
use std::sync::Arc;
use std::sync::mpsc as blocking;
use std::thread::JoinHandle;
use std::time::Duration;

use dlna_ctl_upnp::address::HttpUrl;
use dlna_ctl_upnp::content_directory::{Listing, Page};
use dlna_ctl_upnp::didl::ObjectId;
use tokio::sync::{mpsc, oneshot, watch};

use crate::config::Settings;
use crate::driver::{Driver, Message};
use crate::library::LibraryError;
use crate::player::{Command, PlayerError, PlayerState, StopResult};
use crate::saved::{RestoreError, Restored, SavedQueue, ServerIdentity};
use crate::snapshot::Snapshot;

/// The longest time that [`Controller::shutdown`] takes.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(2);

/// Owns the player. Only the frontend that started it needs this.
///
/// To drop it ends the thread and sends nothing. The amp then plays on for
/// some seconds, at most 15. Call [`shutdown`](Self::shutdown) to stop the music.
#[derive(Debug)]
pub struct Controller {
    handle: Handle,
    /// To drop this ends the thread.
    quit: oneshot::Sender<blocking::Sender<StopResult>>,
    thread: JoinHandle<()>,
}

/// Talks to the player, from any thread. No method blocks.
#[derive(Debug, Clone)]
pub struct Handle {
    messages: mpsc::UnboundedSender<Message>,
    snapshots: watch::Receiver<Arc<Snapshot>>,
}

/// What to do with the tracks of a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddMode {
    /// Put them at the end of the queue. This does not start the music.
    Append,
    /// Put them directly after the current track. This does not start the
    /// music.
    Next,
    /// Put them in the place of the queue, and play them.
    Replace,
}

/// What [`Handle::add_objects`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Added {
    /// How many tracks are now in the queue because of this.
    pub tracks: usize,
    /// How many objects were left out, because the amp cannot play them, or
    /// because they are containers inside a container.
    pub left_out: usize,
    /// The queue had no room for the rest.
    pub is_full: bool,
}

/// Why [`Handle::add_objects`] added nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddError {
    /// This object cannot be read.
    Object(ObjectId, LibraryError),
    /// There is no track that the amp can play.
    NothingToAdd,
    Player(PlayerError),
}

impl Controller {
    /// Starts the player for these two devices. They do not need to answer
    /// yet. `settings` gives everything else.
    pub fn spawn(server: HttpUrl, renderer: HttpUrl, settings: &Settings) -> io::Result<Self> {
        // The runtime starts here, so that a failure reaches the caller.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (messages, inbox) = mpsc::unbounded_channel();
        let (quit, quits) = oneshot::channel();
        let state = PlayerState::new(settings.volume);
        let (driver, snapshots) = Driver::new(state, server, renderer, settings);
        let thread = std::thread::Builder::new()
            .name("player".to_string())
            .spawn(move || runtime.block_on(driver.run(inbox, quits)))?;
        Ok(Self {
            handle: Handle {
                messages,
                snapshots,
            },
            quit,
            thread,
        })
    }

    pub fn handle(&self) -> Handle {
        self.handle.clone()
    }

    /// Stops the music, closes the stream and ends the thread. This blocks for
    /// at most two seconds.
    pub fn shutdown(self) -> StopResult {
        let (reply, result) = blocking::channel();
        if self.quit.send(reply).is_err() {
            // The thread ended before, which only a fault can cause.
            return StopResult::NotConfirmed;
        }
        let result = result.recv_timeout(SHUTDOWN_LIMIT);
        if result.is_ok() {
            // The thread has nothing left to do.
            let _ = self.thread.join();
        }
        result.unwrap_or(StopResult::NotConfirmed)
    }
}

impl Handle {
    pub fn send(&self, command: Command) {
        self.message(Message::Command(command));
    }

    /// Adds the tracks that are directly inside a container.
    /// [`Snapshot::adding`] shows when it is done.
    pub fn add_container(&self, container: ObjectId, mode: AddMode) {
        self.message(Message::AddContainer(container, mode));
    }

    /// Adds tracks and containers, in this order and as one change. If one of
    /// them cannot be read, nothing changes. The receiver ends without a value
    /// if the user clears the queue before that.
    pub fn add_objects(
        &self,
        objects: Vec<ObjectId>,
        mode: AddMode,
    ) -> oneshot::Receiver<Result<Added, AddError>> {
        let (reply, added) = oneshot::channel();
        self.message(Message::AddObjects(objects, mode, reply));
        added
    }

    /// Fills the queue with the one from the last time, if the server is the
    /// same and still has the tracks. The music does not start. Everything that
    /// the user adds from now on comes after it. The receiver ends without a
    /// value if the user clears the queue before that.
    pub fn restore(&self, saved: SavedQueue) -> oneshot::Receiver<Result<Restored, RestoreError>> {
        let (reply, restored) = oneshot::channel();
        self.message(Message::Restore(saved, reply));
        restored
    }

    /// Which media server this is, for a [`SavedQueue`].
    pub fn server(&self) -> oneshot::Receiver<Result<ServerIdentity, LibraryError>> {
        let (reply, server) = oneshot::channel();
        self.message(Message::Server(reply));
        server
    }

    /// Everything about the player, after all that this handle sent before.
    pub fn settled(&self) -> oneshot::Receiver<Arc<Snapshot>> {
        let (reply, snapshot) = oneshot::channel();
        self.message(Message::Settled(reply));
        snapshot
    }

    /// Everything about the player, now.
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snapshots.borrow().clone()
    }

    /// Tells about each change. Poll it with `has_changed`, or await it.
    pub fn subscribe(&self) -> watch::Receiver<Arc<Snapshot>> {
        self.snapshots.clone()
    }

    /// Gets a page of a container. `start` is how many objects to pass over.
    pub fn browse(
        &self,
        container: ObjectId,
        start: u32,
    ) -> oneshot::Receiver<Result<Page, LibraryError>> {
        let (reply, page) = oneshot::channel();
        self.message(Message::Browse(container, start, reply));
        page
    }

    /// Gets everything in a container, up to the size of the queue.
    pub fn list(&self, container: ObjectId) -> oneshot::Receiver<Result<Listing, LibraryError>> {
        let (reply, listing) = oneshot::channel();
        self.message(Message::List(container, reply));
        listing
    }

    /// Finds the containers and tracks in the whole library that have every
    /// word in the title, the artist or the album. Not every server can do
    /// this.
    pub fn search(&self, words: Vec<String>) -> oneshot::Receiver<Result<Listing, LibraryError>> {
        let (reply, found) = oneshot::channel();
        self.message(Message::Search(words, reply));
        found
    }

    /// After the end of the thread, a message has no effect.
    fn message(&self, message: Message) {
        let _ = self.messages.send(message);
    }
}
