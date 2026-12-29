//! The side of a client: requests out, and replies and changes in.

use std::collections::HashMap;
use std::io;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant as Moment, timeout, timeout_at};

use crate::{
    Answer, Ask, ClientHello, Failure, HELLO_LIMIT, HelloError, LineReader, MAX_TO_CLIENT,
    MAX_TO_PLAYER, PlayerHello, Queue, Request, SILENCE_LIMIT, State, Text, ToClient, ToPlayer,
    decode, encode, read_hello, write_line,
};

/// After a failed write, how long to wait for the reason from the player.
const LAST_WORDS: Duration = Duration::from_secs(1);

/// A connection to a player. Clone it for each part of a program that needs
/// one. The connection ends with the last clone.
#[derive(Debug, Clone)]
pub struct Client {
    hello: Arc<PlayerHello>,
    lines: mpsc::UnboundedSender<Vec<u8>>,
    desk: Arc<Mutex<Desk>>,
}

/// A state and the queue that belongs to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub state: State,
    pub queue: Arc<Queue>,
    /// When the state arrived. The position in it is from that moment.
    pub at: Instant,
}

/// Why there is no connection.
#[derive(Debug)]
pub enum ConnectError {
    /// The other side did not say hello. `dlna-ctl` up to version 0.4.0 does
    /// this: it waits for the end of the request, and closes.
    NoHello,
    /// One of the two programs is too old.
    OtherProtocol {
        protocol: u32,
        version: Text,
    },
    /// The player gives this reason.
    Refused(Text),
    Io(io::Error),
}

/// Why a request got no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskError {
    /// The player says no.
    Failed(Failure),
    /// The request is longer than the player accepts.
    TooLong,
    Lost(Lost),
}

/// Why a connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lost {
    /// The player closed it, for example because it ended.
    Closed,
    /// The player closed it for this reason.
    Refused(Text),
    /// Nothing came for a time in which something must come.
    Silent,
    /// The player sent something that makes no sense.
    NotValid,
    Io(io::ErrorKind),
}

impl Client {
    /// Says hello, and starts a task for the connection. This needs a runtime.
    /// `version` is that of the program, for the user on the other side.
    pub async fn connect<S>(stream: S, version: &str) -> Result<Self, ConnectError>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let (input, mut output) = tokio::io::split(stream);
        let mut reader = LineReader::new(input, MAX_TO_CLIENT);
        let hello = encode(&ToPlayer::Hello(ClientHello::new(version)))?;
        let first = async {
            // If the player already refused, it reads nothing. The reason is
            // in what it sent.
            let written = write_line(&mut output, &hello).await;
            match reader.next().await {
                Ok(Some(line)) => Ok(line),
                Ok(None) => Err(written
                    .err()
                    .map_or(ConnectError::NoHello, ConnectError::Io)),
                Err(error) => Err(ConnectError::Io(error)),
            }
        };
        let first = timeout(HELLO_LIMIT, first).await;
        let first = first.unwrap_or(Err(ConnectError::NoHello))?;
        if let Ok(ToClient::Refused(reason)) = decode(&first) {
            return Err(ConnectError::Refused(reason));
        }
        let hello = match read_hello(&first) {
            Ok(ToClient::Hello(hello)) => hello,
            Ok(_) | Err(HelloError::NotValid) => return Err(ConnectError::NoHello),
            Err(HelloError::OtherProtocol { protocol, version }) => {
                return Err(ConnectError::OtherProtocol { protocol, version });
            }
        };

