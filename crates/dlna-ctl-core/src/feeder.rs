//! Gets tracks from the media server, joins them, and sends them to the amp.
//!
//! One feeder serves one stream. It sends only what the amp [needs](needs_more)
//! soon, and asks for the next track when it sent one.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use dlna_ctl_upnp::address::AddressPolicy;
use dlna_ctl_upnp::flac::FlacError;
use dlna_ctl_upnp::flac_joiner::Joiner;
use dlna_ctl_upnp::flac_track::{FlacTrack, FlacTrackError};
use dlna_ctl_upnp::stream_server::{OpenError, StreamServer};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep};

use crate::pacing::{Pace, Progress, Sent, needs_more};
use crate::player::News;
use crate::queue::Entry;
use crate::stream::{Place, Segment, Unfit};

/// How often to look whether the amp needs more, or opened the stream.
const LOOK_AGAIN: Duration = Duration::from_millis(100);

/// A fixed port can still belong to the stream before this one.
const PORT_TRIES: u32 = 10;

/// One stream. Drop this to end it and to close its port.
#[derive(Debug)]
pub(crate) struct Feeder {
    task: JoinHandle<()>,
    answers: mpsc::UnboundedSender<Option<Entry>>,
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
        let (answers, next) = mpsc::unbounded_channel();
        let port_closes = Arc::new(Notify::new());
        let closes = Arc::clone(&port_closes);
        let task = tokio::spawn(async move {
            let server = match open(&surroundings).await {
                Ok(server) => server,
                Err(error) => return tell(News::PortFailed(error)),
            };
            tell(News::Ready(server.url().clone()));
            tokio::join!(
                feed(place, &server, &surroundings, next, &tell),
                watch_port(&server, &closes, &tell),
            );
        });
        Self {
            task,
            answers,
            port_closes,
        }
    }

    /// The answer to [`News::TrackSent`].
    pub(crate) fn append(&self, next: Option<Entry>) {
        // If the feeder is gone, it already said why.
        let _ = self.answers.send(next);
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

async fn open(surroundings: &Surroundings) -> Result<StreamServer, OpenError> {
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

async fn feed(
    place: Place,
    server: &StreamServer,
    surroundings: &Surroundings,
    mut next: mpsc::UnboundedReceiver<Option<Entry>>,
    tell: &impl Fn(News),
) {
    let mut stream = Joined {
        server,
        surroundings,
        joiner: None,
        sent: Sent::default(),
        opened_at: Instant::now(),
    };
    let mut place = place;
    let reason = loop {
        if let Err(reason) = stream.add_track(&place, tell).await {
            break reason;
        }
        tell(News::TrackSent(stream.length()));
        match next.recv().await {
            Some(Some(entry)) => {
                place = Place {
                    entry,
                    position: Duration::ZERO,
                };
            }
            _ => break End::Complete,
        }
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

struct Joined<'a> {
    server: &'a StreamServer,
    surroundings: &'a Surroundings,
    /// Missing until the first frame gives the format.
    joiner: Option<Joiner>,
    sent: Sent,
    opened_at: Instant,
}

impl Joined<'_> {
    /// How much audio was sent.
    fn length(&self) -> Duration {
        self.joiner.as_ref().map_or(Duration::ZERO, |joiner| {
            joiner.format().duration(joiner.samples())
        })
    }

    async fn add_track(&mut self, place: &Place, tell: &impl Fn(News)) -> Result<(), End> {
        let entry = &place.entry;
        let failed = |error| match error {
            FlacTrackError::Flac(FlacError::NotFlac) => {
                End::DoesNotFit(entry.clone(), Unfit::NotFlac)
            }
            error => End::Failed(entry.clone(), error),
        };
        let other_format = || End::DoesNotFit(entry.clone(), Unfit::OtherFormat);

        let url = entry.track.resource.url.clone();
        let mut track = FlacTrack::open(url, place.position).await.map_err(failed)?;
        let mut is_started = false;
        loop {
            let position = track.position();
            let Some(frame) = track.next_frame().await.map_err(failed)? else {
                // After a seek, the place can be past the end.
                let has_audio = is_started || !place.position.is_zero();
                return if has_audio {
                    Ok(())
                } else {
                    Err(failed(FlacError::Truncated.into()))
                };
            };
            let format = frame.format();
            let joiner = self.joiner.get_or_insert_with(|| {
                let joiner = Joiner::new(format);
                self.server.send(joiner.header());
                joiner
            });
            let audio = joiner.add(&frame).map_err(|_| other_format())?;
            if !is_started {
                is_started = true;
                let before = joiner.samples() - u64::from(frame.samples());
                tell(News::TrackStarted(Segment {
                    entry: entry.clone(),
                    start: format.duration(before),
                    offset: format.duration(position),
                }));
            }
            self.wait_until_needed(format.sample_rate).await;
            self.sent.add(self.length(), audio.len());
            self.server.send(audio);
        }
    }

    async fn wait_until_needed(&mut self, sample_rate: u32) {
        loop {
            let pace = *self.surroundings.pace.borrow();
            let now = self.surroundings.start.elapsed();
            let estimate = |sound: Progress| sound.estimate(now);
            let ahead = self.sent.ahead(pace.sound.map_or(Duration::ZERO, estimate));
            if needs_more(ahead, sample_rate, pace, self.opened_at.elapsed()) {
                return;
            }
            sleep(LOOK_AGAIN).await;
        }
    }
}
