//! Gives one stream of audio to the amp over HTTP.
//!
//! This is the only port that the program opens. It answers one address and
//! one path, and only until the amp plays. See "Listening port" in
//! `docs/THREAT_MODEL.md`.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::ready;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::{Either, Empty};
use hyper::body::{Body, Frame, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Version, header};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::{AbortHandle, JoinHandle, JoinSet};
use tokio::time::sleep;

use crate::address::{AddressPolicy, HttpUrl, UrlError};

/// The SA2 opens each URL twice.
const MAX_CONNECTIONS: usize = 2;

/// The limit for the first line and the headers of a request, in bytes.
const MAX_HEAD: usize = 4 * 1024;

/// How long the amp may take to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// The wait after the system cannot accept a connection, for example because
/// the program has too many open files.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    /// The system did not open the port, or it knows no way to the amp.
    Io(io::ErrorKind),
    /// This computer has no usable address in the network of the amp.
    LocalAddress(UrlError),
}

impl From<io::Error> for OpenError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

/// One stream and its port. Drop this to end both.
#[derive(Debug)]
pub struct StreamServer {
    url: HttpUrl,
    audio: Arc<Audio>,
    task: JoinHandle<()>,
}

impl StreamServer {
    /// Opens a port that only `amp` can use. Without `port`, the system
    /// chooses one. This must run inside a Tokio runtime.
    pub async fn open(
        amp: Ipv4Addr,
        port: Option<u16>,
        policy: AddressPolicy,
    ) -> Result<Self, OpenError> {
        let local = SocketAddrV4::new(address_facing(amp)?, port.unwrap_or(0));
        Self::open_at(local, amp, REQUEST_TIMEOUT, policy).await
    }

    async fn open_at(
        local: SocketAddrV4,
        amp: Ipv4Addr,
        request_timeout: Duration,
        policy: AddressPolicy,
    ) -> Result<Self, OpenError> {
        // The time makes each path new, so the URL of an old stream does not
        // work. It is not a secret.
        let time = SystemTime::now().duration_since(UNIX_EPOCH);
        let path = format!("/{}.flac", time.unwrap_or_default().as_millis());

        // Check the address before the port opens.
        let url = |port| HttpUrl::parse(&format!("http://{}:{port}{path}", local.ip()), policy);
        url(1).map_err(OpenError::LocalAddress)?;
        let listener = TcpListener::bind(local).await?;
        let url = url(listener.local_addr()?.port()).map_err(OpenError::LocalAddress)?;

        let audio = Arc::new(Audio::default());
        let answer = Answer {
            path: path.into(),
            audio: Arc::clone(&audio),
            request_timeout,
        };
        Ok(Self {
            url,
            audio,
            task: tokio::spawn(serve(listener, amp, answer)),
        })
    }

    /// The URL for the amp.
    pub fn url(&self) -> &HttpUrl {
        &self.url
    }

    /// Adds to the end of the stream.
    ///
    /// This keeps the audio until the amp takes it, so the caller decides how
    /// much memory it needs.
    pub fn send(&self, bytes: Bytes) {
        self.audio.change(|state| state.pieces.push_back(bytes));
    }

    /// Says that the stream has no more audio. The amp still gets the rest.
    pub fn end(&self) {
        self.audio.change(|state| state.is_complete = true);
    }

    /// Whether the amp asked for the stream.
    pub fn was_opened(&self) -> bool {
        self.audio.lock().readers > 0
    }

    /// Closes the port. Call this when the amp plays. The amp keeps the
    /// connection that it has, and the audio before that point is dropped.
    pub fn close_port(&self) {
        self.audio.change(|state| state.is_port_closed = true);
        self.audio.port_closes.notify_one();
    }
}

impl Drop for StreamServer {
    fn drop(&mut self) {
        // This also ends each connection, because the task owns them.
        self.task.abort();
    }
}

/// The address of this computer in the network of the amp.
fn address_facing(amp: Ipv4Addr) -> io::Result<Ipv4Addr> {
    // To connect a UDP socket sends nothing. It only chooses the way.
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.connect((amp, 9))?;
    match socket.local_addr()? {
        SocketAddr::V4(local) => Ok(*local.ip()),
        SocketAddr::V6(_) => Err(io::ErrorKind::AddrNotAvailable.into()),
    }
}