        let (lines, outbox) = mpsc::unbounded_channel();
        let desk = Arc::new(Mutex::new(Desk::default()));
        tokio::spawn(run(reader, output, outbox, Arc::clone(&desk)));
        Ok(Self {
            hello: Arc::new(hello),
            lines,
            desk,
        })
    }

    /// What the player said about itself.
    pub fn hello(&self) -> &PlayerHello {
        &self.hello
    }

    /// Sends a request now, and waits for the answer in the future that it
    /// returns. So two requests reach the player in the order of the calls.
    pub fn ask(&self, ask: Ask) -> impl Future<Output = Result<Answer, AskError>> + use<> {
        self.send(ask, Waiting::Answer)
    }

    /// Everything about the player, once.
    pub fn view(&self) -> impl Future<Output = Result<View, AskError>> + use<> {
        self.send(Ask::State, Waiting::View)
    }

    /// Everything about the player now, and after each change. The receiver
    /// ends with the connection, and [`Client::lost`] then says why.
    pub fn watch(&self) -> impl Future<Output = Result<watch::Receiver<View>, AskError>> + use<> {
        self.send(Ask::Watch, Waiting::Watch)
    }

    /// Why the connection ended, if it did.
    pub fn lost(&self) -> Option<Lost> {
        lock(&self.desk).lost.clone()
    }

    fn send<T>(
        &self,
        ask: Ask,
        waiting: fn(oneshot::Sender<Result<T, AskError>>) -> Waiting,
    ) -> impl Future<Output = Result<T, AskError>> + use<T> {
        let (reply, answer) = oneshot::channel();
        // The lock also keeps the lines in the order of their numbers.
        let mut desk = lock(&self.desk);
        let number = desk.next_number;
        let is_prompt = matches!(ask, Ask::Command(_) | Ask::State | Ask::Watch);
        match encode(&ToPlayer::Request(Request { number, ask })) {
            Ok(line) if line.len() <= MAX_TO_PLAYER => {
                desk.wait(waiting(reply), is_prompt);
                // Without a task, the desk already told the reason.
                let _ = self.lines.send(line);
            }
            _ => waiting(reply).fail(AskError::TooLong),
        }
        drop(desk);
        async { answer.await.unwrap_or(Err(AskError::Lost(Lost::Closed))) }
    }
}

impl From<io::Error> for ConnectError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// No code panics while it has the lock.
fn lock(desk: &Mutex<Desk>) -> MutexGuard<'_, Desk> {
    desk.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs until one side has enough, and then tells everybody who waits.
async fn run<R, W>(
    reader: LineReader<R>,
    output: W,
    outbox: mpsc::UnboundedReceiver<Vec<u8>>,
    desk: Arc<Mutex<Desk>>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut reading = pin!(read(reader, &desk));
    let lost = tokio::select! {
        lost = &mut reading => lost,
        written = write(output, outbox) => match written {
            Ok(()) => Lost::Closed,
            Err(lost) => timeout(LAST_WORDS, reading).await.unwrap_or(lost),
        },
    };
    lock(&desk).close(lost);
}

/// Ends without an error when nobody can send any more.
async fn write<W: AsyncWrite + Unpin>(
    mut output: W,
    mut outbox: mpsc::UnboundedReceiver<Vec<u8>>,
) -> Result<(), Lost> {
    while let Some(line) = outbox.recv().await {
        write_line(&mut output, &line)
            .await
            .map_err(|error| match error.kind() {
                io::ErrorKind::TimedOut => Lost::Silent,
                kind => Lost::Io(kind),
            })?;
    }
    Ok(())
}

async fn read<R: AsyncRead + Unpin>(mut reader: LineReader<R>, desk: &Mutex<Desk>) -> Lost {
    let mut heard = Moment::now();
    loop {
        let line = match reader.take() {
            Ok(Some(line)) => line,
            Ok(None) => {
                // A request can come during the wait. Its limit cannot end
                // before this, so it is early enough to look then.
                let look = Moment::now() + SILENCE_LIMIT;
                let silent_at = lock(desk).silent_at(heard);
                match timeout_at(silent_at.unwrap_or(look), reader.fill()).await {
                    Ok(Ok(true)) => heard = Moment::now(),
                    Ok(Ok(false)) => return Lost::Closed,
                    Ok(Err(error)) => return Lost::Io(error.kind()),
                    Err(_) => {
                        let silent_at = lock(desk).silent_at(heard);
                        if silent_at.is_some_and(|at| at <= Moment::now()) {
                            return Lost::Silent;
                        }
                    }
                }
                continue;
            }
            Err(_) => return Lost::NotValid,
        };
        let Ok(message) = decode(&line) else {
            return Lost::NotValid;
        };
        if let Err(lost) = lock(desk).receive(message, Instant::now()) {
            return lost;
        }
    }
}

