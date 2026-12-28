//! Gets a file from the media server in pieces.
//!
//! The amp plays for minutes, and this reads only as fast as its caller asks.
//! So a file has no limit for the total time, and the connection can break in
//! the middle. The reader then asks for the rest.

use std::time::Duration;

use bytes::Bytes;
use hyper::header;
use tokio::time::{sleep, timeout};

use crate::address::HttpUrl;
use crate::http::{self, HttpError, OpenReply};

const OK: u16 = 200;
const PARTIAL_CONTENT: u16 = 206;

/// How many times in a row to try again without any new data.
const MAX_RETRIES: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Waits {
    connect: Duration,
    /// For the start of a reply, and for each piece of it.
    piece: Duration,
    /// Before the next try.
    pause: Duration,
}

const WAITS: Waits = Waits {
    connect: Duration::from_secs(3),
    piece: Duration::from_secs(10),
    pause: Duration::from_secs(1),
};

/// One file on the media server.
#[derive(Debug)]
pub struct TrackReader {
    url: HttpUrl,
    waits: Waits,
    /// How many bytes the caller has.
    position: u64,
    /// The length of the whole file, if the server gave it.
    length: Option<u64>,
    reply: Option<OpenReply>,
    failures: u32,
    is_done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackError {
    /// The server refused the request.
    Status(u16),
    /// The connection broke, and the server cannot send only the rest.
    CannotContinue,
    /// The connection broke, and now the file is another one.
    FileChanged,
    /// The last of several failures in a row.
    Connection(HttpError),
}

impl TrackError {
    /// Whether the server is away, so that the same request can work later.
    /// `dlna-rs` answers 503 until its first scan ends.
    pub fn is_outage(&self) -> bool {
        matches!(self, Self::Status(503) | Self::Connection(_))
    }
}

enum Failure {
    /// Another try can help.
    Broken(HttpError),
    Final(TrackError),
}

impl TrackReader {
    /// Sends nothing yet.
    pub fn new(url: HttpUrl) -> Self {
        Self::with_waits(url, WAITS)
    }

    /// Starts in the middle of a file of this length.
    pub(crate) fn from_byte(url: HttpUrl, position: u64, length: u64) -> Self {
        Self {
            position,
            length: Some(length),
            ..Self::new(url)
        }
    }

    /// The length of the whole file. It is known after the first piece, if
    /// the server gives it.
    pub(crate) fn length(&self) -> Option<u64> {
        self.length
    }

    fn with_waits(url: HttpUrl, waits: Waits) -> Self {
        Self {
            url,
            waits,
            position: 0,
            length: None,
            reply: None,
            failures: 0,
            is_done: false,
        }
    }

    /// The next piece, or `None` at the end of the file and after an error.
    ///
    /// A dropped future loses no data. But the next call then waits from the
    /// start again, and it also connects again if no reply came yet.
    pub async fn next_piece(&mut self) -> Result<Option<Bytes>, TrackError> {
        while !self.is_done {
            match self.try_piece().await {
                Ok(Some(piece)) => {
                    self.position += piece.len() as u64;
                    self.failures = 0;
                    return Ok(Some(piece));
                }
                Ok(None) => self.is_done = true,
                Err(Failure::Final(error)) => {
                    self.finish();
                    return Err(error);
                }
                Err(Failure::Broken(error)) => {
                    self.reply = None;
                    self.failures += 1;
                    if self.failures > MAX_RETRIES {
                        self.finish();
                        return Err(TrackError::Connection(error));
                    }
                    sleep(self.waits.pause).await;
                }
            }
        }
        Ok(None)
    }

    fn finish(&mut self) {
        self.reply = None;
        self.is_done = true;
    }

    async fn try_piece(&mut self) -> Result<Option<Bytes>, Failure> {
        let reply = match &mut self.reply {
            Some(reply) => reply,
            None => {
                let open = http::open(&self.url, self.position, self.waits.connect);
                let reply = within(self.waits.piece, open).await?;
                let length = check_start(&reply, self.position, self.length);
                self.length = length.map_err(Failure::Final)?;
                self.reply.insert(reply)
            }
        };
        let piece = within(self.waits.piece, reply.next_piece()).await?;
        let is_complete = self.length.is_none_or(|length| self.position >= length);
        if piece.is_none() && !is_complete {
            let error = HttpError::Protocol("the file ended early".to_string());
            return Err(Failure::Broken(error));
        }
        Ok(piece)
    }
}

async fn within<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, HttpError>>,
) -> Result<T, Failure> {
    timeout(limit, work)
        .await
        .unwrap_or(Err(HttpError::Timeout))
        .map_err(Failure::Broken)
}

