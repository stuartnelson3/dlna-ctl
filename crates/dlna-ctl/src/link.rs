//! The connection of the screen and the media controls to a player. The
//! player can be in this program or in another one, and nothing here knows
//! the difference.
//!
//! A [`Link`] stays when the connection breaks. It then tries again, and
//! never starts a player.

use std::io;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dlna_ctl_protocol::{
    AddMode, Answer, Ask, AskError, Client, Command, ConnectError, ObjectId, Page, View,
};
use tokio::io::DuplexStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::sleep;

use crate::text;

/// How long to wait before each try to connect again.
const TRY_AGAIN: Duration = Duration::from_secs(1);

/// Where the player is.
pub enum Player {
    /// In this program. Each call opens a connection, and needs a runtime.
    Own(Box<dyn Fn() -> DuplexStream + Send>),
    /// In another program, perhaps on another computer.
    #[cfg(unix)]
    Other(Address),
}

/// Where a player should be.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub socket: PathBuf,
    /// What to tell the user if nobody is there.
    pub nobody: String,
}

/// What everybody can see at one moment. It never changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Now {
    /// The last one, if there is no connection.
    pub view: View,
    /// The name of the run, for a command that names an entry of the queue.
    pub run: Arc<str>,
    /// Whether the player is in this program. It then ends with the screen.
    pub is_standalone: bool,
    /// Why the last order had no effect, if `view` does not say it. The next
    /// order removes it.
    pub problem: Option<String>,
    /// Why there is no connection. An order has no effect then.
    pub lost: Option<String>,
}

/// A clone uses the same connection.
#[derive(Debug, Clone)]
pub struct Link {
    now: watch::Receiver<Arc<Now>>,
    orders: mpsc::UnboundedSender<Order>,
}

#[derive(Debug)]
enum Order {
    Command(Command),
    Add(ObjectId, AddMode),
    Browse(ObjectId, u32, oneshot::Sender<Result<Page, String>>),
}

/// Why no connection opened.
enum OpenError {
    /// Nobody is there.
    #[cfg(unix)]
    NoPlayer(io::Error),
    Connect(ConnectError),
    Ask(AskError),
}

type Connection = (Client, watch::Receiver<View>);

impl Link {
    /// Connects, and gives an error if that fails. After that, the link has
    /// its own thread.
    pub fn start(player: Player) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        let connection = runtime
            .block_on(open(&player))
            .map_err(|error| match error {
                #[cfg(unix)]
                OpenError::NoPlayer(error) => player.no_player(&error),
                OpenError::Connect(error) => text::connect_error(&error),
                OpenError::Ask(error) => text::ask_error(&error),
            })?;
        let first = Now::new(&connection, player.is_standalone());
        let (news, now) = watch::channel(Arc::new(first));
        let (orders, inbox) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("link".to_string())
            .spawn(move || runtime.block_on(run(player, connection, news, inbox)))
            .map_err(|error| error.to_string())?;
        Ok(Self { now, orders })
    }

    pub fn now(&self) -> Arc<Now> {
        self.now.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<Now>> {
        self.now.clone()
    }

    pub fn send(&self, command: Command) {
        self.order(Order::Command(command));
    }

    /// Adds a track, or all tracks of a container.
    pub fn add(&self, object: ObjectId, mode: AddMode) {
        self.order(Order::Add(object, mode));
    }

    /// `start` is how many objects to pass over.
    pub fn browse(
        &self,
        container: ObjectId,
        start: u32,
    ) -> oneshot::Receiver<Result<Page, String>> {
        let (reply, page) = oneshot::channel();
        self.order(Order::Browse(container, start, reply));
        page
    }

    fn order(&self, order: Order) {
        // The other end lives as long as a link.
        let _ = self.orders.send(order);
    }
}

impl Player {
    fn is_standalone(&self) -> bool {
        matches!(self, Self::Own(_))
    }

    #[cfg(unix)]
    fn no_player(&self, error: &io::Error) -> String {
        match self {
            Self::Own(_) => error.to_string(),
            Self::Other(address) => address.no_player(error),
        }
    }
}

