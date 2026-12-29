//! The side of the player: answers a client over any stream.
//!
//! It is a frontend with a [`Handle`], like the terminal. `dlna-ctl-protocol`
//! says what the messages mean.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use dlna_ctl_core::controller::{self, AddError, Handle};
use dlna_ctl_core::library::LibraryError;
use dlna_ctl_core::protocol as upnp;
use dlna_ctl_core::queue;
use dlna_ctl_core::snapshot::Snapshot;
use dlna_ctl_protocol::{
    AddMode, Answer, Ask, Command, Failure, HELLO_LIMIT, HelloError, LineReader, MAX_TO_CLIENT,
    MAX_TO_PLAYER, PROTOCOL, PlayerHello, Queue, Reply, SIGN_OF_LIFE, State, Text, ToClient,
    ToPlayer, decode, encode, read_hello, write_line,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot::Receiver;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant as Moment, sleep_until, timeout};

use crate::{convert, text};

/// How many requests for the library can be in progress for one client.
const MAX_LIBRARY: usize = 8;
/// How many commands can wait for their reply to one client. The next one
/// waits in the socket, which is short, because no command needs the library.
const MAX_COMMANDS: usize = 64;
/// How many additions can wait. The player does one after the other, so this
/// is more than for the library. A slow media server must not hold up a pause,
/// so the next one gets an error.
const MAX_ADDITIONS: usize = 64;
/// How long to wait for the amp to confirm a volume.
const VOLUME_LIMIT: Duration = Duration::from_secs(1);

const ENDED: &str = "the player ended";
/// For `dlna-ctl` up to version 0.4.0. It sends the words of its command line,
/// and prints a text after a line with `error`.
const FOR_AN_OLD_CLIENT: &[u8] = b"error\n\
    this dlna-ctl is older than the one that runs. Install the new version here too\n";

/// Answers clients. To clone it is cheap, and each client gets a clone.
#[derive(Debug, Clone)]
pub struct Service {
    handle: Handle,
    hello: Arc<PlayerHello>,
    queues: Arc<Mutex<Queues>>,
}

/// The newest queue as a line, for all clients.
#[derive(Debug)]
struct Queues {
    entries: Arc<Vec<queue::Entry>>,
    revision: u64,
    line: Arc<Vec<u8>>,
}

/// What a client gets next.
enum Outgoing {
    /// The newest state, also if it changed after the request.
    State {
        number: u64,
        kind: Kind,
    },
    Answer(Reply),
    /// The last message.
    Refused(&'static str),
}

/// What a request for a state is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The client does not need the queue.
    Command,
    Once,
    Watch,
}

/// A message, and its place among those that can wait.
type Mail = (Outgoing, Option<OwnedSemaphorePermit>);

impl Service {
    /// The name of this run is random. `media_server` is for the covers.
    pub fn new(handle: Handle, media_server: Ipv4Addr) -> io::Result<Self> {
        let hello = PlayerHello {
            protocol: PROTOCOL,
            version: Text::new(env!("CARGO_PKG_VERSION")),
            // Each `RandomState` has its own random keys.
            run: format!("{:016x}", RandomState::new().build_hasher().finish()),
            media_server,
        };
        let entries = Arc::clone(&handle.snapshot().queue);
        let queues = Queues {
            line: Arc::new(queue_line(0, &entries)?),
            entries,
            revision: 0,
        };
        Ok(Self {
            handle,
            hello: Arc::new(hello),
            queues: Arc::new(Mutex::new(queues)),
        })
    }

    /// Waits for the end of the player.
    pub async fn ended(&self) {
        let mut changes = self.handle.subscribe();
        while changes.changed().await.is_ok() {}
    }

