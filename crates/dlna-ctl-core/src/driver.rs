//! Runs the effects of [`step`], and feeds the results back in.
//!
//! This is the only part that joins the clock, the network and the decisions.
//! It decides nothing about the music itself.

use std::sync::Arc;
use std::sync::mpsc as blocking;
use std::time::Duration;

use dlna_ctl_upnp::address::{AddressPolicy, HttpUrl};
use dlna_ctl_upnp::content_directory::{BrowseError, Listing, Page};
use dlna_ctl_upnp::didl::{Object, ObjectId};
use dlna_ctl_upnp::soap::SoapError;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep_until};

use crate::amp::Amp;
use crate::config::Settings;
use crate::controller::{AddError, AddMode, Added};
use crate::feeder::{Feeder, Surroundings};
use crate::library::{Library, LibraryError};
use crate::pacing::Pace;
use crate::player::{Command, Effect, Input, PlayerError, PlayerState, StopResult, step};
use crate::queue::{MAX_ENTRIES, Track};
use crate::saved::{RestoreError, Restored, SavedQueue, ServerIdentity};
use crate::snapshot::{Snapshot, snapshot};

const TICK: Duration = Duration::from_millis(250);

/// How long a quit can take. It leaves some time for the thread to end.
const QUIT_LIMIT: Duration = Duration::from_millis(1800);

/// What a frontend sends.
#[derive(Debug)]
pub(crate) enum Message {
    Command(Command),
    AddContainer(ObjectId, AddMode),
    AddObjects(Vec<ObjectId>, AddMode, AddReply),
    Restore(SavedQueue, RestoreReply),
    Server(oneshot::Sender<Result<ServerIdentity, LibraryError>>),
    Settled(oneshot::Sender<Arc<Snapshot>>),
    Browse(ObjectId, u32, oneshot::Sender<Result<Page, LibraryError>>),
    List(ObjectId, oneshot::Sender<Result<Listing, LibraryError>>),
    Search(Vec<String>, oneshot::Sender<Result<Listing, LibraryError>>),
}

type AddReply = oneshot::Sender<Result<Added, AddError>>;
type RestoreReply = oneshot::Sender<Result<Restored, RestoreError>>;
/// One value for each saved track. `None` is a track that is gone.
type Found = Vec<Option<Track>>;

/// What the tasks of the driver send back.
#[derive(Debug)]
enum Event {
    Input(Input),
    /// The result of a job in the line, and the number of that line.
    Arrived(u64, Arrival),
}

#[derive(Debug)]
enum Arrival {
    Inputs(Vec<Input>),
    /// Somebody waits for the result.
    Objects(Result<Tracks, AddError>, AddMode, AddReply),
    Saved(Result<Found, RestoreError>, SavedQueue, RestoreReply),
}

/// The tracks behind some objects.
#[derive(Debug, Default)]
struct Tracks {
    tracks: Vec<Track>,
    left_out: usize,
    is_complete: bool,
}

/// Something to add to the queue.
#[derive(Debug)]
enum Job {
    Container(ObjectId, AddMode),
    Objects(Vec<ObjectId>, AddMode, AddReply),
    Saved(SavedQueue, RestoreReply),
    /// The user chose these after a container that is still on its way.
    Tracks(Command),
}

pub(crate) struct Driver {
    state: PlayerState,
    start: Instant,
    amp: Arc<Amp>,
    library: Arc<Library>,
    policy: AddressPolicy,
    stream_port: Option<u16>,
    feeder: Option<Feeder>,
    /// The request to the amp that runs.
    request: Option<AbortHandle>,
    events: mpsc::UnboundedSender<Event>,
    incoming: mpsc::UnboundedReceiver<Event>,
    /// One job after the other, so that everything arrives in order.
    line: mpsc::UnboundedSender<(u64, Job)>,
    jobs: Option<mpsc::UnboundedReceiver<(u64, Job)>>,
    /// The number of the line. A clear and "play now" start a new one. The job
    /// that runs then ends, and nobody wants the results of the old one.
    line_number: watch::Sender<u64>,
    /// How many jobs are in the line.
    adding: usize,
    /// How often the user cleared or replaced the queue.
    clears: u64,
    pace: watch::Sender<Pace>,
    snapshots: watch::Sender<Arc<Snapshot>>,
    result: Option<StopResult>,
}

