//! The port, the connections, and the reply to each request.

use std::convert::Infallible;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use dlna_ctl_protocol::{Answer, Ask, AskError, Failure, MAX_TO_PLAYER, Text, decode, encode};
use http_body_util::{BodyExt, Either, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::header::{
    ALLOW, CACHE_CONTROL, CONNECTION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderName,
    HeaderValue, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::time::{sleep, timeout};

use crate::config::{Network, Settings};
use crate::events::{self, Events};
use crate::files::File;
use crate::patient::Patient;
use crate::player;
use crate::player::Player;
use crate::rules::{Hosts, Refusal, Route, page_policy};

/// One more is closed at once.
const MAX_CONNECTIONS: usize = 64;
/// How many of them can wait for events. The others stay free for requests.
const MAX_EVENTS: usize = 32;
/// The limit for the first line and the headers of a request, in bytes.
const MAX_HEAD: usize = 8 * 1024;
/// How much the system keeps for a browser that does not read. A phone that
/// went away then loses its place soon.
const SEND_BUFFER: u32 = 32 * 1024;
const BACKLOG: u32 = 64;
/// The wait after the system cannot accept a connection, for example because
/// the program has too many open files.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// The times are shorter in a test.
#[derive(Debug, Clone, Copy)]
struct Limits {
    /// For the head of a request, and again for its body. A connection without
    /// a request ends after this too.
    request: Duration,
    /// How long a browser can take nothing of a reply.
    reply: Duration,
}

const LIMITS: Limits = Limits {
    request: Duration::from_secs(5),
    reply: Duration::from_secs(10),
};

#[derive(Debug)]
pub struct Server {
    listener: TcpListener,
    network: Network,
    desk: Arc<Desk>,
    limits: Limits,
}

/// What all connections share.
#[derive(Debug)]
struct Desk {
    hosts: Hosts,
    player: watch::Receiver<Arc<Player>>,
    /// Places for browsers that wait for events.
    places: Arc<Semaphore>,
}

type ReplyBody = Either<Full<Bytes>, Events>;

impl Server {
    /// This must run inside a Tokio runtime.
    pub fn open(settings: &Settings, player: watch::Receiver<Arc<Player>>) -> io::Result<Self> {
        Self::open_with(settings, player, LIMITS)
    }

    fn open_with(
        settings: &Settings,
        player: watch::Receiver<Arc<Player>>,
        limits: Limits,
    ) -> io::Result<Self> {
        let socket = TcpSocket::new_v4()?;
        // A new version can start while old connections still close.
        #[cfg(unix)]
        socket.set_reuseaddr(true)?;
        // Each connection inherits this.
        socket.set_send_buffer_size(SEND_BUFFER)?;
        socket.bind(settings.socket_address().into())?;
        let listener = socket.listen(BACKLOG)?;
        let port = listener.local_addr()?.port();
        Ok(Self {
            listener,
            network: settings.network,
            desk: Arc::new(Desk {
                hosts: Hosts::new(settings, port),
                player,
                places: Arc::new(Semaphore::new(MAX_EVENTS)),
            }),
            limits,
        })
    }

    /// Runs without end.
    pub async fn run(self) {
        let places = Arc::new(Semaphore::new(MAX_CONNECTIONS));
        loop {
            let (stream, peer) = match self.listener.accept().await {
                Ok(accepted) => accepted,
                Err(error) => {
                    log::warn!("no new connection: {error}");
                    sleep(ACCEPT_PAUSE).await;
                    continue;
                }
            };
            // Both cases close the connection before the program reads a byte.
            if !is_allowed(self.network, peer) {
                log::debug!("refused {peer}, which is not in the local network");
                continue;
            }
            let Ok(place) = Arc::clone(&places).try_acquire_owned() else {
                log::debug!("refused {peer}, because there are too many connections");
                continue;
            };
            let (desk, limits) = (Arc::clone(&self.desk), self.limits);
            tokio::spawn(async move {
                talk(stream, desk, limits).await;
                drop(place);
            });
        }
    }
}

fn is_allowed(network: Network, peer: SocketAddr) -> bool {
    match peer.ip() {
        IpAddr::V4(address) => network.allows(address),
        IpAddr::V6(_) => false,
    }
}

async fn talk(stream: TcpStream, desk: Arc<Desk>, limits: Limits) {
    let service = service_fn(|request| {
        let desk = Arc::clone(&desk);
        async move { Ok::<_, Infallible>(desk.answer(request, limits.request).await) }
    });
    // An error means that the browser went away or sent something wrong.
    let _ = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(limits.request)
        .max_header_size(MAX_HEAD)
        .serve_connection(TokioIo::new(Patient::new(stream, limits.reply)), service)
        .await;
}

impl Desk {
    async fn answer(&self, request: Request<Incoming>, limit: Duration) -> Response<ReplyBody> {
        let route = self
            .hosts
            .check(request.method(), request.uri(), request.headers());
        let mut response = match route {
            Ok(Route::File(file)) => self.file(file),
            Ok(Route::Request) => match read(request.into_body(), limit).await {
                Ok(ask) => self.ask(ask).await,
                Err((status, text)) => {
                    let mut response = failure(status, text);
                    // The rest of the body can still come.
                    set(&mut response, CONNECTION, "close");
                    response
                }
            },
            Ok(Route::Events) => self.events(),
            Err(refusal) => refuse(refusal),
        };
        set(&mut response, X_CONTENT_TYPE_OPTIONS, "nosniff");
        set(&mut response, REFERRER_POLICY, "no-referrer");
        response
    }

    fn file(&self, file: &'static File) -> Response<ReplyBody> {
        let media_server = match &**self.player.borrow() {
            Player::Here(here) => Some(here.media_server()),
            Player::Away(_) => None,
        };
        let mut response = Response::new(Either::Left(Full::from(file.content)));
        // The text is always plain ASCII.
        if let Ok(policy) = HeaderValue::try_from(page_policy(media_server)) {
            let headers = response.headers_mut();
            headers.insert(CONTENT_SECURITY_POLICY, policy);
        }
        set(&mut response, CONTENT_TYPE, file.kind);
        // A new version of the program has a new page.
        set(&mut response, CACHE_CONTROL, "no-cache");
        response
    }

    async fn ask(&self, ask: Ask) -> Response<ReplyBody> {
        let player = Arc::clone(&self.player.borrow());
        let answer = match &*player {
            Player::Here(here) => here.client().ask(ask).await,
            Player::Away(reason) => {
                return failure(StatusCode::SERVICE_UNAVAILABLE, reason);
            }
        };
        match answer {
            Ok(answer) => json(StatusCode::OK, &answer),
            // The player says no. This is an answer too.
            Err(AskError::Failed(failure)) => json(StatusCode::OK, &Answer::Failed(failure)),
            Err(AskError::TooLong) => failure(StatusCode::PAYLOAD_TOO_LARGE, TOO_LONG),
            Err(AskError::Lost(_)) => failure(StatusCode::SERVICE_UNAVAILABLE, player::LOST),
        }
    }

    fn events(&self) -> Response<ReplyBody> {
        let Ok(place) = Arc::clone(&self.places).try_acquire_owned() else {
            let text = "Too many browsers show this page.";
            return self::text(StatusCode::SERVICE_UNAVAILABLE, text);
        };
        let events = events::start(self.player.clone(), place);
        let mut response = Response::new(Either::Right(events));
        set(&mut response, CONTENT_TYPE, "text/event-stream");
        set(&mut response, CACHE_CONTROL, "no-store");
        response
    }
}

const TOO_LONG: &str = "The request is too long.";

/// Reads a request for the player. Only what this program understands goes
/// on to the player.
async fn read(body: Incoming, limit: Duration) -> Result<Ask, (StatusCode, &'static str)> {
    let body = timeout(limit, Limited::new(body, MAX_TO_PLAYER).collect()).await;
    let body = match body {
        Ok(Ok(body)) => body.to_bytes(),
        Ok(Err(error)) if error.is::<LengthLimitError>() => {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, TOO_LONG));
        }
        Ok(Err(_)) => return Err((StatusCode::BAD_REQUEST, "The request is broken.")),
        Err(_) => return Err((StatusCode::REQUEST_TIMEOUT, "The request took too long.")),
    };
    match decode(&body) {
        Ok(Ask::Watch) => Err((StatusCode::BAD_REQUEST, "Use GET /events for this.")),
        Ok(ask) => Ok(ask),
        Err(_) => Err((StatusCode::BAD_REQUEST, "The request is not valid.")),
    }
}