    /// Talks to one client until one side ends the connection.
    pub async fn talk<S: AsyncRead + AsyncWrite>(&self, stream: S) -> io::Result<()> {
        let (input, mut output) = tokio::io::split(stream);
        let mut reader = LineReader::new(input, MAX_TO_PLAYER);
        let first = timeout(HELLO_LIMIT, reader.next()).await?;
        let hello = match &first {
            Ok(Some(line)) => read_hello::<ToPlayer>(line),
            Ok(None) => return Ok(()),
            Err(_) => Err(HelloError::NotValid),
        };
        match hello {
            // The client sees the other number, and says it to its user.
            Ok(ToPlayer::Hello(_)) | Err(HelloError::OtherProtocol { .. }) => {
                let hello = ToClient::Hello(PlayerHello::clone(&self.hello));
                write_line(&mut output, &encode(&hello)?).await?;
            }
            Ok(ToPlayer::Request(_)) | Err(HelloError::NotValid) => {
                let start = match &first {
                    Ok(Some(line)) => line.first(),
                    _ => reader.buffered().first(),
                };
                if start.is_some_and(|byte| *byte != b'{') {
                    return write_line(&mut output, FOR_AN_OLD_CLIENT).await;
                }
                let refused = ToClient::Refused(Text::new("the first message must be a hello"));
                return write_line(&mut output, &encode(&refused)?).await;
            }
        }
        if hello.is_err() {
            return Ok(());
        }

        let (mail, outbox) = mpsc::unbounded_channel();
        let mut writing = std::pin::pin!(self.write(output, outbox));
        let result = tokio::select! {
            result = &mut writing => return result,
            result = self.read(reader, mail.clone()) => result,
        };
        if let Err(reason) = result {
            let _ = mail.send((Outgoing::Refused(reason), None));
        }
        // The client can close its side first. It still gets its replies.
        drop(mail);
        writing.await
    }