#[cfg(unix)]
impl Address {
    pub fn no_player(&self, error: &io::Error) -> String {
        match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => self.nobody.clone(),
            _ => format!("{}: {error}", self.socket.display()),
        }
    }
}

impl Now {
    fn new((client, views): &Connection, is_standalone: bool) -> Self {
        let mut now = Self {
            view: views.borrow().clone(),
            run: client.hello().run.as_str().into(),
            is_standalone,
            problem: None,
            lost: None,
        };
        now.tell_once();
        now
    }

    /// A problem of the player is in its state. It must also leave with it.
    fn tell_once(&mut self) {
        let error = self.view.state.error.as_ref();
        if error.map(ToString::to_string) == self.problem {
            self.problem = None;
        }
    }

    /// Nobody knows how the music goes on, so the position stops.
    fn lose(&mut self, reason: String, time: Instant) {
        self.lost = Some(reason);
        self.problem = None;
        let elapsed = time.saturating_duration_since(self.view.at);
        self.view.at = time;
        if let Some(current) = &mut self.view.state.current {
            let position = current.position_after(elapsed);
            if let (Some(shown), Some(position)) = (&mut current.position, position) {
                shown.time = position.into();
                shown.is_moving = false;
            }
        }
    }
}

async fn open(player: &Player) -> Result<Connection, OpenError> {
    let version = env!("CARGO_PKG_VERSION");
    let client = match player {
        Player::Own(connect) => Client::connect(connect(), version).await,
        #[cfg(unix)]
        Player::Other(address) => {
            let stream = tokio::net::UnixStream::connect(&address.socket).await;
            Client::connect(stream.map_err(OpenError::NoPlayer)?, version).await
        }
    };
    let client = client.map_err(OpenError::Connect)?;
    let views = client.watch().await.map_err(OpenError::Ask)?;
    Ok((client, views))
}

/// Runs until nobody has a link any more.
async fn run(
    player: Player,
    mut connection: Connection,
    news: watch::Sender<Arc<Now>>,
    mut orders: mpsc::UnboundedReceiver<Order>,
) {
    loop {
        if serve(&mut connection, &news, &mut orders).await.is_none() {
            return;
        }
        let lose = |reason: String| {
            let time = Instant::now();
            news.send_modify(|now| Arc::make_mut(now).lose(reason, time));
        };
        log::info!(
            "the connection to the player ended: {:?}",
            connection.0.lost()
        );
        lose(text::NOT_CONNECTED.to_string());
        connection = loop {
            if pause(&mut orders).await.is_none() {
                return;
            }
            match open(&player).await {
                Ok(connection) => break connection,
                // The user must do something about these two. Without a hello,
                // a tunnel can wait for a player that starts again.
                Err(OpenError::Connect(
                    error @ (ConnectError::OtherProtocol { .. } | ConnectError::Refused(_)),
                )) => lose(text::sentence(&text::connect_error(&error))),
                Err(_) => lose(text::NOT_CONNECTED.to_string()),
            }
        };
        let now = Now::new(&connection, player.is_standalone());
        news.send_replace(Arc::new(now));
    }
}

