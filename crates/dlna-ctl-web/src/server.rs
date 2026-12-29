//! The port, the connections, and the reply to each request.

use std::convert::Infallible;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::header::{
    ALLOW, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderName, HeaderValue,
    REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::Semaphore;
use tokio::time::sleep;

use crate::config::{Network, Settings};
use crate::patient::Patient;
use crate::rules::{Hosts, Refusal, Route, page_policy};

/// One more is closed at once.
const MAX_CONNECTIONS: usize = 64;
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
}

type ReplyBody = Full<Bytes>;

impl Server {
    /// This must run inside a Tokio runtime.
    pub fn open(settings: &Settings) -> io::Result<Self> {
        Self::open_with(settings, LIMITS)
    }

    fn open_with(settings: &Settings, limits: Limits) -> io::Result<Self> {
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
        async move { Ok::<_, Infallible>(desk.answer(request)) }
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
    fn answer(&self, request: Request<Incoming>) -> Response<ReplyBody> {
        let route = self
            .hosts
            .check(request.method(), request.uri(), request.headers());
        let mut response = match route {
            Ok(Route::File(file)) => {
                let mut response = Response::new(Full::from(file.content));
                let policy = HeaderValue::try_from(page_policy(None));
                // The text is always plain ASCII.
                if let Ok(policy) = policy {
                    set(&mut response, CONTENT_SECURITY_POLICY, policy);
                }
                set(
                    &mut response,
                    CONTENT_TYPE,
                    HeaderValue::from_static(file.kind),
                );
                // A new version of the program has a new page.
                set(
                    &mut response,
                    CACHE_CONTROL,
                    HeaderValue::from_static("no-cache"),
                );
                response
            }
            Ok(Route::Request | Route::Events) => text(StatusCode::NOT_IMPLEMENTED, "Not yet."),
            Err(refusal) => refuse(refusal),
        };
        let value = HeaderValue::from_static;
        set(&mut response, X_CONTENT_TYPE_OPTIONS, value("nosniff"));
        set(&mut response, REFERRER_POLICY, value("no-referrer"));
        response
    }
}

fn refuse(refusal: Refusal) -> Response<ReplyBody> {
    let mut response = text(refusal.status(), refusal.text());
    if let Refusal::WrongMethod(allowed) = refusal {
        set(&mut response, ALLOW, HeaderValue::from_static(allowed));
    }
    response
}

fn text(status: StatusCode, text: &'static str) -> Response<ReplyBody> {
    let mut response = Response::new(Full::from(text));
    *response.status_mut() = status;
    let kind = HeaderValue::from_static("text/plain; charset=utf-8");
    set(&mut response, CONTENT_TYPE, kind);
    response
}

fn set<B>(response: &mut Response<B>, name: HeaderName, value: HeaderValue) {
    response.headers_mut().insert(name, value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::{Instant, timeout};

    const LONG: Duration = Duration::from_secs(20);

    /// Short enough for a test.
    const SHORT: Limits = Limits {
        request: Duration::from_millis(200),
        reply: Duration::from_millis(200),
    };

    /// The address of a server that runs.
    fn start(network: Network, limits: Limits) -> SocketAddr {
        let settings = Settings {
            address: Ipv4Addr::LOCALHOST,
            port: 0,
            names: Vec::new(),
            network,
        };
        let server = Server::open_with(&settings, limits).unwrap();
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
}