async fn serve(listener: TcpListener, amp: Ipv4Addr, answer: Answer) {
    let mut connections = JoinSet::new();
    let mut handles: VecDeque<AbortHandle> = VecDeque::new();
    loop {
        tokio::select! {
            () = answer.audio.port_closes.notified() => break,
            Some(_) = connections.join_next() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) if peer.ip() == IpAddr::V4(amp) => {
                    handles.retain(|handle| !handle.is_finished());
                    if handles.len() >= MAX_CONNECTIONS
                        && let Some(oldest) = handles.pop_front()
                    {
                        oldest.abort();
                    }
                    handles.push_back(connections.spawn(answer.clone().run(stream)));
                }
                // Another device. This closes the connection.
                Ok(_) => {}
                Err(_) => sleep(ACCEPT_PAUSE).await,
            },
        }
    }
    drop(listener);
    while connections.join_next().await.is_some() {}
}

/// What one connection needs.
#[derive(Clone)]
pub(crate) struct Answer {
    path: Arc<str>,
    audio: Arc<Audio>,
    request_timeout: Duration,
}

type AnswerBody = Either<Reader, Empty<Bytes>>;

impl Answer {
    /// For a stream that has no audio and does not wait for more.
    #[cfg(fuzzing)]
    pub(crate) fn complete(path: Arc<str>, request_timeout: Duration) -> Self {
        let audio = Arc::new(Audio::default());
        audio.change(|state| state.is_complete = true);
        Self {
            path,
            audio,
            request_timeout,
        }
    }

    pub(crate) async fn run(self, stream: impl AsyncRead + AsyncWrite + Unpin) {
        let service = service_fn(|request| ready(Ok::<_, Infallible>(self.reply(&request))));
        // An error means that the amp went away or sent something wrong. The
        // poll of the player shows what the amp does.
        let _ = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(self.request_timeout)
            .max_header_size(MAX_HEAD)
            .keep_alive(false)
            .title_case_headers(true)
            .serve_connection(TokioIo::new(stream), service)
            .await;
    }

    fn reply(&self, request: &Request<Incoming>) -> Response<AnswerBody> {
        if request.method() != Method::GET {
            return refuse(StatusCode::METHOD_NOT_ALLOWED);
        }
        let target = request.uri().path_and_query().map(|target| target.as_str());
        if target != Some(&*self.path) {
            return refuse(StatusCode::NOT_FOUND);
        }
        let Some(reader) = Reader::from_start(&self.audio) else {
            return refuse(StatusCode::NOT_FOUND);
        };
        let mut response = Response::new(Either::Left(reader));
        // The length is not known. In this version, the stream simply ends
        // with the connection. The other way is to send it in chunks, and no
        // test showed that the amp accepts that.
        *response.version_mut() = Version::HTTP_10;
        let headers = response.headers_mut();
        let value = header::HeaderValue::from_static;
        headers.insert(header::CONTENT_TYPE, value("audio/flac"));
        headers.insert(header::CONNECTION, value("close"));
        headers.insert("transfermode.dlna.org", value("Streaming"));
        response
    }
}

fn refuse(status: StatusCode) -> Response<AnswerBody> {
    let mut response = Response::new(Either::Right(Empty::new()));
    *response.status_mut() = status;
    response
}

/// The audio that the amp still needs.
#[derive(Debug, Default)]
struct Audio {
    state: Mutex<AudioState>,
    port_closes: Notify,
}

#[derive(Debug, Default)]
struct AudioState {
    pieces: VecDeque<Bytes>,
    /// How many pieces were dropped from the front.
    dropped: usize,
    is_complete: bool,
    is_port_closed: bool,
    /// How many requests got the stream. Only the last one still gets data.
    readers: u64,
    /// Wakes the last reader.
    waker: Option<Waker>,
}

impl Audio {
    fn lock(&self) -> MutexGuard<'_, AudioState> {
        // No code panics while it has the lock, so the state is always good.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut AudioState)) {
        let mut state = self.lock();
        change(&mut state);
        let waker = state.waker.take();
        drop(state);
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// Reads the stream from its start, for one request.
struct Reader {
    audio: Arc<Audio>,
    number: u64,
    /// How many pieces this reader has taken.
    taken: usize,
}

impl Reader {
    /// Takes the place of the reader before it. `None` after the port closed,
    /// because the start of the stream can be gone.
    fn from_start(audio: &Arc<Audio>) -> Option<Self> {
        let mut number = None;
        audio.change(|state| {
            if !state.is_port_closed {
                state.readers += 1;
                number = Some(state.readers);
            }
        });
        Some(Self {
            audio: Arc::clone(audio),
            number: number?,
            taken: 0,
        })
    }
}

impl Body for Reader {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let reader = self.get_mut();
        let mut state = reader.audio.lock();
        if state.readers != reader.number {
            return Poll::Ready(None);
        }
        if state.is_port_closed {
            // No other request can come, so nobody needs these again.
            while state.dropped < reader.taken && state.pieces.pop_front().is_some() {
                state.dropped += 1;
            }
        }
        let next = reader.taken.saturating_sub(state.dropped);
        if let Some(piece) = state.pieces.get(next) {
            reader.taken += 1;
            return Poll::Ready(Some(Ok(Frame::data(piece.clone()))));
        }
        if state.is_complete {
            return Poll::Ready(None);
        }
        state.waker = Some(context.waker().clone());
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::time::timeout;

