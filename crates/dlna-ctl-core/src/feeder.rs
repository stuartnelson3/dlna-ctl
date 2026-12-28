//! Gets tracks from the media server, joins them, and sends them to the amp.
//!
//! One feeder serves one stream. It sends only what the amp [needs](needs_more)
//! soon, and asks for the next track when it sent one.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use dlna_ctl_upnp::address::AddressPolicy;
use dlna_ctl_upnp::flac::{FlacError, Frame};
use dlna_ctl_upnp::flac_joiner::Joiner;
use dlna_ctl_upnp::flac_track::{FlacTrack, FlacTrackError};
use dlna_ctl_upnp::stream_server::{OpenError, StreamServer};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep};

use crate::pacing::{Ahead, Pace, Progress, Sent, needs_more};
use crate::player::News;
use crate::queue::Entry;
use crate::stream::{Place, Segment, Unfit};

/// How often to look whether the amp needs more, or opened the stream.
const LOOK_AGAIN: Duration = Duration::from_millis(100);

/// A fixed port can still belong to the stream before this one.
const PORT_TRIES: u32 = 10;

/// The longest wait for a change inside a stream. The amp needs 4 to 7 s for a
/// new one, and that time is silent.
const LONGEST_WAIT: Duration = Duration::from_secs(7);

/// What the player wants from a feeder.
#[derive(Debug)]
enum Order {
    /// The answer to [`News::TrackSent`].
    Append(Option<Entry>),
    /// Go on at this place, and not with the rest of the track.
    GoOn(u64, Place),
}

/// One stream. Drop this to end it and to close its port.
#[derive(Debug)]
pub(crate) struct Feeder {
    task: JoinHandle<()>,
    orders: mpsc::UnboundedSender<Order>,
    port_closes: Arc<Notify>,
}

/// What a feeder needs from outside.
#[derive(Debug, Clone)]
pub(crate) struct Surroundings {
    pub(crate) amp: Ipv4Addr,
    pub(crate) port: Option<u16>,
    pub(crate) policy: AddressPolicy,
    /// The start of the time in `pace`.
    pub(crate) start: Instant,
    pub(crate) pace: watch::Receiver<Pace>,
}

impl Feeder {
    /// Starts a stream at `place`. `tell` gets the news.
    pub(crate) fn spawn(
        place: Place,
        surroundings: Surroundings,
        tell: impl Fn(News) + Send + Sync + 'static,
    ) -> Self {
        let (orders, incoming) = mpsc::unbounded_channel();
        let port_closes = Arc::new(Notify::new());
        let closes = Arc::clone(&port_closes);
        let task = tokio::spawn(async move {
            let server = match open_port(&surroundings).await {
                Ok(server) => server,
                Err(error) => return tell(News::PortFailed(error)),
            };
            tokio::join!(
                feed(place, &server, &surroundings, incoming, &tell),
                watch_port(&server, &closes, &tell),
            );
        });
        Self {
            task,
            orders,
            port_closes,
        }
    }

    /// The answer to [`News::TrackSent`].
    pub(crate) fn append(&self, next: Option<Entry>) {
        // If the feeder is gone, it already said why.
        let _ = self.orders.send(Order::Append(next));
    }

    /// The answer is [`News::WentOn`] or [`News::CannotGoOn`].
    pub(crate) fn go_on(&self, number: u64, place: Place) {
        let _ = self.orders.send(Order::GoOn(number, place));
    }

    pub(crate) fn close_port(&self) {
        self.port_closes.notify_one();
    }
}

impl Drop for Feeder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn open_port(surroundings: &Surroundings) -> Result<StreamServer, OpenError> {
    let Surroundings {
        amp, port, policy, ..
    } = *surroundings;
    let mut tries = 1;
    loop {
        match StreamServer::open(amp, port, policy).await {
            Err(OpenError::Io(std::io::ErrorKind::AddrInUse)) if tries < PORT_TRIES => {
                tries += 1;
                sleep(LOOK_AGAIN).await;
            }
            result => return result,
        }
    }
}

/// Tells when the amp opens the stream, and closes the port. It does not end,
/// because the amp can still need the audio.
async fn watch_port(server: &StreamServer, closes: &Notify, tell: &impl Fn(News)) {
    while !server.was_opened() {
        sleep(LOOK_AGAIN).await;
    }
    tell(News::Opened);
    closes.notified().await;
    server.close_port();
    std::future::pending().await
}

