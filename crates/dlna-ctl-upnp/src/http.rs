//! A small HTTP client for devices that are not trusted.
//!
//! It opens one connection for each request, to the address in an
//! [`HttpUrl`]. It does not follow redirects, look up names or read proxy
//! settings, because nothing here does any of those things. See
//! `docs/THREAT_MODEL.md`.

use std::io;
use std::net::SocketAddrV4;
use std::pin::pin;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Incoming};
use hyper::client::conn::http1;
use hyper::{HeaderMap, Request, header};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::address::HttpUrl;

/// The limit for the status line and the headers of a reply, in bytes.
const MAX_HEAD: usize = 16 * 1024;

/// What one request may cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The longest body that is accepted, in bytes.
    pub max_body: usize,
    pub connect_timeout: Duration,
    /// The limit for the whole request, with the connect time.
    pub total_timeout: Duration,
}

impl Limits {
    /// For a device description or a service description.
    pub const DESCRIPTION: Self = Self::with_max_body(64 * 1024);
    /// For one page of a `Browse` reply.
    pub const BROWSE_PAGE: Self = Self::with_max_body(4 * 1024 * 1024);
    /// For any other SOAP reply.
    pub const SOAP_REPLY: Self = Self::with_max_body(64 * 1024);

    const fn with_max_body(max_body: usize) -> Self {
        Self {
            max_body,
            connect_timeout: Duration::from_secs(3),
            total_timeout: Duration::from_secs(10),
        }
    }
}

/// A complete reply, with any status.
///
/// The status is not an error here, because UPnP sends its faults as a body
/// with status 500.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// The URL or a header cannot go into a request. Nothing was sent.
    BadRequest,
    /// No connection. The device did not get the request.
    Connect(io::ErrorKind),
    /// A limit in [`Limits`] ran out. The device may have got the request.
    Timeout,
    /// The body is longer than [`Limits::max_body`].
    TooLarge,
    /// The reply is not valid HTTP, or it ended too early. The text says what
    /// the HTTP library found, and contains nothing from the device.
    Protocol(String),
}

/// Gets a document, such as a device description.
pub async fn get(url: &HttpUrl, limits: Limits) -> Result<Reply, HttpError> {
    let request = Request::get(url.target())
        .header(header::HOST, host_header(url))
        .header(header::CONNECTION, "close")
        .body(Full::default())
        .map_err(|_| HttpError::BadRequest)?;
    send(url, request, limits).await
}