/// Checks that a reply starts at `position` of the same file. Gives the length
/// of the whole file, if it is known.
fn check_start(
    reply: &OpenReply,
    position: u64,
    known_length: Option<u64>,
) -> Result<Option<u64>, TrackError> {
    match (reply.status, position) {
        (OK, 0) => {
            let length = reply.length();
            // This can be the second try, before any data came.
            check_length(known_length, length)
        }
        (OK, _) => Err(TrackError::CannotContinue),
        (PARTIAL_CONTENT, 1..) => {
            let (start, length) = reply
                .headers
                .get(header::CONTENT_RANGE)
                .and_then(|value| read_content_range(value.to_str().ok()?))
                .ok_or(TrackError::CannotContinue)?;
            if start != position {
                return Err(TrackError::CannotContinue);
            }
            check_length(known_length, length)
        }
        (status, _) => Err(TrackError::Status(status)),
    }
}

fn check_length(known: Option<u64>, found: Option<u64>) -> Result<Option<u64>, TrackError> {
    match (known, found) {
        (Some(known), Some(found)) if known != found => Err(TrackError::FileChanged),
        _ => Ok(known.or(found)),
    }
}

/// Reads `bytes 100-199/200`. The length can be `*`, which means "not known".
fn read_content_range(text: &str) -> Option<(u64, Option<u64>)> {
    let (range, length) = text.strip_prefix("bytes ")?.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    let length = if length == "*" {
        None
    } else {
        Some(length.parse().ok()?)
    };
    Some((start.parse().ok()?, length))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::AddressPolicy;
    use crate::test_support::reply_in_turn;
    use std::net::Ipv4Addr;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    const SHORT: Waits = Waits {
        connect: Duration::from_secs(2),
        piece: Duration::from_millis(300),
        pause: Duration::from_millis(1),
    };

    fn whole(length: usize, sent: &str) -> Vec<u8> {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n{sent}").into_bytes()
    }

    fn part(range: &str, length: usize, sent: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range}\r\nContent-Length: {length}\r\n\r\n{sent}"
        )
        .into_bytes()
    }

    async fn read_all(url: HttpUrl) -> (String, Result<(), TrackError>) {
        let mut reader = TrackReader::with_waits(url, SHORT);
        let mut text = String::new();
        let result = loop {
            match reader.next_piece().await {
                Ok(Some(piece)) => text.push_str(std::str::from_utf8(&piece).unwrap()),
                Ok(None) => break Ok(()),
                Err(error) => break Err(error),
            }
        };
        assert_eq!(reader.next_piece().await, Ok(None));
        (text, result)
    }

    /// The text that arrived, the result, and the `Range` of each request.
    async fn read_from(
        replies: Vec<Vec<u8>>,
    ) -> (String, Result<(), TrackError>, Vec<Option<String>>) {
        let (url, serve) = reply_in_turn(replies).await;
        let both = async { tokio::join!(serve, read_all(url)) };
        let (requests, (text, result)) = timeout(Duration::from_secs(10), both).await.unwrap();
        let ranges = requests
            .iter()
            .map(|request| {
                let line = request.lines().find(|line| line.starts_with("Range: "))?;
                Some(line["Range: ".len()..].to_string())
            })
            .collect();
        (text, result, ranges)
    }

    fn range(text: &str) -> Option<String> {
        Some(text.to_string())
    }

    #[tokio::test]
    async fn a_whole_file_needs_one_request() {
        for reply in [
            whole(10, "0123456789"),
            b"HTTP/1.1 200 OK\r\n\r\n0123456789".to_vec(),
        ] {
            let (text, result, ranges) = read_from(vec![reply]).await;
            assert_eq!((text.as_str(), result), ("0123456789", Ok(())));
            assert_eq!(ranges, [None]);
        }
    }

    #[tokio::test]
    async fn a_broken_file_goes_on_where_it_stopped() {
        let (text, result, ranges) = read_from(vec![
            whole(10, "012"),
            part("3-9/10", 7, "34"),
            part("5-9/*", 5, "56789"),
        ])
        .await;
        assert_eq!((text.as_str(), result), ("0123456789", Ok(())));
        assert_eq!(ranges, [None, range("bytes=3-"), range("bytes=5-")]);
    }

    #[tokio::test]
    async fn a_part_that_ends_too_soon_is_not_the_end_of_the_file() {
        // The part itself is complete, but the file is not.
        let (text, result, _) = read_from(vec![
            whole(10, "012"),
            part("3-4/10", 2, "34"),
            part("5-9/10", 5, "56789"),
        ])
        .await;
        assert_eq!((text.as_str(), result), ("0123456789", Ok(())));
    }

    #[tokio::test]
    async fn new_data_resets_the_count_of_failures() {
        let mut replies = vec![whole(8, "0")];
        for at in 1..8 {
            replies.push(part(&format!("{at}-7/8"), 8 - at, &at.to_string()));
        }
        let (text, result, _) = read_from(replies).await;
        assert_eq!((text.as_str(), result), ("01234567", Ok(())));
    }

    #[test]
    fn only_a_server_that_is_away_can_come_back() {
        for (error, expected) in [
            (TrackError::Status(503), true),
            (TrackError::Connection(HttpError::Timeout), true),
            (TrackError::Status(404), false),
            (TrackError::Status(500), false),
            (TrackError::FileChanged, false),
            (TrackError::CannotContinue, false),
        ] {
            assert_eq!(error.is_outage(), expected, "{error:?}");
        }
    }

    #[tokio::test]
    async fn failures_in_a_row_end_the_file() {
        let nothing = part("3-9/10", 7, "");
        let (text, result, ranges) = read_from(vec![
            whole(10, "012"),
            nothing.clone(),
            nothing.clone(),
            nothing,
        ])
        .await;
        assert_eq!(text, "012");
        assert!(matches!(
            result,
            Err(TrackError::Connection(HttpError::Protocol(_)))
        ));
        assert_eq!(ranges.len(), 4);
    }

    #[tokio::test]
    async fn a_server_that_cannot_continue_is_an_error() {
        for reply in [
            whole(10, "0123456789"),
            part("0-9/10", 10, "0123456789"),
            part("three-9/10", 7, "3456789"),
            b"HTTP/1.1 206 Partial Content\r\n\r\n3456789".to_vec(),
        ] {
            let (text, result, _) = read_from(vec![whole(10, "012"), reply]).await;
            assert_eq!(text, "012");
            assert_eq!(result, Err(TrackError::CannotContinue));
        }
    }

    #[tokio::test]
    async fn a_file_that_changed_is_an_error() {
        let (text, result, _) =
            read_from(vec![whole(10, "012"), part("3-10/11", 8, "3456789a")]).await;
        assert_eq!(text, "012");
        assert_eq!(result, Err(TrackError::FileChanged));
        let result = read_from(vec![whole(10, ""), whole(11, "0123456789a")])
            .await
            .1;
        assert_eq!(result, Err(TrackError::FileChanged));
    }

    #[tokio::test]
    async fn a_refusal_is_not_tried_again() {
        for status in [206, 302, 404, 500] {
            let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\n\r\n");
            let (_, result, ranges) = read_from(vec![reply.into_bytes()]).await;
            assert_eq!(result, Err(TrackError::Status(status)));
            assert_eq!(ranges.len(), 1);
        }
    }

    #[tokio::test]
    async fn each_piece_has_a_limit_but_the_whole_file_has_none() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/");
        let url = HttpUrl::parse(&url, AddressPolicy::PrivateLanAndLoopback).unwrap();
        let serve = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.write_all(&whole(11, "")).await.unwrap();
            for _ in 0..10 {
                sleep(SHORT.piece / 6).await;
                stream.write_all(b"a").await.unwrap();
            }
            // Then silence. The reader must close this and ask again.
            let (mut second, _) = listener.accept().await.unwrap();
            second.write_all(&part("10-10/11", 1, "b")).await.unwrap();
            stream
        };
        let started = std::time::Instant::now();
        let both = async { tokio::join!(serve, read_all(url)) };
        let (_, (text, result)) = timeout(Duration::from_secs(10), both).await.unwrap();
        assert_eq!((text.as_str(), result), ("aaaaaaaaaab", Ok(())));
        assert!(started.elapsed() > SHORT.piece * 2);
    }

    #[tokio::test]
    async fn a_dropped_call_loses_nothing() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/");
        let url = HttpUrl::parse(&url, AddressPolicy::PrivateLanAndLoopback).unwrap();
        let serve = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            stream.write_all(&whole(6, "0")).await.unwrap();
            for digit in ["1", "2", "3", "4", "5"] {
                sleep(Duration::from_millis(20)).await;
                stream.write_all(digit.as_bytes()).await.unwrap();
            }
        };
        let read = async {
            let mut reader = TrackReader::with_waits(url, SHORT);
            let first = reader.next_piece().await.unwrap().unwrap();
            let mut text = String::from_utf8(first.to_vec()).unwrap();
            let mut dropped = 0;
            loop {
                tokio::select! {
                    piece = reader.next_piece() => match piece.unwrap() {
                        Some(piece) => text.push_str(std::str::from_utf8(&piece).unwrap()),
                        None => break (text, dropped),
                    },
                    () = sleep(Duration::from_millis(1)) => dropped += 1,
                }
            }
        };
        let both = async { tokio::join!(serve, read) };
        let (_, (text, dropped)) = timeout(Duration::from_secs(10), both).await.unwrap();
        assert_eq!(text, "012345");
        assert!(dropped > 0);
    }

    #[test]
    fn a_content_range_is_read() {
        assert_eq!(read_content_range("bytes 5-9/10"), Some((5, Some(10))));
        assert_eq!(read_content_range("bytes 5-9/*"), Some((5, None)));
        for bad in [
            "",
            "bytes */10",
            "bytes 5-9",
            "items 5-9/10",
            "bytes -9/10",
            "bytes 5-9/x",
        ] {
            assert_eq!(read_content_range(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_waits_match_the_threat_model() {
        assert_eq!(WAITS.connect, Duration::from_secs(3));
        assert_eq!(WAITS.piece, Duration::from_secs(10));
        assert_eq!(MAX_RETRIES, 3);
    }
}