fn refuse(refusal: Refusal) -> Response<ReplyBody> {
    let mut response = text(refusal.status(), refusal.text());
    if let Refusal::WrongMethod(allowed) = refusal {
        set(&mut response, ALLOW, allowed);
    }
    response
}

fn text(status: StatusCode, text: &'static str) -> Response<ReplyBody> {
    reply(status, "text/plain; charset=utf-8", text.into())
}

/// The same form as an error of the player, so the page needs only one way to
/// show it.
fn failure(status: StatusCode, text: &str) -> Response<ReplyBody> {
    let failure = Failure {
        text: Text::new(text),
        object: None,
    };
    json(status, &Answer::Failed(failure))
}

fn json(status: StatusCode, answer: &Answer) -> Response<ReplyBody> {
    match encode(answer) {
        Ok(line) => {
            let mut response = reply(status, "application/json", line.into());
            set(&mut response, CACHE_CONTROL, "no-store");
            response
        }
        Err(_) => text(StatusCode::INTERNAL_SERVER_ERROR, "The answer is broken."),
    }
}

fn reply(status: StatusCode, kind: &'static str, content: Bytes) -> Response<ReplyBody> {
    let mut response = Response::new(Either::Left(Full::new(content)));
    *response.status_mut() = status;
    set(&mut response, CONTENT_TYPE, kind);
    response
}