impl Driver {
    pub(crate) fn new(
        state: PlayerState,
        server: HttpUrl,
        renderer: HttpUrl,
        settings: &Settings,
    ) -> (Self, watch::Receiver<Arc<Snapshot>>) {
        let start = Instant::now();
        let (events, incoming) = mpsc::unbounded_channel();
        let (line, jobs) = mpsc::unbounded_channel();
        let first = snapshot(&state, start.into_std(), 0, 0);
        let (snapshots, changes) = watch::channel(Arc::new(first));
        let driver = Self {
            state,
            start,
            amp: Arc::new(Amp::new(renderer, settings.finder.clone())),
            library: Arc::new(Library::new(server, settings.finder.clone())),
            policy: settings.finder.policy,
            stream_port: settings.stream_port,
            feeder: None,
            request: None,
            events,
            incoming,
            line,
            jobs: Some(jobs),
            line_number: watch::Sender::default(),
            adding: 0,
            clears: 0,
            pace: watch::Sender::new(Pace::default()),
            snapshots,
            result: None,
        };
        (driver, changes)
    }

    /// Runs until a quit is done, or until the controller is gone.
    pub(crate) async fn run(
        mut self,
        mut inbox: mpsc::UnboundedReceiver<Message>,
        mut quits: oneshot::Receiver<blocking::Sender<StopResult>>,
    ) {
        if let Some(jobs) = self.jobs.take() {
            tokio::spawn(run_line(
                Arc::clone(&self.library),
                self.line_number.subscribe(),
                jobs,
                self.events.clone(),
            ));
        }
        let mut ticks = interval(TICK);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let quit = loop {
            tokio::select! {
                quit = &mut quits => break quit,
                Some(message) = inbox.recv() => self.message(message),
                Some(event) = self.incoming.recv() => self.event(event),
                _ = ticks.tick() => self.step(Input::Tick),
            }
        };
        // Without a quit, the controller was dropped. Send nothing.
        if let Ok(reply) = quit {
            let result = self.quit().await;
            log::info!("quit: {result:?}");
            // This ends the stream before the frontend goes on.
            drop(self);
            let _ = reply.send(result);
        }
    }

    async fn quit(&mut self) -> StopResult {
        let deadline = Instant::now() + QUIT_LIMIT;
        self.step(Input::Shutdown);
        let mut ticks = interval(TICK);
        while self.result.is_none() {
            tokio::select! {
                Some(event) = self.incoming.recv() => self.event(event),
                _ = ticks.tick() => self.step(Input::Tick),
                () = sleep_until(deadline) => return StopResult::NotConfirmed,
            }
        }
        self.result.unwrap_or(StopResult::NotConfirmed)
    }