/// Who waits for which reply, and the newest queue. This part has no I/O.
#[derive(Debug, Default)]
struct Desk {
    next_number: u64,
    waiting: HashMap<u64, Waiting>,
    /// When the requests left that a player answers at once, because they do
    /// not need the library.
    prompt: HashMap<u64, Moment>,
    queue: Arc<Queue>,
    /// Exists while the client watches.
    views: Option<watch::Sender<View>>,
    /// Set at the end of the connection.
    lost: Option<Lost>,
}

#[derive(Debug)]
enum Waiting {
    Answer(oneshot::Sender<Result<Answer, AskError>>),
    View(oneshot::Sender<Result<View, AskError>>),
    Watch(oneshot::Sender<Result<watch::Receiver<View>, AskError>>),
}

impl Waiting {
    /// The receiver can be gone, because nobody needs the answer any more.
    fn fail(self, error: AskError) {
        match self {
            Self::Answer(reply) => drop(reply.send(Err(error))),
            Self::View(reply) => drop(reply.send(Err(error))),
            Self::Watch(reply) => drop(reply.send(Err(error))),
        }
    }
}

impl Desk {
    /// Waits for the reply to the request with the next number.
    fn wait(&mut self, waiting: Waiting, is_prompt: bool) {
        if let Some(lost) = &self.lost {
            waiting.fail(AskError::Lost(lost.clone()));
            return;
        }
        self.waiting.insert(self.next_number, waiting);
        if is_prompt {
            self.prompt.insert(self.next_number, Moment::now());
        }
        self.next_number += 1;
    }

    /// When the player counts as silent, if nothing more comes. `None` if it
    /// has no reason to say something.
    fn silent_at(&self, heard: Moment) -> Option<Moment> {
        let oldest = self.prompt.values().min().copied();
        let since = if self.views.is_some() {
            heard
        } else {
            heard.max(oldest?)
        };
        Some(since + SILENCE_LIMIT)
    }

    fn close(&mut self, lost: Lost) {
        for (_, waiting) in self.waiting.drain() {
            waiting.fail(AskError::Lost(lost.clone()));
        }
        self.views = None;
        self.lost = Some(lost);
    }

    /// An error ends the connection.
    fn receive(&mut self, message: ToClient, at: Instant) -> Result<(), Lost> {
        match message {
            ToClient::Queue(queue) => self.queue = Arc::new(queue),
            ToClient::State(state) => {
                let view = self.view(*state, at)?;
                if let Some(views) = &self.views {
                    views.send_replace(view);
                }
            }
            ToClient::Reply(reply) => {
                let waiting = self.waiting.remove(&reply.number).ok_or(Lost::NotValid)?;
                self.prompt.remove(&reply.number);
                self.answer(waiting, reply.answer, at)?;
            }
            ToClient::Refused(reason) => return Err(Lost::Refused(reason)),
            // It came already.
            ToClient::Hello(_) => return Err(Lost::NotValid),
        }
        Ok(())
    }

    fn answer(&mut self, waiting: Waiting, answer: Answer, at: Instant) -> Result<(), Lost> {
        match (waiting, answer) {
            (waiting, Answer::Failed(failure)) => waiting.fail(AskError::Failed(failure)),
            (Waiting::Answer(reply), answer) => drop(reply.send(Ok(answer))),
            (Waiting::View(reply), Answer::State(state)) => {
                drop(reply.send(Ok(self.view(*state, at)?)));
            }
            (Waiting::Watch(reply), Answer::State(state)) => {
                let view = self.view(*state, at)?;
                let views = self
                    .views
                    .get_or_insert_with(|| watch::Sender::new(view.clone()));
                views.send_replace(view);
                drop(reply.send(Ok(views.subscribe())));
            }
            (Waiting::View(_) | Waiting::Watch(_), _) => return Err(Lost::NotValid),
        }
        Ok(())
    }