fn set(response: &mut Response<ReplyBody>, name: HeaderName, value: &'static str) {
    let value = HeaderValue::from_static(value);
    response.headers_mut().insert(name, value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Home;
    use std::net::Ipv4Addr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::{Instant, timeout};

    const LONG: Duration = Duration::from_secs(20);

    /// Short enough for a test.
    const SHORT: Limits = Limits {
        request: Duration::from_millis(200),
        reply: Duration::from_millis(200),
    };

    /// The address of a server that runs, without a player.
    fn start(network: Network, limits: Limits) -> SocketAddr {
        let (news, nobody) = watch::channel(Arc::new(Player::Away("Nobody.".to_string())));
        // The events of a browser end if nobody can send news.
        std::mem::forget(news);
        start_with(nobody, network, limits)
    }

    fn start_with(
        player: watch::Receiver<Arc<Player>>,
        network: Network,
        limits: Limits,
    ) -> SocketAddr {
        let settings = Settings {
            address: Ipv4Addr::LOCALHOST,
            port: 0,
            names: Vec::new(),
            network,
        };
        let server = Server::open_with(&settings, player, limits).unwrap();
        let address = server.listener.local_addr().unwrap();
        tokio::spawn(server.run());
        address
    }

    /// Everything until the server closes the connection.
    async fn rest(stream: &mut TcpStream) -> String {
        let mut reply = Vec::new();
        let read = timeout(LONG, stream.read_to_end(&mut reply)).await;
        // A reset is an end too.
        let _ = read.expect("the connection stays open");
        String::from_utf8(reply).unwrap()
    }

    /// Sends a head. `HERE` becomes the address of the server.
    async fn send(address: SocketAddr, head: &str) -> String {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let head = head.replace("HERE", &address.to_string());
        let request = format!("{head}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        rest(&mut stream).await
    }

    #[tokio::test]
    async fn the_page_comes_with_its_policy() {
        let address = start(Network::LanAndLoopback, LIMITS);
        let reply = send(address, "GET / HTTP/1.1\r\nHost: HERE").await;
        assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{reply}");
        let policy = "content-security-policy: default-src 'none'; script-src 'self';";
        assert!(reply.contains(policy), "{reply}");
        assert!(reply.contains("frame-ancestors 'none'"), "{reply}");
        assert!(reply.ends_with("</html>\n"), "{reply}");
    }

    #[tokio::test]
    async fn each_refusal_has_its_status() {
        let address = start(Network::LanAndLoopback, LIMITS);
        let json = "Content-Type: application/json";
        for (head, status) in [
            ("GET / HTTP/1.1\r\nHost: evil.example:8203", 421),
            ("GET / HTTP/1.0", 421),
            (
                "GET /events HTTP/1.1\r\nHost: HERE\r\nOrigin: http://evil.example",
                403,
            ),
            (
                &format!("OPTIONS /request HTTP/1.1\r\nHost: HERE\r\nOrigin: null\r\n{json}"),
                403,
            ),
            ("GET /../web.toml HTTP/1.1\r\nHost: HERE", 404),
            ("OPTIONS /request HTTP/1.1\r\nHost: HERE", 405),
            (
                "POST /request HTTP/1.1\r\nHost: HERE\r\nContent-Type: text/plain",
                415,
            ),
        ] {
            let reply = send(address, head).await;
            assert!(reply.contains(&format!(" {status} ")), "{head}: {reply}");
            // These come with every reply. The last one never does.
            assert!(reply.contains("x-content-type-options: nosniff"), "{reply}");
            assert!(reply.contains("referrer-policy: no-referrer"), "{reply}");
            assert!(!reply.contains("access-control"), "{reply}");
        }
        let reply = send(address, "PUT / HTTP/1.1\r\nHost: HERE").await;
        assert!(reply.contains("allow: GET"), "{reply}");
    }

    #[tokio::test]
    async fn a_head_that_is_too_long_is_refused() {
        let address = start(Network::LanAndLoopback, LIMITS);
        let long = "x".repeat(MAX_HEAD);
        let reply = send(
            address,
            &format!("GET / HTTP/1.1\r\nHost: HERE\r\nCookie: {long}"),
        )
        .await;
        assert!(reply.starts_with("HTTP/1.1 431 "), "{reply}");
    }

    /// The address of this test is not one of a local network.
    #[tokio::test]
    async fn another_network_gets_not_even_an_error() {
        let address = start(Network::Lan, LIMITS);
        let reply = send(address, "GET / HTTP/1.1\r\nHost: HERE").await;
        assert_eq!(reply, "");
    }

    #[tokio::test]
    async fn a_slow_request_ends() {
        let address = start(Network::LanAndLoopback, SHORT);
        let page = format!("GET / HTTP/1.1\r\nHost: {address}\r\n\r\n");
        // Nothing, a part of a head, and nothing after a complete request.
        for text in ["", "GET / HT", &page] {
            let mut stream = TcpStream::connect(address).await.unwrap();
            let start = Instant::now();
            stream.write_all(text.as_bytes()).await.unwrap();
            let _ = rest(&mut stream).await;
            assert!(start.elapsed() >= SHORT.request, "{text:?}");
        }
    }

    #[tokio::test]
    async fn a_browser_that_never_reads_loses_its_connection() {
        let address = start(Network::LanAndLoopback, SHORT);
        let mut stream = TcpStream::connect(address).await.unwrap();
        let page = format!("GET / HTTP/1.1\r\nHost: {address}\r\n\r\n").repeat(100);
        let never_reads = async { while stream.write_all(page.as_bytes()).await.is_ok() {} };
        timeout(LONG, never_reads).await.expect("it stays open");
    }

    #[tokio::test]
    async fn one_connection_too_many_is_closed() {
        let address = start(Network::LanAndLoopback, LIMITS);
        let mut open = Vec::new();
        for _ in 0..MAX_CONNECTIONS {
            open.push(TcpStream::connect(address).await.unwrap());
        }
        let page = "GET / HTTP/1.1\r\nHost: HERE";
        assert_eq!(send(address, page).await, "");
        // The end of one makes room for another.
        drop(open.pop());
        let again = async {
            while send(address, page).await.is_empty() {
                sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(LONG, again).await.unwrap();
    }

    /// The status and the body.
    async fn ask(address: SocketAddr, body: &str) -> (u16, String) {
        let length = body.len();
        let head = format!(
            "POST /request HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\n\
             Connection: close\r\nContent-Length: {length}\r\n\r\n"
        );
        let mut stream = TcpStream::connect(address).await.unwrap();
        let _ = stream.write_all((head + body).as_bytes()).await;
        let reply = rest(&mut stream).await;
        let (head, body) = reply.split_once("\r\n\r\n").expect("a reply");
        (head[9..12].parse().unwrap(), body.trim_end().to_string())
    }

    /// The events of one browser.
    struct Browser {
        stream: TcpStream,
        text: String,
    }

    impl Browser {
        async fn new(address: SocketAddr) -> Self {
            let mut stream = TcpStream::connect(address).await.unwrap();
            let head = format!("GET /events HTTP/1.1\r\nHost: {address}\r\n\r\n");
            stream.write_all(head.as_bytes()).await.unwrap();
            let text = String::new();
            Self { stream, text }
        }

        /// Reads until the text has all of these, in this order. Removes them.
        async fn wait(&mut self, parts: &[&str]) {
            for part in parts {
                let found = async {
                    loop {
                        if let Some(place) = self.text.find(part) {
                            self.text.drain(..place + part.len());
                            return;
                        }
                        let mut bytes = [0; 4096];
                        let count = self.stream.read(&mut bytes).await.unwrap();
                        assert!(count > 0, "no {part} in {}", self.text);
                        self.text += &String::from_utf8_lossy(&bytes[..count]);
                    }
                };
                timeout(LONG, found).await.expect(part);
            }
        }
    }

    #[tokio::test]
    async fn a_request_goes_to_the_player_and_back() {
        let home = Home::new();
        let _player = home.start();
        let news = player::follow(home.socket());
        let address = start_with(news, Network::LanAndLoopback, LIMITS);
        Browser::new(address).await.wait(&["event: state"]).await;

        let (status, state) = ask(address, r#"{"command":"clear"}"#).await;
        assert_eq!(status, 200);
        assert!(state.starts_with(r#"{"state":{"queue":"#), "{state}");
        assert!(ask(address, r#""state""#).await.1.contains("\"playback\":"));
        // The player says no.
        let (status, error) = ask(address, r#"{"search":{"words":[]}}"#).await;
        let expected = r#"{"failed":{"text":"there is no word to search for","object":null}}"#;
        assert_eq!((status, error.as_str()), (200, expected));

        for (body, expected) in [
            ("", 400),
            ("clear", 400),
            (r#"{"command":"explode"}"#, 400),
            (r#""watch""#, 400),
            (r#"{"command":"clear"}{"command":"play"}"#, 400),
            (&" ".repeat(MAX_TO_PLAYER + 1), 413),
        ] {
            let (status, error) = ask(address, body).await;
            assert_eq!(status, expected, "{error}");
            assert!(error.starts_with(r#"{"failed":{"text":""#), "{error}");
        }
    }

    #[tokio::test]
    async fn a_body_that_never_comes_is_an_error() {
        let address = start(Network::LanAndLoopback, SHORT);
        let head = "POST /request HTTP/1.1\r\nHost: HERE\r\nContent-Length: 9\r\n\
                    Content-Type: application/json";
        let reply = send(address, head).await;
        assert!(reply.starts_with("HTTP/1.1 408 "), "{reply}");
    }

    /// Slow requests for the library must not take the place of a pause.
    #[tokio::test]
    async fn many_browsers_share_the_places_for_the_library() {
        let home = Home::new();
        let _player = home.start();
        let news = player::follow(home.socket());
        let address = start_with(news, Network::LanAndLoopback, LIMITS);
        Browser::new(address).await.wait(&["event: state"]).await;
        let list = r#"{"list":{"container":"0"}}"#;
        let slow: Vec<_> = (0..12)
            .map(|_| tokio::spawn(async move { ask(address, list).await.1 }))
            .collect();
        let (status, _) = ask(address, r#"{"command":"clear"}"#).await;
        assert_eq!(status, 200);
        let mut refused = 0;
        for list in slow {
            refused += usize::from(list.await.unwrap().contains("too many requests"));
        }
        assert_eq!(refused, 12 - 8);
    }

    #[tokio::test]
    async fn all_browsers_see_each_change() {
        let home = Home::new();
        let player = home.start();
        let news = player::follow(home.socket());
        let address = start_with(news, Network::LanAndLoopback, LIMITS);
        let (mut one, mut two) = (Browser::new(address).await, Browser::new(address).await);
        for browser in [&mut one, &mut two] {
            let hello = "event: player\ndata: {\"protocol\":";
            let parts = ["text/event-stream", hello, "event: queue", "event: state"];
            browser.wait(&parts).await;
        }
        player.add(["<b>\nevent: away".to_string()]);
        for browser in [&mut one, &mut two] {
            // A title cannot make an event.
            let title = r#""title":"<b> event: away""#;
            browser
                .wait(&["event: queue\ndata: ", title, "event: state"])
                .await;
        }
        // The next one gets the same queue.
        let mut three = Browser::new(address).await;
        three.wait(&["event: queue", "<b>", "event: state"]).await;
    }

    #[tokio::test]
    async fn a_player_can_go_away_and_come_back() {
        let home = Home::new();
        let news = player::follow(home.socket());
        let address = start_with(news, Network::LanAndLoopback, LIMITS);
        let mut browser = Browser::new(address).await;
        browser.wait(&["event: away", "does not run"]).await;
        let (status, error) = ask(address, r#"{"command":"play"}"#).await;
        assert_eq!(status, 503);
        assert!(error.contains("The player does not run."), "{error}");
        for _ in 0..2 {
            let player = home.start();
            let parts = ["event: player", "event: queue", "event: state"];
            browser.wait(&parts).await;
            let page = send(address, "GET / HTTP/1.1\r\nHost: HERE").await;
            assert!(page.contains("img-src 'self' http://127.0.0.1:*;"));
            tokio::task::spawn_blocking(|| player.end()).await.unwrap();
            browser.wait(&["event: away"]).await;
        }
    }

    #[tokio::test]
    async fn events_leave_room_for_requests() {
        let address = start(Network::LanAndLoopback, LIMITS);
        let mut browsers = Vec::new();
        for _ in 0..MAX_EVENTS {
            let mut browser = Browser::new(address).await;
            browser.wait(&["event: away"]).await;
            browsers.push(browser);
        }
        let mut late = Browser::new(address).await;
        late.wait(&["503", "Too many browsers"]).await;
        assert_eq!(ask(address, "").await.0, 400);
        // A browser that goes away gives its place back.
        drop(browsers.pop());
        let again = async {
            loop {
                let mut browser = Browser::new(address).await;
                browser.wait(&["HTTP/1.1 "]).await;
                while browser.text.len() < 3 {
                    browser.wait(&[""]).await;
                }
                if browser.text.starts_with("200") {
                    return;
                }
                sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(LONG, again).await.unwrap();
    }

    #[tokio::test]
    async fn a_browser_that_does_not_read_events_loses_its_place() {
        let home = Home::new();
        let player = home.start();
        player.add((0..10_000).map(|number| format!("a track with the number {number}")));
        let mut news = player::follow(home.socket());
        let is_full = |player: &Arc<Player>| match &**player {
            Player::Here(here) => here.view().queue.entries.len() == 10_000,
            Player::Away(_) => false,
        };
        let full = news.wait_for(is_full);
        drop(timeout(LONG, full).await.unwrap().unwrap());
        let settings = Settings {
            address: Ipv4Addr::LOCALHOST,
            port: 0,
            names: Vec::new(),
            network: Network::LanAndLoopback,
        };
        let server = Server::open_with(&settings, news, SHORT).unwrap();
        let address = server.listener.local_addr().unwrap();
        let places = Arc::clone(&server.desk.places);
        tokio::spawn(server.run());
        let _browser = Browser::new(address).await;
        for is_taken in [true, false] {
            let wait = async {
                while (places.available_permits() < MAX_EVENTS) != is_taken {
                    sleep(Duration::from_millis(5)).await;
                }
            };
            timeout(LONG, wait).await.expect("the place");
        }
    }
}