    fn message(&mut self, message: Message) {
        match message {
            Message::Command(command @ (Command::Add(_) | Command::AddNext(_)))
                if self.adding > 0 =>
            {
                self.enqueue(Job::Tracks(command));
            }
            Message::Command(command) => {
                if matches!(command, Command::Clear | Command::Replace(_)) {
                    self.begin_line();
                }
                self.step(Input::Command(command));
            }
            Message::AddContainer(container, mode) => {
                self.begin_line_for(mode);
                self.enqueue(Job::Container(container, mode));
            }
            Message::AddObjects(objects, mode, reply) => {
                self.begin_line_for(mode);
                self.enqueue(Job::Objects(objects, mode, reply));
            }
            Message::Restore(saved, reply) => self.enqueue(Job::Saved(saved, reply)),
            Message::Server(reply) => {
                let library = Arc::clone(&self.library);
                tokio::spawn(async move {
                    let _ = reply.send(library.identity().await);
                });
            }
            Message::Settled(reply) => {
                let _ = reply.send(self.snapshots.borrow().clone());
            }
            Message::Browse(container, start, reply) => {
                let library = Arc::clone(&self.library);
                tokio::spawn(async move {
                    // The frontend may not want it any more.
                    let _ = reply.send(library.page(&container, start).await);
                });
            }
            Message::List(container, reply) => {
                let library = Arc::clone(&self.library);
                tokio::spawn(async move {
                    let _ = reply.send(library.all(&container).await);
                });
            }
            Message::Search(words, reply) => {
                let library = Arc::clone(&self.library);
                tokio::spawn(async move {
                    let _ = reply.send(library.search(&words).await);
                });
            }
        }
    }

    fn begin_line(&mut self) {
        self.line_number.send_modify(|number| *number += 1);
        self.adding = 0;
    }

    /// "Play now" does not wait for what it will replace.
    fn begin_line_for(&mut self, mode: AddMode) {
        if mode == AddMode::Replace {
            self.begin_line();
        }
    }

    fn enqueue(&mut self, job: Job) {
        self.adding += 1;
        // The other end lives as long as the runtime.
        let _ = self.line.send((self.line(), job));
        self.publish();
    }