    /// The player must send a queue before the first state that names it.
    fn view(&self, state: State, at: Instant) -> Result<View, Lost> {
        if state.queue != self.queue.revision {
            return Err(Lost::NotValid);
        }
        let queue = Arc::clone(&self.queue);
        Ok(View { state, queue, at })
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::io::{AsyncWriteExt, DuplexStream, ReadHalf, WriteHalf};

    use super::*;
    use crate::{Command, Entry, NextTrack, PROTOCOL, Playback, Reply};

    /// A player that says only what a test tells it.
    struct Player {
        reader: LineReader<ReadHalf<DuplexStream>>,
        output: WriteHalf<DuplexStream>,
    }

    impl Player {
        fn new() -> (Self, DuplexStream) {
            let (ours, theirs) = tokio::io::duplex(1024);
            let (input, output) = tokio::io::split(ours);
            let reader = LineReader::new(input, MAX_TO_PLAYER);
            (Self { reader, output }, theirs)
        }

        async fn connected() -> (Self, Client) {
            let (mut player, stream) = Self::new();
            let greet = async {
                assert!(matches!(player.read().await, ToPlayer::Hello(_)));
                player.send(&hello()).await;
            };
            let (client, ()) = tokio::join!(Client::connect(stream, "0.5.0"), greet);
            (player, client.unwrap())
        }

        async fn read(&mut self) -> ToPlayer {
            decode(&self.reader.next().await.unwrap().unwrap()).unwrap()
        }

        async fn request(&mut self) -> Request {
            match self.read().await {
                ToPlayer::Request(request) => request,
                other => panic!("{other:?}"),
            }
        }

        async fn write(&mut self, bytes: &[u8]) {
            self.output.write_all(bytes).await.unwrap();
        }

        async fn send(&mut self, message: &ToClient) {
            self.write(&encode(message).unwrap()).await;
        }

        async fn reply(&mut self, number: u64, answer: Answer) {
            self.send(&ToClient::Reply(Reply { number, answer })).await;
        }
    }

    fn hello() -> ToClient {
        ToClient::Hello(PlayerHello {
            protocol: PROTOCOL,
            version: Text::new("0.5.0"),
            run: "run".to_string(),
            media_server: Ipv4Addr::new(192, 168, 1, 10),
        })
    }

    fn state(queue: u64, volume: u16) -> Box<State> {
        Box::new(State {
            queue,
            playback: Playback::Idle,
            is_offline: false,
            current: None,
            queue_index: None,
            coming: None,
            next: NextTrack::Nothing,
            volume: Some(volume),
            amp_max_volume: None,
            error: None,
            adding: 0,
        })
    }

    fn queue(revision: u64) -> ToClient {
        let entry = Entry {
            number: revision,
            title: Text::new("A Song"),
            artist: None,
            album: None,
            duration: None,
        };
        ToClient::Queue(Queue {
            revision,
            entries: vec![entry],
        })
    }

    async fn first_line(line: &[u8]) -> ConnectError {
        let (mut player, stream) = Player::new();
        player.write(line).await;
        Client::connect(stream, "0.5.0").await.unwrap_err()
    }

    #[tokio::test]
    async fn a_player_can_refuse_a_client() {
        let line = encode(&ToClient::Refused(Text::new("too many clients"))).unwrap();
        match first_line(&line).await {
            ConnectError::Refused(reason) => assert_eq!(reason.as_str(), "too many clients"),
            other => panic!("{other:?}"),
        }
        // It can also close before it reads the hello.
        let (mut player, stream) = Player::new();
        player.write(&line).await;
        drop(player);
        let error = Client::connect(stream, "0.5.0").await.unwrap_err();
        assert!(matches!(error, ConnectError::Refused(_)), "{error:?}");
    }

    #[tokio::test]
    async fn another_protocol_gives_the_version_for_the_user() {
        let line = b"{\"hello\":{\"protocol\":7,\"version\":\"3.0.0\"}}\n";
        match first_line(line).await {
            ConnectError::OtherProtocol { protocol, version } => {
                assert_eq!((protocol, version.as_str()), (7, "3.0.0"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_player_that_says_no_hello_is_too_old() {
        for line in [&b"error\n"[..], b"{\"reply\":1}\n"] {
            let error = first_line(line).await;
            assert!(matches!(error, ConnectError::NoHello), "{error:?}");
        }
        // Version 0.4.0 reads, waits and closes.
        let (mut player, stream) = Player::new();
        let old = async {
            player.read().await;
            drop(player);
        };
        let (error, ()) = tokio::join!(Client::connect(stream, "0.5.0"), old);
        assert!(matches!(error, Err(ConnectError::NoHello)), "{error:?}");
        // This one only waits.
        let (_player, stream) = Player::new();
        let error = Client::connect(stream, "0.5.0").await;
        assert!(matches!(error, Err(ConnectError::NoHello)), "{error:?}");
    }

    #[tokio::test]
    async fn each_answer_finds_its_request() {
        let (mut player, client) = Player::connected().await;
        assert_eq!(client.hello().run, "run");
        let container = crate::ObjectId::root();
        let slow = client.ask(Ask::List { container });
        let quick = client.ask(Ask::Command(Command::Pause));
        // They arrive in the order of the calls, before anybody waits.
        let (first, second) = (player.request().await, player.request().await);
        assert!(matches!(first.ask, Ask::List { .. }));
        assert_eq!(second.ask, Ask::Command(Command::Pause));
        player
            .reply(second.number, Answer::State(state(0, 9)))
            .await;
        assert_eq!(quick.await, Ok(Answer::State(state(0, 9))));
        let failure = Failure {
            text: Text::new("no"),
            object: None,
        };
        player
            .reply(first.number, Answer::Failed(failure.clone()))
            .await;
        assert_eq!(slow.await, Err(AskError::Failed(failure)));
    }

    #[tokio::test]
    async fn a_view_has_the_queue_of_its_state() {
        let (mut player, client) = Player::connected().await;
        let view = client.view();
        let request = player.request().await;
        assert_eq!(request.ask, Ask::State);
        player.send(&queue(5)).await;
        player
            .reply(request.number, Answer::State(state(5, 9)))
            .await;
        let view = view.await.unwrap();
        assert_eq!(view.state, *state(5, 9));
        assert_eq!(view.queue.entries.len(), 1);
    }

    #[tokio::test]
    async fn a_state_without_its_queue_ends_the_connection() {
        let (mut player, client) = Player::connected().await;
        let view = client.view();
        let request = player.request().await;
        player
            .reply(request.number, Answer::State(state(5, 9)))
            .await;
        assert_eq!(view.await, Err(AskError::Lost(Lost::Closed)));
        assert_eq!(client.view().await, Err(AskError::Lost(Lost::NotValid)));
    }

    async fn watching() -> (Player, Client, watch::Receiver<View>) {
        let (mut player, client) = Player::connected().await;
        let views = client.watch();
        let request = player.request().await;
        assert_eq!(request.ask, Ask::Watch);
        player.send(&queue(1)).await;
        player
            .reply(request.number, Answer::State(state(1, 9)))
            .await;
        (player, client, views.await.unwrap())
    }

    #[tokio::test]
    async fn a_client_that_watches_gets_each_change() {
        let (mut player, client, mut views) = watching().await;
        assert_eq!(views.borrow_and_update().state.volume, Some(9));
        player.send(&queue(2)).await;
        player.send(&ToClient::State(state(2, 8))).await;
        views.changed().await.unwrap();
        assert_eq!(views.borrow_and_update().state.volume, Some(8));
        assert_eq!(views.borrow().queue.revision, 2);
        // A state in another reply can be older than the one that it has.
        let command = client.ask(Ask::Command(Command::Pause));
        let request = player.request().await;
        player
            .reply(request.number, Answer::State(state(1, 7)))
            .await;
        assert!(command.await.is_ok());
        assert!(!views.has_changed().unwrap());

        drop(player);
        assert!(views.changed().await.is_err());
        assert_eq!(client.lost(), Some(Lost::Closed));
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_player_is_lost_only_for_a_client_that_watches() {
        // The library can need a long time.
        let (_player, client) = Player::connected().await;
        let container = crate::ObjectId::root();
        let answer = client.ask(Ask::List { container });
        assert!(timeout(10 * SILENCE_LIMIT, answer).await.is_err());
        assert_eq!(client.lost(), None);

        let (mut player, client, mut views) = watching().await;
        for _ in 0..5 {
            tokio::time::sleep(SILENCE_LIMIT - Duration::from_secs(1)).await;
            player.send(&ToClient::State(state(1, 9))).await;
            views.changed().await.unwrap();
        }
        assert!(views.changed().await.is_err());
        assert_eq!(client.lost(), Some(Lost::Silent));
    }

    /// The network can fail just after the hello.
    #[tokio::test(start_paused = true)]
    async fn a_player_must_answer_what_needs_no_library() {
        for ask in [Ask::State, Ask::Watch, Ask::Command(Command::Pause)] {
            let (_player, client) = Player::connected().await;
            // The limit counts from the request, and not from the hello.
            tokio::time::sleep(SILENCE_LIMIT / 2).await;
            let start = tokio::time::Instant::now();
            let answer = timeout(10 * SILENCE_LIMIT, client.ask(ask)).await;
            assert_eq!(answer, Ok(Err(AskError::Lost(Lost::Silent))));
            assert_eq!(start.elapsed().as_secs(), SILENCE_LIMIT.as_secs());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_message_that_still_arrives_is_no_silence() {
        let (mut player, _client, mut views) = watching().await;
        for byte in encode(&ToClient::State(state(1, 8))).unwrap() {
            tokio::time::sleep(SILENCE_LIMIT / 2).await;
            player.write(&[byte]).await;
        }
        views.changed().await.unwrap();
        assert_eq!(views.borrow().state.volume, Some(8));
    }

    #[tokio::test]
    async fn a_request_that_is_too_long_does_not_leave() {
        let (mut player, client) = Player::connected().await;
        let words = vec!["a".repeat(MAX_TO_PLAYER)];
        let answer = client.ask(Ask::Search { words }).await;
        assert_eq!(answer, Err(AskError::TooLong));
        let _waits = client.ask(Ask::State);
        assert_eq!(player.request().await.ask, Ask::State);
    }

    #[tokio::test]
    async fn a_message_without_sense_ends_the_connection() {
        let late_hello = encode(&hello()).unwrap();
        let unknown_reply = encode(&ToClient::Reply(Reply {
            number: 99,
            answer: Answer::State(state(0, 9)),
        }));
        for line in [&b"{\"new\":1}\n"[..], &late_hello, &unknown_reply.unwrap()] {
            let (mut player, client) = Player::connected().await;
            let answer = client.view();
            player.write(line).await;
            assert_eq!(answer.await, Err(AskError::Lost(Lost::NotValid)));
        }
    }

    #[tokio::test]
    async fn the_reason_for_the_end_arrives_also_after_a_failed_write() {
        let (mut player, client) = Player::connected().await;
        let reason = Text::new("a client must read");
        player.send(&ToClient::Refused(reason.clone())).await;
        drop(player);
        let answer = client.ask(Ask::State).await;
        assert_eq!(answer, Err(AskError::Lost(Lost::Refused(reason))));
    }

    #[tokio::test]
    async fn the_connection_ends_with_the_last_client() {
        let (mut player, client) = Player::connected().await;
        let other = client.clone();
        drop(client);
        let _waits = other.ask(Ask::State);
        player.request().await;
        drop(other);
        assert_eq!(player.reader.next().await.unwrap(), None);
    }
}