/// Passes on orders and changes while there is a connection. Gives nothing if
/// nobody has a link any more.
async fn serve(
    (client, views): &mut Connection,
    news: &watch::Sender<Arc<Now>>,
    orders: &mut mpsc::UnboundedReceiver<Order>,
) -> Option<()> {
    // Each one gives the problem of an order. They end with the connection.
    let mut replies: JoinSet<Option<String>> = JoinSet::new();
    loop {
        tokio::select! {
            change = views.changed() => {
                if change.is_err() {
                    return Some(());
                }
                let view = views.borrow_and_update().clone();
                news.send_modify(|now| {
                    let now = Arc::make_mut(now);
                    now.view = view;
                    now.tell_once();
                });
            }
            order = orders.recv() => {
                // `ask` sends at once, so the orders stay in their order.
                let answer = match order? {
                    Order::Command(command) => client.ask(Ask::Command(command)),
                    Order::Add(id, mode) => client.ask(Ask::Add { ids: vec![id], mode }),
                    Order::Browse(container, start, reply) => {
                        let page = client.ask(Ask::Browse { container, start });
                        replies.spawn(async move {
                            let _ = reply.send(read_page(page.await));
                            None
                        });
                        continue;
                    }
                };
                replies.spawn(async move { problem(answer.await) });
                news.send_if_modified(|now| {
                    now.problem.is_some() && {
                        Arc::make_mut(now).problem = None;
                        true
                    }
                });
            }
            // A pattern for only a problem would close this branch after a
            // good reply, until something else happens.
            Some(reply) = replies.join_next() => if let Ok(Some(problem)) = reply {
                news.send_modify(|now| {
                    let now = Arc::make_mut(now);
                    now.problem = Some(problem);
                    now.tell_once();
                });
            },
        }
    }
}

fn problem(answer: Result<Answer, AskError>) -> Option<String> {
    match answer {
        // The end of the connection has its own words.
        Ok(_) | Err(AskError::Lost(_)) => None,
        Err(error) => Some(text::sentence(&text::ask_error(&error))),
    }
}

fn read_page(answer: Result<Answer, AskError>) -> Result<Page, String> {
    match answer {
        Ok(Answer::Page(page)) => Ok(page),
        Err(AskError::Failed(failure)) => Err(text::sentence(failure.text.as_str())),
        Ok(_) | Err(_) => Err(text::NOT_CONNECTED.to_string()),
    }
}