    /// Starts each request in the order of arrival. The error is for the
    /// client.
    async fn read<R: AsyncRead + Unpin>(
        &self,
        mut reader: LineReader<R>,
        mail: mpsc::UnboundedSender<Mail>,
    ) -> Result<(), &'static str> {
        let library = Arc::new(Semaphore::new(MAX_LIBRARY));
        let additions = Arc::new(Semaphore::new(MAX_ADDITIONS));
        let commands = Arc::new(Semaphore::new(MAX_COMMANDS));
        // These end with the connection.
        let mut jobs = JoinSet::new();
        loop {
            let line = match reader.next().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    return Err("the message is too long");
                }
                // Nobody is there any more.
                Err(_) => break,
            };
            while jobs.try_join_next().is_some() {}
            let Ok(ToPlayer::Request(request)) = decode(&line) else {
                return Err("the message is not a request");
            };
            let number = request.number;
            let now = |places: &Arc<Semaphore>, error| {
                let place = Arc::clone(places).try_acquire_owned();
                place.map_err(|_| convert::failure(error))
            };
            let place = match &request.ask {
                Ask::Browse { .. } | Ask::List { .. } | Ask::Search { .. } => {
                    now(&library, "too many requests for the library at once")
                }
                Ask::Add { mode, .. } if *mode != AddMode::Replace => {
                    now(&additions, "too many additions wait for the media server")
                }
                // A replace ends all additions before it, so only one waits.
                Ask::Add { .. } | Ask::Command(_) | Ask::State | Ask::Watch => {
                    let place = Arc::clone(&commands).acquire_owned().await;
                    place.map_err(|_| convert::failure(ENDED))
                }
            };
            let checked = request.ask.check().map_err(convert::failure);
            let (place, checked) = match place {
                Ok(place) => (Some(place), checked),
                Err(failure) => (None, checked.and(Err(failure))),
            };
            // This part runs here, so that the player gets it in this order.
            let work = checked.and_then(|()| self.begin(request.ask));
            let mail = mail.clone();
            jobs.spawn(async move {
                let outgoing = match work {
                    Ok(work) => work.finish(number).await,
                    Err(failure) => failed(number, failure),
                };
                let _ = mail.send((outgoing, place));
            });
        }
        while jobs.join_next().await.is_some() {}
        Ok(())
    }

    /// Hands the request to the player.
    fn begin(&self, ask: Ask) -> Result<Work, Failure> {
        let handle = &self.handle;
        Ok(match ask {
            Ask::Command(command) => {
                let is_volume = matches!(
                    command,
                    Command::VolumeUp | Command::VolumeDown | Command::VolumeTowards(_)
                );
                let now = handle.snapshot();
                handle.send(convert::command(&command, &self.hello.run, &now)?);
                Work::Command {
                    settled: handle.settled(),
                    changes: is_volume.then(|| (handle.subscribe(), now.volume)),
                }
            }
            Ask::State => Work::State(Kind::Once),
            Ask::Watch => Work::State(Kind::Watch),
            Ask::Add { ids, mode } => {
                let ids = ids.iter().map(id).collect();
                let added = handle.add_objects(ids, convert::add_mode(mode));
                Work::Add {
                    added,
                    handle: handle.clone(),
                }
            }
            Ask::Browse { container, start } => Work::Page(handle.browse(id(&container), start)),
            Ask::List { container } => Work::List(handle.list(id(&container))),
            Ask::Search { words } => Work::Search(handle.search(words)),
        })
    }

    /// Sends the mail, and the changes to a client that watches. No code but
    /// this writes.
    async fn write<W: AsyncWrite + Unpin>(
        &self,
        mut output: W,
        mut outbox: mpsc::UnboundedReceiver<Mail>,
    ) -> io::Result<()> {
        let mut changes = self.handle.subscribe();
        let mut has_queue = None;
        let mut is_watching = false;
        let mut sign_of_life = Moment::now() + SIGN_OF_LIFE;
        loop {
            // A slow client misses the changes during a write, because only
            // the newest state counts.
            let (outgoing, _place) = tokio::select! {
                mail = outbox.recv() => match mail {
                    Some((outgoing, place)) => (Some(outgoing), place),
                    None => return Ok(()),
                },
                change = changes.changed() => match change {
                    Ok(()) if is_watching => (None, None),
                    Ok(()) => continue,
                    // The player ended.
                    Err(_) => return Ok(()),
                },
                () = sleep_until(sign_of_life), if is_watching => (None, None),
            };
            let (number, kind) = match outgoing {
                Some(Outgoing::State { number, kind }) => (Some(number), kind),
                None => (None, Kind::Watch),
                Some(Outgoing::Answer(reply)) => {
                    write_line(&mut output, &reply_line(reply)?).await?;
                    continue;
                }
                Some(Outgoing::Refused(reason)) => {
                    let refused = ToClient::Refused(Text::new(reason));
                    return write_line(&mut output, &encode(&refused)?).await;
                }
            };
            changes.mark_unchanged();
            let (state, queue) = self.now()?;
            if kind != Kind::Command && has_queue != Some(state.queue) {
                has_queue = Some(state.queue);
                write_line(&mut output, &queue).await?;
            }
            let state = Box::new(state);
            let message = match number {
                Some(number) => ToClient::Reply(Reply {
                    number,
                    answer: Answer::State(state),
                }),
                None => ToClient::State(state),
            };
            write_line(&mut output, &encode(&message)?).await?;
            if kind == Kind::Watch {
                is_watching = true;
                sign_of_life = Moment::now() + SIGN_OF_LIFE;
            }
        }
    }

    /// The newest state, and the line with its queue.
    fn now(&self) -> io::Result<(State, Arc<Vec<u8>>)> {
        let mut queues = self.queues.lock().unwrap_or_else(PoisonError::into_inner);
        // The lock is there first, so that no client can go back to a queue
        // that is older than the newest number.
        let now = self.handle.snapshot();
        if !Arc::ptr_eq(&queues.entries, &now.queue) {
            let revision = queues.revision + 1;
            *queues = Queues {
                line: Arc::new(queue_line(revision, &now.queue)?),
                entries: Arc::clone(&now.queue),
                revision,
            };
        }
        let state = convert::state(&now, queues.revision, Instant::now());
        Ok((state, Arc::clone(&queues.line)))
    }
}

fn queue_line(revision: u64, entries: &[queue::Entry]) -> io::Result<Vec<u8>> {
    encode(&ToClient::Queue(Queue {
        revision,
        entries: entries.iter().map(convert::entry).collect(),
    }))
}

/// A client refuses a line that is too long, so it gets another reply.
fn reply_line(reply: Reply) -> io::Result<Vec<u8>> {
    let number = reply.number;
    let line = encode(&ToClient::Reply(reply))?;
    if line.len() <= MAX_TO_CLIENT {
        return Ok(line);
    }
    let answer = Answer::Failed(convert::failure("the reply is too large"));
    encode(&ToClient::Reply(Reply { number, answer }))
}

fn id(id: &dlna_ctl_protocol::ObjectId) -> dlna_ctl_core::protocol::ObjectId {
    dlna_ctl_core::protocol::ObjectId::new(id.as_str())
}

fn failed(number: u64, failure: Failure) -> Outgoing {
    let answer = Answer::Failed(failure);
    Outgoing::Answer(Reply { number, answer })
}

