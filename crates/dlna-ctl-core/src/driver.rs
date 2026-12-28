//! Runs the effects of [`step`], and feeds the results back in.
//!
//! This is the only part that joins the clock, the network and the decisions.
//! It decides nothing about the music itself.

use std::sync::Arc;
use std::sync::mpsc as blocking;
use std::time::Duration;

use dlna_ctl_upnp::address::{AddressPolicy, HttpUrl};
use dlna_ctl_upnp::content_directory::{Listing, Page};
use dlna_ctl_upnp::didl::{Object, ObjectId};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep_until};

use crate::amp::Amp;
use crate::config::Settings;
use crate::controller::AddMode;
use crate::feeder::{Feeder, Surroundings};
use crate::library::{Library, LibraryError};
use crate::pacing::Pace;
use crate::player::{Command, Effect, Input, PlayerError, PlayerState, StopResult, step};
use crate::queue::Track;
use crate::snapshot::{Snapshot, snapshot};

const TICK: Duration = Duration::from_millis(250);

/// How long a quit can take. It leaves some time for the thread to end.
const QUIT_LIMIT: Duration = Duration::from_millis(1800);

/// What a frontend sends.
#[derive(Debug)]
pub(crate) enum Message {
    Command(Command),
    AddContainer(ObjectId, AddMode),
    Browse(ObjectId, u32, oneshot::Sender<Result<Page, LibraryError>>),
}

/// What the tasks of the driver send back.
#[derive(Debug)]
enum Event {
    Input(Input),
    /// The result of a job in the line, and the number of that line.
    Arrived(u64, Vec<Input>),
}

/// Something to add to the queue.
#[derive(Debug)]
enum Job {
    Container(ObjectId, AddMode),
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
    /// The number of the line. A clear starts a new one, and then the results
    /// of the old one have no use.
    line_number: u64,
    /// How many jobs are in the line.
    adding: usize,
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
        let first = snapshot(&state, start.into_std(), 0);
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
            line_number: 0,
            adding: 0,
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
                    self.line_number += 1;
                    self.adding = 0;
                }
                self.step(Input::Command(command));
            }
            Message::AddContainer(container, mode) => {
                self.enqueue(Job::Container(container, mode));
            }
            Message::Browse(container, start, reply) => {
                let library = Arc::clone(&self.library);
                tokio::spawn(async move {
                    // The frontend may not want it any more.
                    let _ = reply.send(library.page(&container, start).await);
                });
            }
        }
    }

    fn enqueue(&mut self, job: Job) {
        self.adding += 1;
        // The other end lives as long as the runtime.
        let _ = self.line.send((self.line_number, job));
        self.publish();
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Input(input) => self.step(input),
            Event::Arrived(line, inputs) if line == self.line_number => {
                self.adding = self.adding.saturating_sub(1);
                for input in inputs {
                    self.step(input);
                }
            }
            Event::Arrived(..) => {}
        }
    }

    fn step(&mut self, input: Input) {
        if input != Input::Tick {
            log::debug!("input: {}", describe(&input));
        }
        let (state, effects) = step(self.state.clone(), self.start.elapsed(), input);
        self.state = state;
        for effect in effects {
            self.run_effect(effect);
        }
        self.pace.send_replace(self.state.pace());
        self.publish();
    }

    fn publish(&self) {
        let new = snapshot(&self.state, self.start.into_std(), self.adding);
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
    mut jobs: mpsc::UnboundedReceiver<(u64, Job)>,
    events: mpsc::UnboundedSender<Event>,
) {
    while let Some((line, job)) = jobs.recv().await {
        let inputs = match job {
            Job::Container(container, mode) => add_listing(mode, library.all(&container).await),
            Job::Tracks(command) => vec![Input::Command(command)],
        };
        if events.send(Event::Arrived(line, inputs)).is_err() {
            return;
        }
    }
}

/// What a container means for the player.
fn add_listing(mode: AddMode, listing: Result<Listing, LibraryError>) -> Vec<Input> {
    let listing = match listing {
        Ok(listing) => listing,
        Err(error) => return vec![Input::Problem(PlayerError::Library(error))],
    };
    // A track that the amp cannot get, and a container inside this one, are
    // left out.
    let tracks: Vec<Track> = listing
        .objects
        .into_iter()
        .filter_map(|object| match object {
            Object::Item(item) => Track::new(item).ok(),
            Object::Container(_) => None,
        })
        .collect();
    if tracks.is_empty() {
        return vec![Input::Problem(PlayerError::NothingToAdd)];
    }
    let command = match mode {
        AddMode::Append => Command::Add(tracks),
        AddMode::Next => Command::AddNext(tracks),
        AddMode::Replace => Command::Replace(tracks),
    };
    let mut inputs = vec![Input::Command(command)];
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
        input => format!("{input:?}"),
    }
}