/// Waits before the next try. An order from this time has no effect, because
/// the player can be another one after it.
async fn pause(orders: &mut mpsc::UnboundedReceiver<Order>) -> Option<()> {
    let mut end = std::pin::pin!(sleep(TRY_AGAIN));
    loop {
        tokio::select! {
            () = &mut end => return Some(()),
            order = orders.recv() => if let Order::Browse(.., reply) = order? {
                let _ = reply.send(Err(text::NOT_CONNECTED.to_string()));
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TestPlayer, idle};
    use dlna_ctl_protocol::{
        Current, EntryRef, Failure, Millis, PROTOCOL, Playback, PlayerHello, Position, Reply,
        SourceFormat, Text, ToClient, encode,
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn wait(link: &Link, what: &str, is_true: impl Fn(&Now) -> bool) -> Arc<Now> {
        let mut changes = link.subscribe();
        let change = changes.wait_for(|now| is_true(now));
        let change = tokio::time::timeout(Duration::from_secs(20), change).await;
        change.expect(what).unwrap().clone()
    }

    #[tokio::test]
    async fn an_order_reaches_the_player() {
        let player = TestPlayer::new();
        let link = tokio::task::spawn_blocking({
            let own = player.own();
            || Link::start(own)
        });
        let link = link.await.unwrap().unwrap();
        assert_eq!(link.now().view.state.playback, Playback::Idle);
        // There is no amp, and the state of the player says it.
        wait(&link, "offline", |now| now.view.state.is_offline).await;
        link.send(Command::VolumeUp);
        let now = wait(&link, "an error", |now| now.view.state.error.is_some()).await;
        assert_eq!(now.problem, None);

        // This error is only in the reply.
        let entry = EntryRef {
            run: "another".to_string(),
            entry: 0,
        };
        link.send(Command::Jump(entry));
        let now = wait(&link, "a problem", |now| now.problem.is_some()).await;
        let problem = now.problem.as_deref();
        assert_eq!(
            problem,
            Some("The player started again, and its queue has new numbers.")
        );
        link.send(Command::Clear);
        wait(&link, "no problem", |now| now.problem.is_none()).await;
    }

    #[tokio::test]
    async fn a_page_has_a_result_also_without_a_player() {
        let player = TestPlayer::new();
        let own = player.own();
        let link = tokio::task::spawn_blocking(|| Link::start(own));
        let link = link.await.unwrap().unwrap();
        let slow = link.browse(ObjectId::root(), 0);
        player.end();
        let now = wait(&link, "the end", |now| now.lost.is_some()).await;
        assert_eq!(now.lost.as_deref(), Some(text::NOT_CONNECTED));
        // The first one was on its way, and the second one came too late.
        for page in [slow, link.browse(ObjectId::root(), 0)] {
            assert!(!matches!(page.await, Ok(Ok(_))));
        }
    }

    /// A page arrives between two orders, and says nothing about a problem.
    #[tokio::test]
    async fn a_good_reply_does_not_hide_a_bad_one() {
        let (ours, theirs) = tokio::io::duplex(1024);
        let version = "0.5.0";
        let mut lines = BufReader::new(theirs);
        let hello = PlayerHello {
            protocol: PROTOCOL,
            version: Text::new(version),
            run: "run".to_string(),
            media_server: std::net::Ipv4Addr::LOCALHOST,
        };
        let now = idle(0).view;
        let mut line = String::new();
        let client = async {
            let client = Client::connect(ours, version).await.unwrap();
            let views = client.watch().await.unwrap();
            (client, views)
        };
        let player = async {
            lines.read_line(&mut line).await.unwrap();
            tell(&mut lines, &ToClient::Hello(hello)).await;
            lines.read_line(&mut line).await.unwrap();
            let queue = (*now.queue).clone();
            tell(&mut lines, &ToClient::Queue(queue)).await;
            reply(&mut lines, 0, Answer::State(Box::new(now.state.clone()))).await;
        };
        let (mut connection, ()) = tokio::join!(client, player);
        let (news, mut changes) = watch::channel(Arc::new(Now::new(&connection, true)));
        let (orders, mut inbox) = mpsc::unbounded_channel();
        let served = tokio::spawn(async move {
            serve(&mut connection, &news, &mut inbox).await;
        });
        for command in [Command::Clear, Command::Next] {
            orders.send(Order::Command(command)).unwrap();
            lines.read_line(&mut line).await.unwrap();
        }
        reply(&mut lines, 1, Answer::State(Box::new(now.state))).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let failure = Failure {
            text: Text::new("the queue is empty"),
            object: None,
        };
        reply(&mut lines, 2, Answer::Failed(failure)).await;
        let change = changes.wait_for(|now| now.problem.is_some());
        let change = tokio::time::timeout(Duration::from_secs(2), change).await;
        let now = change.expect("the problem").unwrap().clone();
        assert_eq!(now.problem.as_deref(), Some("The queue is empty."));
        served.abort();
    }

    async fn tell(player: &mut BufReader<DuplexStream>, message: &ToClient) {
        player.write_all(&encode(message).unwrap()).await.unwrap();
    }

    /// A client counts its requests from zero.
    async fn reply(player: &mut BufReader<DuplexStream>, number: u64, answer: Answer) {
        tell(player, &ToClient::Reply(Reply { number, answer })).await;
    }

    #[test]
    fn a_problem_of_the_player_leaves_with_its_state() {
        let mut now = idle(0);
        now.problem = Some("It broke.".to_string());
        now.tell_once();
        assert!(now.problem.is_some());
        now.view.state.error = Some(Text::new("It broke."));
        now.tell_once();
        assert_eq!(now.problem, None);
    }

    #[test]
    fn the_position_stops_without_a_connection() {
        let mut now = idle(1);
        let start = now.view.at;
        now.view.state.current = Some(Current {
            entry: now.view.queue.entries[0].clone(),
            position: Some(Position {
                time: Millis(60_000),
                is_moving: true,
            }),
            duration: Some(Millis(200_000)),
            source: SourceFormat::default(),
            cover: None,
        });
        for seconds in [5, 50] {
            now.lose("gone".to_string(), start + Duration::from_secs(seconds));
            let current = now.view.state.current.as_ref().unwrap();
            let position = current.position_after(Duration::from_secs(9));
            assert_eq!(position, Some(Duration::from_secs(65)));
        }
    }
}