    fn line(&self) -> u64 {
        *self.line_number.borrow()
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Input(input) => self.step(input),
            Event::Arrived(line, arrival) if line == self.line() => {
                self.adding = self.adding.saturating_sub(1);
                match arrival {
                    Arrival::Inputs(inputs) => {
                        for input in inputs {
                            self.step(input);
                        }
                    }
                    Arrival::Objects(tracks, mode, reply) => {
                        let result = tracks.and_then(|tracks| self.add(tracks, mode));
                        // This also shows that nothing is on its way now.
                        self.publish();
                        let _ = reply.send(result);
                    }
                    Arrival::Saved(found, saved, reply) => {
                        let result = found.and_then(|found| self.restore(&saved, found));
                        if result == Err(RestoreError::NotReady) {
                            self.step(Input::Problem(PlayerError::SavedQueueWaits));
                        }
                        self.publish();
                        let _ = reply.send(result);
                    }
                }
            }
            Event::Arrived(..) => {}
        }
    }

    fn restore(&mut self, saved: &SavedQueue, found: Found) -> Result<Restored, RestoreError> {
        if !self.state.queue.entries().is_empty() {
            return Err(RestoreError::NotEmpty);
        }
        let all = found.len();
        let place = saved.remaining(found);
        let tracks = place.tracks.len();
        self.step(Input::Command(Command::Restore(place)));
        let missing = all - tracks;
        if missing > 0 {
            self.step(Input::Problem(PlayerError::SavedTracksMissing(missing)));
        }
        Ok(Restored { tracks, missing })
    }

    fn add(&mut self, new: Tracks, mode: AddMode) -> Result<Added, AddError> {
        if new.tracks.is_empty() {
            return Err(AddError::NothingToAdd);
        }
        let wanted = new.tracks.len();
        let count = |driver: &Self| driver.state.queue.entries().len();
        let before = if mode == AddMode::Replace {
            0
        } else {
            count(self)
        };
        self.step(Input::Command(add_command(mode, new.tracks)));
        match &self.state.error {
            None | Some(PlayerError::QueueFull) => {}
            Some(error) => return Err(AddError::Player(error.clone())),
        }
        let tracks = count(self).saturating_sub(before);
        Ok(Added {
            tracks,
            left_out: new.left_out,
            is_full: tracks < wanted || !new.is_complete,
        })
    }

    fn step(&mut self, input: Input) {
        if input != Input::Tick {
            log::debug!("input: {}", describe(&input));
        }
        let is_clear = matches!(input, Input::Command(Command::Clear));
        let is_replace = matches!(input, Input::Command(Command::Replace(_)));
        let before = Arc::clone(self.state.queue.entries());
        let (state, effects) = step(self.state.clone(), self.start.elapsed(), input);
        self.state = state;
        // The player refuses "play now" while the amp is away.
        let has_changed = !Arc::ptr_eq(&before, self.state.queue.entries());
        if is_clear || (is_replace && has_changed) {
            self.clears += 1;
        }
        for effect in effects {
            self.run_effect(effect);
        }
        self.pace.send_replace(self.state.pace());
        self.publish();
    }

    fn publish(&self) {
        let new = snapshot(&self.state, self.start.into_std(), self.adding, self.clears);
        self.snapshots.send_if_modified(|old| {
            let has_changed = **old != new;
            if has_changed {
                *old = Arc::new(new);
            }
            has_changed
        });
    }

    fn run_effect(&mut self, effect: Effect) {
        match effect {
            Effect::Request(number, request) => {
                log::debug!("request {number}: {}", request.name());
                // Only after a quit can an old one still run. It is a read.
                if let Some(old) = self.request.take() {
                    old.abort();
                }
                let amp = Arc::clone(&self.amp);
                let events = self.events.clone();
                let task = tokio::spawn(async move {
                    let result = amp.run(request).await;
                    let _ = events.send(Event::Input(Input::Done(number, result)));
                });
                self.request = Some(task.abort_handle());
            }
            Effect::OpenStream { generation, place } => {
                log::debug!("open stream {generation}");
                // The old port must close first.
                self.feeder = None;
                self.pace.send_replace(self.state.pace());
                let surroundings = Surroundings {
                    amp: self.amp.address(),
                    port: self.stream_port,
                    policy: self.policy,
                    start: self.start,
                    pace: self.pace.subscribe(),
                };
                let events = self.events.clone();
                self.feeder = Some(Feeder::spawn(place, surroundings, move |news| {
                    let _ = events.send(Event::Input(Input::Stream(generation, news)));
                }));
            }
            Effect::Append(next) => {
                if let Some(feeder) = &self.feeder {
                    feeder.append(next);
                }
            }
            Effect::GoOn { number, place } => {
                log::debug!("change {number} inside the stream");
                if let Some(feeder) = &self.feeder {
                    feeder.go_on(number, place);
                }
            }
            Effect::ClosePort => {
                if let Some(feeder) = &self.feeder {
                    feeder.close_port();
                }
            }
            Effect::CloseStream => {
                log::debug!("close the stream");
                self.feeder = None;
            }
            Effect::Finished(result) => self.result = Some(result),
        }
    }
}

async fn run_line(
    library: Arc<Library>,
    mut line_number: watch::Receiver<u64>,
    mut jobs: mpsc::UnboundedReceiver<(u64, Job)>,
    events: mpsc::UnboundedSender<Event>,
) {
    while let Some((line, job)) = jobs.recv().await {
        let arrival = tokio::select! {
            biased;
            _ = line_number.wait_for(|now| *now != line) => continue,
            arrival = work(&library, job) => arrival,
        };
        if events.send(Event::Arrived(line, arrival)).is_err() {
            return;
        }
    }
}

async fn work(library: &Library, job: Job) -> Arrival {
    match job {
        Job::Container(container, mode) => {
            Arrival::Inputs(add_listing(mode, library.all(&container).await))
        }
        Job::Objects(objects, mode, reply) => {
            Arrival::Objects(tracks_of(library, objects).await, mode, reply)
        }
        Job::Saved(saved, reply) => Arrival::Saved(find_saved(library, &saved).await, saved, reply),
        Job::Tracks(command) => Arrival::Inputs(vec![Input::Command(command)]),
    }
}