/// Why the stream has no more audio.
enum End {
    /// The last track was sent.
    Complete,
    DoesNotFit(Entry, Unfit),
    Failed(Entry, FlacTrackError),
}

impl End {
    fn failed(entry: &Entry, error: FlacTrackError) -> Self {
        match error {
            FlacTrackError::Flac(FlacError::NotFlac) => {
                Self::DoesNotFit(entry.clone(), Unfit::NotFlac)
            }
            error => Self::Failed(entry.clone(), error),
        }
    }
}

/// A track with its first frame, so its format is known.
struct Opened {
    entry: Entry,
    track: Box<FlacTrack>,
    /// The number of the first sample of `frame`.
    position: u64,
    frame: Frame,
}

/// The answer to the order with this number.
struct Change {
    number: u64,
    opened: Opened,
}

/// What the stream goes on with.
enum Next {
    Track(Place),
    Change(Change),
}

/// `None` if the place is past the end of the track.
async fn open_track(place: &Place) -> Result<Option<Opened>, FlacTrackError> {
    let url = place.entry.track.resource.url.clone();
    let mut track = FlacTrack::open(url, place.position).await?;
    let position = track.position();
    match track.next_frame().await? {
        Some(frame) => Ok(Some(Opened {
            entry: place.entry.clone(),
            track: Box::new(track),
            position,
            frame,
        })),
        None if place.position.is_zero() => Err(FlacError::Truncated.into()),
        None => Ok(None),
    }
}

async fn feed(
    place: Place,
    server: &StreamServer,
    surroundings: &Surroundings,
    orders: mpsc::UnboundedReceiver<Order>,
    tell: &impl Fn(News),
) {
    let mut stream = Joined {
        server,
        surroundings,
        tell,
        orders,
        opening: JoinSet::new(),
        joiner: None,
        sent: Sent::default(),
        opened_at: Instant::now(),
    };
    let mut next = Next::Track(place);
    let reason = loop {
        let result = match next {
            Next::Track(place) => stream.add_track(&place).await,
            Next::Change(change) => stream.send_track(change.opened, Some(change.number)).await,
        };
        next = match result {
            Ok(Some(change)) => Next::Change(change),
            Ok(None) => {
                tell(News::TrackSent(stream.length()));
                match stream.wait_for_next().await {
                    Some(next) => next,
                    None => break End::Complete,
                }
            }
            // The user wants to hear something else anyway.
            Err(reason) => match stream.wait_for_change().await {
                Some(change) => Next::Change(change),
                None => break reason,
            },
        };
    };
    server.end();
    let end = stream.length();
    match reason {
        End::Complete => {}
        End::DoesNotFit(entry, reason) => tell(News::DoesNotFit {
            entry: entry.id,
            reason,
            end,
        }),
        End::Failed(entry, error) => tell(News::TrackFailed { entry, error, end }),
    }
}

struct Joined<'a, Tell> {
    server: &'a StreamServer,
    surroundings: &'a Surroundings,
    tell: &'a Tell,
    orders: mpsc::UnboundedReceiver<Order>,
    /// Opens the track of the last [`Order::GoOn`], while the old one still
    /// flows. It has at most one task.
    opening: JoinSet<(u64, Option<Opened>)>,
    /// Missing until the first frame gives the format. From then on, the amp
    /// can ask for the stream.
    joiner: Option<Joiner>,
    sent: Sent,
    opened_at: Instant,
}