/// Calls a SOAP action. `action` is the service type and the action name, as
/// in `urn:schemas-upnp-org:service:AVTransport:1#Play`.
pub async fn post_soap(
    url: &HttpUrl,
    action: &str,
    envelope: String,
    limits: Limits,
) -> Result<Reply, HttpError> {
    let request = Request::post(url.target())
        .header(header::HOST, host_header(url))
        .header(header::CONNECTION, "close")
        .header(header::CONTENT_TYPE, r#"text/xml; charset="utf-8""#)
        .header("SOAPACTION", format!("\"{action}\""))
        .body(Full::from(envelope))
        .map_err(|_| HttpError::BadRequest)?;
    send(url, request, limits).await
}

fn host_header(url: &HttpUrl) -> String {
    format!("{}:{}", url.host(), url.port())
}

async fn send(
    url: &HttpUrl,
    request: Request<Full<Bytes>>,
    limits: Limits,
) -> Result<Reply, HttpError> {
    let whole_request = async {
        let stream = connect(url, limits.connect_timeout).await?;
        let mut reply = OpenReply::receive(stream, request).await?;
        Ok(Reply {
            status: reply.status,
            body: reply.read_all(limits.max_body).await?,
        })
    };
    timeout(limits.total_timeout, whole_request)
        .await
        .unwrap_or(Err(HttpError::Timeout))
}

/// Starts to get a file, from the byte at `start` to its end.
pub(crate) async fn open(
    url: &HttpUrl,
    start: u64,
    connect_timeout: Duration,
) -> Result<OpenReply, HttpError> {
    let mut request = Request::get(url.target())
        .header(header::HOST, host_header(url))
        .header(header::CONNECTION, "close");
    if start > 0 {
        request = request.header(header::RANGE, format!("bytes={start}-"));
    }
    let request = request
        .body(Full::default())
        .map_err(|_| HttpError::BadRequest)?;
    OpenReply::receive(connect(url, connect_timeout).await?, request).await
}

async fn connect(url: &HttpUrl, limit: Duration) -> Result<TcpStream, HttpError> {
    let address = SocketAddrV4::new(url.host(), url.port());
    timeout(limit, TcpStream::connect(address))
        .await
        .map_err(|_| HttpError::Timeout)?
        .map_err(|error| HttpError::Connect(error.kind()))
}

type Connection = http1::Connection<TokioIo<TcpStream>, Full<Bytes>>;

/// A reply whose body still arrives.
///
/// The connection does its work only while something polls it. This does that
/// here and not in a task. So a timeout also closes the socket, and a device
/// cannot send more than the caller reads.
#[derive(Debug)]
pub(crate) struct OpenReply {
    pub(crate) status: u16,
    pub(crate) headers: HeaderMap,
    body: Incoming,
    /// `None` after it ended. The body can still have data to read then.
    connection: Option<Connection>,
}

impl OpenReply {
    async fn receive(stream: TcpStream, request: Request<Full<Bytes>>) -> Result<Self, HttpError> {
        let (mut sender, connection) = http1::Builder::new()
            // Case has no meaning in a header name, but a simple device can
            // expect the usual form, such as `Content-Length`.
            .title_case_headers(true)
            .max_buf_size(MAX_HEAD)
            .handshake(TokioIo::new(stream))
            .await
            .map_err(protocol_error)?;
        let mut connection = Some(connection);
        let reply = run_with(&mut connection, sender.send_request(request))
            .await
            .map_err(protocol_error)?;
        let (head, body) = reply.into_parts();
        Ok(Self {
            status: head.status.as_u16(),
            headers: head.headers,
            body,
            connection,
        })
    }

    /// The length of the body, if the device gave one.
    pub(crate) fn length(&self) -> Option<u64> {
        self.body.size_hint().exact()
    }

    /// The next part of the body, or `None` at its end. It is safe to drop
    /// the future and to call this again.
    pub(crate) async fn next_piece(&mut self) -> Result<Option<Bytes>, HttpError> {
        while let Some(frame) = run_with(&mut self.connection, self.body.frame()).await {
            // The other kind of frame has headers that come after the body.
            if let Ok(data) = frame.map_err(protocol_error)?.into_data() {
                return Ok(Some(data));
            }
        }
        Ok(None)
    }

    /// Counts the bytes that arrive, because `Content-Length` can lie.
    async fn read_all(&mut self, max_body: usize) -> Result<Vec<u8>, HttpError> {
        let mut bytes = Vec::new();
        while let Some(piece) = self.next_piece().await? {
            if piece.len() > max_body - bytes.len() {
                return Err(HttpError::TooLarge);
            }
            bytes.extend_from_slice(&piece);
        }
        Ok(bytes)
    }
}

/// Waits for `work`, and lets the connection do its part of it.
async fn run_with<T>(connection: &mut Option<Connection>, work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    if let Some(running) = connection {
        tokio::select! {
            output = &mut work => return output,
            // An error here also reaches the reply.
            _ = running => *connection = None,
        }
    }
    work.await
}

fn protocol_error(error: hyper::Error) -> HttpError {
    HttpError::Protocol(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::AddressPolicy;
    use std::net::Ipv4Addr;
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const TEST_LIMITS: Limits = Limits {
        max_body: 100,
        connect_timeout: Duration::from_secs(5),
        total_timeout: Duration::from_secs(5),
    };

    fn url(port: u16, target: &str) -> HttpUrl {
        HttpUrl::parse(
            &format!("http://127.0.0.1:{port}{target}"),
            AddressPolicy::PrivateLanAndLoopback,
        )
        .unwrap()
    }

    async fn listen() -> (TcpListener, u16) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        (listener, port)
    }

    /// Reads one request, with its body if it has one.
    async fn read_request(stream: &mut TcpStream) -> String {
        let mut request = Vec::new();
        loop {
            let mut chunk = [0; 1024];
            let count = stream.read(&mut chunk).await.unwrap();
            request.extend_from_slice(&chunk[..count]);
            let text = String::from_utf8(request.clone()).unwrap();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Length: "))
                    .map_or(0, |length| length.parse().unwrap());
                if body.len() >= length {
                    return text;
                }
            }
            assert_ne!(count, 0, "the request ended early: {text}");
        }
    }

    /// Sends `reply` as it is, closes the connection, and returns the request
    /// that arrived with the result of the client.
    async fn get_from_device(reply: impl AsRef<[u8]>) -> (String, Result<Reply, HttpError>) {
        let (listener, port) = listen().await;
        let device = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            // The client may close first, for example after too many bytes.
            let _ = stream.write_all(reply.as_ref()).await;
            request
        };
        let target = url(port, "/description.xml?v=1");
        tokio::join!(device, get(&target, TEST_LIMITS))
    }

    fn ok(body: &str) -> Result<Reply, HttpError> {
        Ok(Reply {
            status: 200,
            body: body.into(),
        })
    }

    #[tokio::test]
    async fn get_sends_the_target_and_returns_the_body() {
        let (request, reply) =
            get_from_device("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello").await;
        assert_eq!(reply, ok("hello"));
        assert!(request.starts_with("GET /description.xml?v=1 HTTP/1.1\r\n"));
        assert!(request.contains("\r\nHost: 127.0.0.1:"));
    }

    #[tokio::test]
    async fn post_sends_the_soap_headers_and_returns_a_fault_with_its_body() {
        let (listener, port) = listen().await;
        let device = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await;
            let fault = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\n\r\nfault";
            stream.write_all(fault.as_bytes()).await.unwrap();
            request
        };
        let target = url(port, "/control");
        let call = post_soap(&target, "urn:x:1#Play", "<é/>".to_string(), TEST_LIMITS);
        let (request, reply) = tokio::join!(device, call);

        assert!(request.starts_with("POST /control HTTP/1.1\r\n"));
        assert!(request.contains("\r\nContent-Type: text/xml; charset=\"utf-8\"\r\n"));
        assert!(request.contains("\r\nSoapaction: \"urn:x:1#Play\"\r\n"));
        assert!(request.contains("\r\nContent-Length: 5\r\n"));
        assert!(request.ends_with("\r\n\r\n<é/>"));
        assert_eq!(
            reply,
            Ok(Reply {
                status: 500,
                body: b"fault".to_vec(),
            })
        );
    }

    #[tokio::test]
    async fn an_action_cannot_add_a_header() {
        let result = post_soap(&url(9, "/"), "a\r\nX: y", String::new(), TEST_LIMITS).await;
        assert_eq!(result, Err(HttpError::BadRequest));
    }

    #[tokio::test]
    async fn a_body_can_be_chunked_or_end_with_the_connection() {
        let chunked =
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nhel\r\n2\r\nlo\r\n0\r\n\r\n";
        assert_eq!(get_from_device(chunked).await.1, ok("hello"));
        let until_close = "HTTP/1.0 200 OK\r\n\r\nhello";
        assert_eq!(get_from_device(until_close).await.1, ok("hello"));
    }

    #[tokio::test]
    async fn the_body_limit_counts_bytes_for_every_kind_of_body() {
        let fits = "a".repeat(100);
        let too_long = "a".repeat(101);
        let with_length = |body: &str| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
        };
        let chunked = |body: &str| {
            let chunks: String = body.chars().map(|c| format!("1\r\n{c}\r\n")).collect();
            format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{chunks}0\r\n\r\n")
        };
        let until_close = |body: &str| format!("HTTP/1.1 200 OK\r\n\r\n{body}");

        for reply in [with_length(&fits), chunked(&fits), until_close(&fits)] {
            assert_eq!(get_from_device(reply).await.1, ok(&fits));
        }
        for reply in [
            with_length(&too_long),
            chunked(&too_long),
            until_close(&too_long),
        ] {
            assert_eq!(get_from_device(reply).await.1, Err(HttpError::TooLarge));
        }
    }

    #[tokio::test]
    async fn a_wrong_content_length_does_not_get_past_the_limit() {
        // Too large a claim: the body ends early.
        let short = "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nhello";
        let result = get_from_device(short).await.1;
        assert!(matches!(result, Err(HttpError::Protocol(_))), "{result:?}");

        // Too small a claim: the rest is not read.
        let long = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello{}",
            "a".repeat(500)
        );
        assert_eq!(get_from_device(long).await.1, ok("hello"));
    }

    #[tokio::test]
    async fn a_reply_that_is_not_http_is_an_error() {
        for reply in ["", "\0\x01\x02\r\n\r\n", "HTTP/1.1 200 OK\r\nX"] {
            let result = get_from_device(reply).await.1;
            assert!(matches!(result, Err(HttpError::Protocol(_))), "{result:?}");
        }
    }

    #[tokio::test]
    async fn the_head_of_a_reply_has_a_limit() {
        // Both replies are complete, so only the limit can refuse one.
        let with_header = |length| {
            let value = "a".repeat(length);
            format!("HTTP/1.1 200 OK\r\nX: {value}\r\nContent-Length: 5\r\n\r\nhello")
        };
        let fits = get_from_device(with_header(MAX_HEAD / 2)).await.1;
        assert_eq!(fits, ok("hello"));
        let result = get_from_device(with_header(MAX_HEAD * 2)).await.1;
        assert!(matches!(result, Err(HttpError::Protocol(_))), "{result:?}");
    }

    #[tokio::test]
    async fn a_redirect_is_returned_and_not_followed() {
        let (other, other_port) = listen().await;
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{other_port}/\r\nContent-Length: 0\r\n\r\n"
        );
        let reply = get_from_device(redirect).await.1.unwrap();
        assert_eq!(reply.status, 302);

        let visit = timeout(Duration::from_millis(100), other.accept()).await;
        assert!(visit.is_err(), "the client followed the redirect");
    }

    #[tokio::test]
    async fn a_device_that_sends_slowly_hits_the_total_timeout_and_is_cut_off() {
        let (listener, port) = listen().await;
        let limits = Limits {
            total_timeout: Duration::from_millis(200),
            ..TEST_LIMITS
        };
        // One byte at a time, so each single read is quick.
        let device = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            read_request(&mut stream).await;
            let head = b"HTTP/1.1 200 OK\r\nContent-Length: 90\r\n\r\n";
            stream.write_all(head).await.unwrap();
            while stream.write_all(b"a").await.is_ok() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let target = url(port, "/");
        let started = Instant::now();
        // The device stops only when the client closes the socket.
        let both = async { tokio::join!(device, get(&target, limits)).1 };
        let result = timeout(Duration::from_secs(5), both).await.unwrap();
        assert_eq!(result, Err(HttpError::Timeout));
        assert!(started.elapsed() >= Duration::from_millis(200));
    }

    #[tokio::test]
    async fn a_device_that_never_replies_hits_the_total_timeout() {
        let (_listener, port) = listen().await;
        let limits = Limits {
            total_timeout: Duration::from_millis(100),
            ..TEST_LIMITS
        };
        let result = get(&url(port, "/"), limits).await;
        assert_eq!(result, Err(HttpError::Timeout));
    }

    // Linux ignores new connections when the queue of a listener is full. Other
    // systems can do something else, so this way to test works only there.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_connection_that_never_opens_hits_the_connect_timeout() {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        let listener = socket.listen(0).unwrap();
        let address = listener.local_addr().unwrap();
        let _fills_the_queue = TcpStream::connect(address).await.unwrap();

        let limits = Limits {
            connect_timeout: Duration::from_millis(100),
            ..TEST_LIMITS
        };
        let started = Instant::now();
        let result = get(&url(address.port(), "/"), limits).await;
        assert_eq!(result, Err(HttpError::Timeout));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn a_closed_port_is_a_connect_error() {
        let (listener, port) = listen().await;
        drop(listener);
        assert_eq!(
            get(&url(port, "/"), TEST_LIMITS).await,
            Err(HttpError::Connect(io::ErrorKind::ConnectionRefused))
        );
    }

    #[test]
    fn the_limits_match_the_threat_model() {
        for (limits, max_body) in [
            (Limits::DESCRIPTION, 65_536),
            (Limits::BROWSE_PAGE, 4_194_304),
            (Limits::SOAP_REPLY, 65_536),
        ] {
            assert_eq!(limits.max_body, max_body);
            assert_eq!(limits.connect_timeout, Duration::from_secs(3));
            assert_eq!(limits.total_timeout, Duration::from_secs(10));
        }
    }
}