/// Asks the media server for each track of a saved queue.
async fn find_saved(library: &Library, saved: &SavedQueue) -> Result<Found, RestoreError> {
    let server = library.identity().await;
    let server = server.map_err(|_| RestoreError::NotReady)?;
    if !server.is_same(&saved.server) {
        return Err(RestoreError::OtherServer);
    }
    let mut found = Vec::new();
    // One after the other. `dlna-rs` is slower with four at the same time.
    for track in &saved.tracks {
        found.push(match library.object(&track.id).await {
            Ok(Object::Item(item)) => Track::new(item).ok().filter(|found| track.is(found)),
            // It answers, but not with this track.
            Ok(Object::Container(_)) => None,
            Err(LibraryError::Browse(error)) if !is_silence(&error) => None,
            Err(_) => return Err(RestoreError::NotReady),
        });
    }
    // `dlna-rs` has nothing at all until its first scan ends.
    let has_none = found.iter().all(Option::is_none);
    if has_none && !found.is_empty() {
        return Err(RestoreError::NotReady);
    }
    Ok(found)
}

/// Whether the server gave no answer.
fn is_silence(error: &BrowseError) -> bool {
    matches!(error, BrowseError::Soap(SoapError::Http(_)))
}

/// Reads the objects one after the other.
async fn tracks_of(library: &Library, objects: Vec<ObjectId>) -> Result<Tracks, AddError> {
    let mut result = Tracks {
        is_complete: true,
        ..Tracks::default()
    };
    for id in objects {
        if result.tracks.len() >= MAX_ENTRIES {
            result.is_complete = false;
            break;
        }
        let listing = match library.object(&id).await {
            Ok(Object::Container(_)) => library.all(&id).await,
            Ok(item) => Ok(Listing {
                objects: vec![item],
                is_complete: true,
            }),
            Err(error) => Err(error),
        };
        let listing = listing.map_err(|error| AddError::Object(id, error))?;
        let count = listing.objects.len();
        let tracks = playable(listing.objects);
        result.left_out += count - tracks.len();
        result.tracks.extend(tracks);
        result.is_complete &= listing.is_complete;
    }
    Ok(result)
}

/// Leaves out each track that the amp cannot get, and each container.
fn playable(objects: Vec<Object>) -> Vec<Track> {
    let tracks = objects.into_iter().filter_map(|object| match object {
        Object::Item(item) => Track::new(item).ok(),
        Object::Container(_) => None,
    });
    tracks.collect()
}

fn add_command(mode: AddMode, tracks: Vec<Track>) -> Command {
    match mode {
        AddMode::Append => Command::Add(tracks),
        AddMode::Next => Command::AddNext(tracks),
        AddMode::Replace => Command::Replace(tracks),
    }
}

/// What a container means for the player.
fn add_listing(mode: AddMode, listing: Result<Listing, LibraryError>) -> Vec<Input> {
    let listing = match listing {
        Ok(listing) => listing,
        Err(error) => return vec![Input::Problem(PlayerError::Library(error))],
    };
    let tracks = playable(listing.objects);
    if tracks.is_empty() {
        return vec![Input::Problem(PlayerError::NothingToAdd)];
    }
    let mut inputs = vec![Input::Command(add_command(mode, tracks))];
    if !listing.is_complete {
        inputs.push(Input::Problem(PlayerError::QueueFull));
    }
    inputs
}

/// For the log. Titles and addresses are only in the debug level, and this
/// keeps the long lists out of it.
fn describe(input: &Input) -> String {
    match input {
        Input::Command(Command::Add(tracks)) => format!("add {} tracks", tracks.len()),
        Input::Command(Command::AddNext(tracks)) => format!("add {} as next", tracks.len()),
        Input::Command(Command::Replace(tracks)) => format!("replace with {}", tracks.len()),
        Input::Command(Command::Restore(saved)) => format!("restore {}", saved.tracks.len()),
        input => format!("{input:?}"),
    }
}