/// A request that the player has, and that is not done yet.
enum Work {
    Command {
        settled: Receiver<Arc<Snapshot>>,
        /// For a change of the volume, and the volume before it.
        changes: Option<(watch::Receiver<Arc<Snapshot>>, Option<u16>)>,
    },
    State(Kind),
    Add {
        added: Receiver<Result<controller::Added, AddError>>,
        handle: Handle,
    },
    Page(Receiver<Result<upnp::Page, LibraryError>>),
    List(Receiver<Result<upnp::Listing, LibraryError>>),
    Search(Receiver<Result<upnp::Listing, LibraryError>>),
}

impl Work {
    async fn finish(self, number: u64) -> Outgoing {
        let answer = match self {
            Self::State(kind) => return Outgoing::State { number, kind },
            Self::Command { settled, changes } => match command(settled, changes).await {
                Ok(()) => {
                    let kind = Kind::Command;
                    return Outgoing::State { number, kind };
                }
                Err(failure) => Err(failure),
            },
            Self::Add { added, handle } => match added.await {
                Ok(Ok(added)) => Ok(Answer::Added(convert::added(added))),
                Ok(Err(error)) => Err(convert::add_failure(&error)),
                Err(_) if handle.settled().await.is_err() => Err(convert::failure(ENDED)),
                Err(_) => Err(convert::failure(
                    "nothing was added: the queue was cleared or replaced before that",
                )),
            },
            Self::Page(page) => library(page, text::library_error)
                .await
                .map(|page| Answer::Page(convert::page(&page))),
            Self::List(list) => library(list, text::library_error)
                .await
                .map(|list| Answer::Listing(convert::listing(&list))),
            Self::Search(found) => library(found, text::search_error)
                .await
                .map(|found| Answer::Listing(convert::listing(&found))),
        };
        match answer {
            Ok(answer) => Outgoing::Answer(Reply { number, answer }),
            Err(failure) => failed(number, failure),
        }
    }
}

async fn library<T>(
    reply: Receiver<Result<T, LibraryError>>,
    text: fn(&LibraryError) -> String,
) -> Result<T, Failure> {
    match reply.await {
        Ok(result) => result.map_err(|error| convert::failure(&text(&error))),
        Err(_) => Err(convert::failure(ENDED)),
    }
}