    const HERE: Ipv4Addr = Ipv4Addr::LOCALHOST;
    const LIMIT: Duration = Duration::from_secs(5);

    async fn open_for(amp: Ipv4Addr, request_timeout: Duration) -> StreamServer {
        let local = SocketAddrV4::new(HERE, 0);
        let policy = AddressPolicy::PrivateLanAndLoopback;
        StreamServer::open_at(local, amp, request_timeout, policy)
            .await
            .unwrap()
    }

    async fn open() -> StreamServer {
        open_for(HERE, LIMIT).await
    }

    async fn connect(server: &StreamServer) -> TcpStream {
        TcpStream::connect((HERE, server.url().port()))
            .await
            .unwrap()
    }

    async fn ask(server: &StreamServer, method: &str, target: &str) -> TcpStream {
        let mut stream = connect(server).await;
        let request = format!("{method} {target} HTTP/1.1\r\nHost: x\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        stream
    }

    async fn get(server: &StreamServer) -> TcpStream {
        ask(server, "GET", server.url().target()).await
    }

    /// Reads until the text ends with `end`.
    async fn read_to(stream: &mut TcpStream, end: &str) -> String {
        let read = async {
            let mut bytes = Vec::new();
            while !bytes.ends_with(end.as_bytes()) {
                bytes.push(stream.read_u8().await.unwrap());
            }
            String::from_utf8(bytes).unwrap()
        };
        timeout(LIMIT, read).await.unwrap()
    }

    /// Reads until the server closes the connection.
    async fn read_rest(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        // A connection that is cut off can end with an error.
        let _ = timeout(LIMIT, stream.read_to_end(&mut bytes))
            .await
            .unwrap();
        String::from_utf8(bytes).unwrap()
    }

    /// Waits until nothing accepts connections at the port.
    async fn wait_until_closed(port: u16) {
        let closed = async {
            while TcpStream::connect((HERE, port)).await.is_ok() {
                sleep(Duration::from_millis(5)).await;
            }
        };
        timeout(LIMIT, closed).await.unwrap();
    }

    #[tokio::test]
    async fn the_amp_gets_the_audio_as_it_comes() {
        let server = open().await;
        assert!(!server.was_opened());
        server.send(Bytes::from_static(b"one "));
        let mut amp = get(&server).await;

        let head = read_to(&mut amp, "\r\n\r\n").await;
        assert!(head.starts_with("HTTP/1.0 200 OK\r\n"), "{head}");
        assert!(head.contains("\r\nContent-Type: audio/flac\r\n"), "{head}");
        let head = head.to_ascii_lowercase();
        assert!(!head.contains("content-length"), "{head}");
        assert!(!head.contains("transfer-encoding"), "{head}");

        assert_eq!(read_to(&mut amp, "one ").await, "one ");
        assert!(server.was_opened());
        server.send(Bytes::from_static(b"two "));
        assert_eq!(read_to(&mut amp, "two ").await, "two ");
        server.send(Bytes::from_static(b"three"));
        server.end();
        assert_eq!(read_rest(&mut amp).await, "three");
    }

    #[tokio::test]
    async fn the_second_request_starts_again_and_ends_the_first() {
        let server = open().await;
        server.send(Bytes::from_static(b"start "));
        let mut first = get(&server).await;
        read_to(&mut first, "start ").await;

        let mut second = get(&server).await;
        read_to(&mut second, "\r\n\r\nstart ").await;
        assert_eq!(read_rest(&mut first).await, "");
        server.send(Bytes::from_static(b"more"));
        assert_eq!(read_to(&mut second, "more").await, "more");
    }

    #[tokio::test]
    async fn after_the_port_closes_only_the_open_stream_goes_on() {
        let server = open().await;
        for piece in ["a", "b", "c"] {
            server.send(Bytes::from_static(piece.as_bytes()));
        }
        let mut amp = get(&server).await;
        read_to(&mut amp, "abc").await;
        // It is connected already, but it asks too late.
        let mut late = connect(&server).await;
        // The server takes connections in order, so this one waits for that.
        sleep(Duration::from_millis(50)).await;

        server.close_port();
        wait_until_closed(server.url().port()).await;
        let request = format!("GET {} HTTP/1.1\r\nHost: x\r\n\r\n", server.url().target());
        late.write_all(request.as_bytes()).await.unwrap();
        assert!(read_rest(&mut late).await.starts_with("HTTP/1.1 404 "));

        server.send(Bytes::from_static(b"d"));
        assert_eq!(read_to(&mut amp, "d").await, "d");
        server.send(Bytes::from_static(b"e"));
        assert_eq!(read_to(&mut amp, "e").await, "e");
        assert!(server.audio.lock().pieces.len() <= 1, "old audio is kept");
        server.end();
        assert_eq!(read_rest(&mut amp).await, "");
    }

    #[tokio::test]
    async fn another_device_gets_nothing() {
        let server = open_for(Ipv4Addr::new(10, 0, 0, 1), LIMIT).await;
        server.send(Bytes::from_static(b"music"));
        let mut other = connect(&server).await;
        let request = format!("GET {} HTTP/1.1\r\n\r\n", server.url().target());
        // The connection can be closed already.
        let _ = other.write_all(request.as_bytes()).await;
        assert_eq!(read_rest(&mut other).await, "");
        assert!(!server.was_opened());
    }

    #[tokio::test]
    async fn every_other_request_gets_an_empty_error() {
        let server = open().await;
        server.send(Bytes::from_static(b"music"));
        let path = server.url().target().to_string();
        for (method, target, status) in [
            ("HEAD", path.clone(), 405),
            ("POST", path.clone(), 405),
            ("GET", "/".to_string(), 404),
            ("GET", format!("{path}?a"), 404),
            ("GET", format!("/.{path}"), 404),
            ("GET", "/../../etc/passwd".to_string(), 404),
        ] {
            let reply = read_rest(&mut ask(&server, method, &target).await).await;
            assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")), "{reply}");
            assert!(reply.ends_with("\r\n\r\n"), "{reply}");
        }
        assert!(!server.was_opened());
    }

    #[tokio::test]
    async fn a_request_has_a_limit_for_its_size() {
        let server = open().await;
        for (length, status) in [(MAX_HEAD / 2, 404), (MAX_HEAD, 431)] {
            let target = format!("/{}", "a".repeat(length));
            let reply = read_rest(&mut ask(&server, "GET", &target).await).await;
            assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")), "{reply}");
        }
    }

    #[tokio::test]
    async fn a_request_has_a_limit_for_its_time() {
        let server = open_for(HERE, Duration::from_millis(100)).await;
        let started = Instant::now();
        let mut silent = connect(&server).await;
        let mut slow = connect(&server).await;
        slow.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
        read_rest(&mut silent).await;
        read_rest(&mut slow).await;
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(started.elapsed() < LIMIT);
    }

    #[tokio::test]
    async fn a_third_connection_ends_the_oldest() {
        let server = open().await;
        let mut oldest = connect(&server).await;
        let mut second = get(&server).await;
        server.send(Bytes::from_static(b"music"));
        read_to(&mut second, "music").await;
        let started = Instant::now();
        let _third = connect(&server).await;
        assert_eq!(read_rest(&mut oldest).await, "");
        assert!(started.elapsed() < LIMIT / 2);
        server.send(Bytes::from_static(b"more"));
        assert_eq!(read_to(&mut second, "more").await, "more");
    }

    #[tokio::test]
    async fn a_dropped_server_closes_everything() {
        let server = open().await;
        let port = server.url().port();
        server.send(Bytes::from_static(b"music"));
        let mut amp = get(&server).await;
        read_to(&mut amp, "music").await;
        drop(server);
        assert_eq!(read_rest(&mut amp).await, "");
        wait_until_closed(port).await;
    }

    #[tokio::test]
    async fn the_port_opens_only_at_an_allowed_address() {
        let result = StreamServer::open(HERE, None, AddressPolicy::PrivateLan).await;
        let error = UrlError::AddressNotAllowed(HERE);
        assert_eq!(result.err(), Some(OpenError::LocalAddress(error)));
        let policy = AddressPolicy::PrivateLanAndLoopback;
        let server = StreamServer::open(HERE, None, policy).await.unwrap();
        assert_eq!(server.url().host(), HERE);

        let taken = server.url().port();
        let result = StreamServer::open(HERE, Some(taken), policy).await;
        assert_eq!(result.err(), Some(OpenError::Io(io::ErrorKind::AddrInUse)));
    }

    #[test]
    fn the_limits_match_the_threat_model() {
        assert_eq!(MAX_CONNECTIONS, 2);
        assert_eq!(MAX_HEAD, 4096);
        assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(5));
    }
}