impl<Tell: Fn(News)> Joined<'_, Tell> {
    /// How much audio was sent.
    fn length(&self) -> Duration {
        self.joiner.as_ref().map_or(Duration::ZERO, |joiner| {
            joiner.format().duration(joiner.samples())
        })
    }

    async fn add_track(&mut self, place: &Place) -> Result<Option<Change>, End> {
        match open_track(place).await {
            Ok(Some(opened)) => self.send_track(opened, None).await,
            Ok(None) => Ok(None),
            Err(error) => Err(End::failed(&place.entry, error)),
        }
    }

    /// Sends the track to its end, or until a change is ready. `number` is the
    /// order that this track answers.
    async fn send_track(
        &mut self,
        opened: Opened,
        number: Option<u64>,
    ) -> Result<Option<Change>, End> {
        let Opened {
            entry,
            mut track,
            position,
            mut frame,
        } = opened;
        let other_format = || End::DoesNotFit(entry.clone(), Unfit::OtherFormat);

        let format = frame.format();
        let joiner = self.joiner.take().unwrap_or_else(|| {
            let joiner = Joiner::new(format);
            self.server.send(joiner.header());
            self.opened_at = Instant::now();
            (self.tell)(News::Ready(self.server.url().clone()));
            joiner
        });
        let start = joiner.format().duration(joiner.samples());
        let fits = joiner.format() == format;
        self.joiner = Some(joiner);
        if !fits {
            return Err(other_format());
        }
        let segment = Segment {
            entry: entry.clone(),
            start,
            offset: format.duration(position),
        };
        (self.tell)(match number {
            Some(number) => News::WentOn { number, segment },
            None => News::TrackStarted(segment),
        });
        loop {
            if let Some(change) = self.wait_until_needed(format.sample_rate).await {
                return Ok(Some(change));
            }
            let audio = match &mut self.joiner {
                Some(joiner) => joiner.add(&frame).map_err(|_| other_format())?,
                None => return Err(other_format()),
            };
            self.sent.add(self.length(), audio.len());
            self.server.send(audio);
            let next = track.next_frame().await;
            match next.map_err(|error| End::failed(&entry, error))? {
                Some(next) => frame = next,
                None => return Ok(None),
            }
        }
    }

    /// What the amp still has.
    fn ahead(&mut self) -> Ahead {
        let pace = *self.surroundings.pace.borrow();
        let now = self.surroundings.start.elapsed();
        let estimate = |sound: Progress| sound.estimate(now);
        self.sent.ahead(pace.sound.map_or(Duration::ZERO, estimate))
    }

    /// Waits until the amp needs more, or until a change is ready.
    async fn wait_until_needed(&mut self, sample_rate: u32) -> Option<Change> {
        loop {
            while let Ok(order) = self.orders.try_recv() {
                match order {
                    Order::GoOn(number, place) => self.go_on(number, place),
                    // Only the end of a track asks for this.
                    Order::Append(_) => {}
                }
            }
            if let Some(Ok((number, opened))) = self.opening.try_join_next()
                && let Some(change) = self.check(number, opened)
            {
                return Some(change);
            }
            let pace = *self.surroundings.pace.borrow();
            let ahead = self.ahead();
            if needs_more(ahead, sample_rate, pace, self.opened_at.elapsed()) {
                return None;
            }
            sleep(LOOK_AGAIN).await;
        }
    }

    /// Starts to open another track. A newer order takes the place of an old
    /// one.
    fn go_on(&mut self, number: u64, place: Place) {
        self.opening = JoinSet::new();
        // The amp plays all that it has before it gets there.
        if self.ahead().time > LONGEST_WAIT {
            return (self.tell)(News::CannotGoOn(number));
        }
        self.opening.spawn(async move {
            let opened = open_track(&place).await;
            (number, opened.ok().flatten())
        });
    }

    /// Whether the track that was opened fits into the stream.
    fn check(&self, number: u64, opened: Option<Opened>) -> Option<Change> {
        let format = self.joiner.as_ref().map(Joiner::format);
        let opened = opened.filter(|opened| Some(opened.frame.format()) == format);
        if opened.is_none() {
            (self.tell)(News::CannotGoOn(number));
        }
        opened.map(|opened| Change { number, opened })
    }

    /// Waits for the change that is on its way, if there is one.
    async fn wait_for_change(&mut self) -> Option<Change> {
        while let Ok(order) = self.orders.try_recv() {
            if let Order::GoOn(number, place) = order {
                self.go_on(number, place);
            }
        }
        let (number, opened) = self.opening.join_next().await?.ok()?;
        self.check(number, opened)
    }

    /// Waits for what follows a track that was sent. `None` is the end.
    async fn wait_for_next(&mut self) -> Option<Next> {
        loop {
            tokio::select! {
                order = self.orders.recv() => match order? {
                    Order::Append(entry) => {
                        return entry.map(|entry| {
                            Next::Track(Place {
                                entry,
                                position: Duration::ZERO,
                            })
                        });
                    }
                    Order::GoOn(number, place) => self.go_on(number, place),
                },
                Some(Ok((number, opened))) = self.opening.join_next() => {
                    if let Some(change) = self.check(number, opened) {
                        return Some(Next::Change(change));
                    }
                }
            }
        }
    }
}