/// Waits until the player handled the command.
async fn command(
    settled: Receiver<Arc<Snapshot>>,
    changes: Option<(watch::Receiver<Arc<Snapshot>>, Option<u16>)>,
) -> Result<(), Failure> {
    let ended = |()| convert::failure(ENDED);
    let now = settled.await.map_err(|_| ended(()))?;
    let error = |now: &Snapshot| {
        let error = now.error.as_ref()?;
        Some(convert::failure(&text::player_error(error)))
    };
    if let Some(error) = error(&now) {
        return Err(error);
    }
    let Some((mut changes, before)) = changes else {
        return Ok(());
    };
    // The amp says what the volume is now. At a limit, nothing changes.
    let change = changes.wait_for(|now| now.volume != before || now.error.is_some());
    match timeout(VOLUME_LIMIT, change).await {
        Ok(Ok(now)) => error(&now).map_or(Ok(()), Err),
        Ok(Err(_)) => Err(ended(())),
        Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use dlna_ctl_core::config::Config;
    use dlna_ctl_core::controller::Controller;
    use dlna_ctl_core::player;
    use dlna_ctl_core::protocol::{AddressPolicy, HttpUrl};
    use dlna_ctl_core::queue::Track;
    use dlna_ctl_protocol::{
        AskError, Client, ConnectError, EntryRef, Lost, ObjectId, Playback, WRITE_LIMIT,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

    use super::*;
    use crate::test_support::item;

    /// A player whose media server takes each connection and says nothing.
    /// There is no amp.
    struct Player {
        service: Service,
        controller: Controller,
        _media_server: TcpListener,
    }

    impl Player {
        fn new() -> Self {
            let policy = AddressPolicy::PrivateLanAndLoopback;
            let url = |port| HttpUrl::parse(&format!("http://127.0.0.1:{port}/"), policy).unwrap();
            let media_server = TcpListener::bind("127.0.0.1:0").unwrap();
            let server = url(media_server.local_addr().unwrap().port());
            let settings = Config::default().check(policy).unwrap();
            let host = server.host();
            let controller = Controller::spawn(server, url(9), &settings).unwrap();
            Self {
                service: Service::new(controller.handle(), host).unwrap(),
                controller,
                _media_server: media_server,
            }
        }

        /// The other side of a new connection.
        fn stream(&self) -> DuplexStream {
            let (ours, theirs) = tokio::io::duplex(1024);
            let service = self.service.clone();
            tokio::spawn(async move { service.talk(ours).await });
            theirs
        }

        async fn client(&self) -> Client {
            Client::connect(self.stream(), "0.5.0").await.unwrap()
        }

        async fn add(&self, titles: &[&str]) {
            let tracks = titles.iter().map(|title| Track::new(item(title)).unwrap());
            let handle = self.controller.handle();
            handle.send(player::Command::Add(tracks.collect()));
            handle.settled().await.unwrap();
        }
    }

    fn list() -> Ask {
        Ask::List {
            container: ObjectId::root(),
        }
    }

    fn failure(error: Result<Answer, AskError>) -> String {
        match error {
            Err(AskError::Failed(failure)) => failure.text.to_string(),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn each_run_has_another_name() {
        let (one, two) = (Player::new(), Player::new());
        let hello = one.client().await.hello().clone();
        assert_eq!(hello.media_server, Ipv4Addr::LOCALHOST);
        assert_eq!(hello.version.as_str(), env!("CARGO_PKG_VERSION"));
        assert_eq!(one.client().await.hello(), &hello);
        assert_ne!(two.client().await.hello().run, hello.run);
    }

    #[tokio::test]
    async fn a_command_gets_the_state_after_it() {
        let player = Player::new();
        player.add(&["one", "two"]).await;
        let client = player.client().await;
        let run = client.hello().run.clone();
        let view = client.view().await.unwrap();
        let titles = view.queue.entries.iter().map(|entry| entry.title.as_str());
        assert_eq!(titles.collect::<Vec<_>>(), ["one", "two"]);

        let entry = view.queue.entries[1].number;
        let remove = |run| Ask::Command(Command::Remove(EntryRef { run, entry }));
        // This number can be another track after a restart.
        let error = failure(client.ask(remove("before".to_string())).await);
        assert!(error.contains("started again"), "{error}");
        assert_eq!(client.view().await.unwrap().queue, view.queue);

        let Ok(Answer::State(state)) = client.ask(remove(run.clone())).await else {
            panic!();
        };
        assert_eq!(state.playback, Playback::Idle);
        let after = client.view().await.unwrap();
        assert_eq!(after.queue.entries.len(), 1);
        assert_eq!(after.queue.revision, state.queue);
        let error = failure(client.ask(remove(run)).await);
        assert_eq!(
            error,
            format!("the queue has no entry with the number {entry}")
        );
    }

    #[tokio::test]
    async fn every_client_sees_the_same_queue_after_a_change() {
        let player = Player::new();
        let (one, two) = (player.client().await, player.client().await);
        let mut first = one.watch().await.unwrap();
        let mut second = two.watch().await.unwrap();
        for count in 1..20 {
            player.add(&["a track"]).await;
            // The client ends the connection if a state comes before its queue.
            for views in [&mut first, &mut second] {
                let view = views
                    .wait_for(|view| view.queue.entries.len() == count)
                    .await
                    .unwrap();
                assert_eq!(view.queue.revision, view.state.queue);
            }
            let same = first.borrow().queue.revision == second.borrow().queue.revision;
            assert!(same);
        }
    }

    #[tokio::test]
    async fn a_slow_library_does_not_block_a_command() {
        let player = Player::new();
        let client = player.client().await;
        let mut slow: Vec<_> = (0..MAX_LIBRARY)
            .map(|_| Box::pin(client.ask(list())))
            .collect();
        // There is no place for one more, and it does not wait.
        let error = failure(client.ask(list()).await);
        assert!(error.contains("too many requests"), "{error}");
        let clear = client.ask(Ask::Command(Command::Clear)).await;
        assert!(matches!(clear, Ok(Answer::State(_))), "{clear:?}");
        // Another client has its own places.
        let other = player.client().await;
        let page = Ask::Browse {
            container: ObjectId::root(),
            start: 0,
        };
        let short = Duration::from_millis(50);
        assert!(timeout(short, other.ask(page)).await.is_err());
        for list in &mut slow {
            assert!(timeout(Duration::ZERO, list).await.is_err());
        }
    }

    #[tokio::test]
    async fn a_cleared_queue_ends_an_add() {
        let player = Player::new();
        let client = player.client().await;
        let ids = vec![ObjectId::new("x")];
        let mode = AddMode::Append;
        let add = client.ask(Ask::Add { ids, mode });
        // The media server still says nothing.
        client.ask(Ask::Command(Command::Clear)).await.unwrap();
        let error = failure(add.await);
        assert!(error.starts_with("nothing was added"), "{error}");
    }

    #[tokio::test]
    async fn play_now_does_not_wait_for_older_additions() {
        let player = Player::new();
        let client = player.client().await;
        let add = |mode| {
            let ids = vec![ObjectId::new("x")];
            client.ask(Ask::Add { ids, mode })
        };
        // The media server says nothing, so these would wait for a long time.
        let older = [add(AddMode::Append), add(AddMode::Next)];
        let mut now = Box::pin(add(AddMode::Replace));
        for add in older {
            let error = failure(add.await);
            assert!(error.starts_with("nothing was added"), "{error}");
        }
        assert_eq!(client.view().await.unwrap().state.adding, 1);
        assert!(timeout(Duration::ZERO, &mut now).await.is_err());
    }

    #[tokio::test]
    async fn additions_that_wait_do_not_block_a_command() {
        let player = Player::new();
        let client = player.client().await;
        let add = |mode| {
            let ids = vec![ObjectId::new("x")];
            client.ask(Ask::Add { ids, mode })
        };
        let _waiting: Vec<_> = (0..MAX_ADDITIONS).map(|_| add(AddMode::Append)).collect();
        let error = failure(add(AddMode::Append).await);
        assert!(error.contains("too many additions"), "{error}");
        let pause = client.ask(Ask::Command(Command::Pause)).await;
        assert!(matches!(pause, Ok(Answer::State(_))), "{pause:?}");
        // This one ends the others, so it needs no place among them.
        let now = Box::pin(add(AddMode::Replace));
        assert!(timeout(Duration::from_millis(50), now).await.is_err());
        assert_eq!(client.view().await.unwrap().state.adding, 1);
    }

    #[tokio::test]
    async fn a_request_over_a_limit_fails_alone() {
        let player = Player::new();
        let client = player.client().await;
        let words = Vec::new();
        let error = failure(client.ask(Ask::Search { words }).await);
        assert_eq!(error, "there is no word to search for");
        assert!(client.view().await.is_ok());
    }

    /// Someone goes down a list and adds each track.
    #[tokio::test]
    async fn many_quick_additions_are_not_too_many_requests() {
        let player = Player::new();
        let client = player.client().await;
        let add = |number: usize| Ask::Add {
            ids: vec![ObjectId::new(format!("track {number}"))],
            mode: AddMode::Append,
        };
        // They wait in one line, so the library still has room.
        let asks = (0..4 * MAX_LIBRARY).map(add).chain([list()]);
        let answers: Vec<_> = asks.map(|ask| client.ask(ask)).collect();
        // The media server says nothing. Only a refusal would come now.
        assert!(client.view().await.is_ok());
        tokio::time::sleep(Duration::from_millis(50)).await;
        for answer in answers {
            let answer = timeout(Duration::ZERO, answer).await;
            assert!(answer.is_err(), "{answer:?}");
        }
    }

    #[tokio::test]
    async fn a_volume_without_an_amp_is_an_error() {
        let player = Player::new();
        let client = player.client().await;
        // The player finds out only after its first try.
        let mut views = client.watch().await.unwrap();
        views.wait_for(|view| view.state.is_offline).await.unwrap();
        let error = failure(client.ask(Ask::Command(Command::VolumeUp)).await);
        assert_eq!(error, "The amplifier does not answer.");
    }

    #[tokio::test]
    async fn the_end_of_the_player_ends_each_connection() {
        let player = Player::new();
        let client = player.client().await;
        let mut views = client.watch().await.unwrap();
        let other = player.client().await;
        let _ = player.controller.shutdown();
        while views.changed().await.is_ok() {}
        assert_eq!(client.lost(), Some(Lost::Closed));
        assert_eq!(other.view().await, Err(AskError::Lost(Lost::Closed)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_watches_hears_something_all_the_time() {
        let player = Player::new();
        let client = player.client().await;
        let _views = client.watch().await.unwrap();
        tokio::time::sleep(20 * SIGN_OF_LIFE).await;
        assert_eq!(client.lost(), None);
    }

    /// Says hello by hand, and sends these lines.
    async fn by_hand(player: &Player, lines: &str) -> DuplexStream {
        let mut stream = player.stream();
        let hello = "{\"hello\":{\"protocol\":1,\"version\":\"0.5.0\"}}\n";
        stream.write_all(hello.as_bytes()).await.unwrap();
        stream.write_all(lines.as_bytes()).await.unwrap();
        stream
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_reads_nothing_is_cut_off() {
        let player = Player::new();
        player.add(&["a track"; 50]).await;
        let watch = "{\"request\":{\"number\":1,\"ask\":\"watch\"}}\n";
        let mut stream = by_hand(&player, watch).await;
        tokio::time::sleep(2 * WRITE_LIMIT).await;
        // What was sent before is still there, and then nothing.
        let mut rest = Vec::new();
        let read = timeout(WRITE_LIMIT, stream.read_to_end(&mut rest)).await;
        read.unwrap().unwrap();
        assert!(rest.len() <= 1024, "{}", rest.len());
    }

    #[tokio::test]
    async fn a_client_can_close_its_side_and_still_gets_its_replies() {
        let player = Player::new();
        let lines = "{\"request\":{\"number\":1,\"ask\":{\"command\":\"clear\"}}}\n\
                     {\"request\":{\"number\":2,\"ask\":\"state\"}}\n";
        let mut stream = by_hand(&player, lines).await;
        stream.shutdown().await.unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        let first = |start: &str| reply.lines().filter(|line| line.starts_with(start)).count();
        assert_eq!(first("{\"hello\""), 1);
        assert_eq!(first("{\"queue\""), 1);
        assert_eq!(first("{\"reply\""), 2, "{reply}");
    }

    async fn last_line(mut stream: DuplexStream) -> ToClient {
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).await.unwrap();
        let last = reply.split_inclusive(|byte| *byte == b'\n').next_back();
        decode(last.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_message_without_sense_ends_the_connection_with_a_reason() {
        let player = Player::new();
        let long = "a".repeat(MAX_TO_PLAYER);
        for (line, reason) in [
            (
                "{\"request\":{\"number\":1,\"ask\":\"dance\"}}\n",
                "not a request",
            ),
            (
                "{\"hello\":{\"protocol\":1,\"version\":\"0\"}}\n",
                "not a request",
            ),
            (long.as_str(), "too long"),
        ] {
            match last_line(by_hand(&player, line).await).await {
                ToClient::Refused(text) => assert!(text.as_str().contains(reason), "{text}"),
                other => panic!("{other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn a_client_with_another_protocol_learns_the_number() {
        let player = Player::new();
        let mut stream = player.stream();
        let hello = b"{\"hello\":{\"protocol\":2,\"version\":\"9.0.0\",\"new\":1}}\n";
        stream.write_all(hello).await.unwrap();
        match last_line(stream).await {
            ToClient::Hello(hello) => assert_eq!(hello.protocol, PROTOCOL),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn an_old_client_hears_that_it_is_old() {
        let player = Player::new();
        for request in [&b"status\0"[..], b"add\0a\nb\0"] {
            let mut stream = player.stream();
            stream.write_all(request).await.unwrap();
            stream.shutdown().await.unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).await.unwrap();
            let text = reply.strip_prefix("error\n").unwrap();
            assert!(text.contains("older"), "{text}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_without_a_hello_is_refused() {
        let player = Player::new();
        let mut stream = player.stream();
        stream.write_all(b"{}\n").await.unwrap();
        assert!(matches!(last_line(stream).await, ToClient::Refused(_)));
        // This one says nothing.
        let mut stream = player.stream();
        let mut reply = Vec::new();
        let start = Moment::now();
        stream.read_to_end(&mut reply).await.unwrap();
        assert!(reply.is_empty());
        assert!(start.elapsed() <= 2 * HELLO_LIMIT);
        let connected = Client::connect(player.stream(), "0.5.0").await;
        assert!(!matches!(connected, Err(ConnectError::Refused(_))));
    }
}
