//! Reads lines from the other side, with a limit.

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt};

/// How much memory to reserve for each read.
const PIECE: usize = 16 * 1024;

/// Cuts a stream of bytes into lines.
///
/// A line that is too long is an error as soon as the limit is passed. So the
/// other side cannot fill the memory.
#[derive(Debug)]
pub struct LineReader<R> {
    input: R,
    limit: usize,
    buffer: Vec<u8>,
    /// There is no line break before this place.
    searched: usize,
}

impl<R: AsyncRead + Unpin> LineReader<R> {
    /// `limit` is the most bytes of a line, with its line break.
    pub fn new(input: R, limit: usize) -> Self {
        Self {
            input,
            limit,
            buffer: Vec::new(),
            searched: 0,
        }
    }

    /// The next line, with its line break. `None` at the end of the input.
    ///
    /// To drop the future loses nothing. The next call goes on.
    pub async fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(line) = self.take()? {
                return Ok(Some(line));
            }
            if !self.fill().await? {
                return Ok(None);
            }
        }
    }

    /// The bytes that are here, and that no line has.
    pub fn buffered(&self) -> &[u8] {
        &self.buffer
    }

    /// A line that is already here.
    pub(crate) fn take(&mut self) -> io::Result<Option<Vec<u8>>> {
        let new = self.buffer.iter().skip(self.searched);
        let end = new.take_while(|byte| **byte != b'\n').count() + self.searched;
        let has_line = end < self.buffer.len();
        if end >= self.limit {
            let text = "the message is too long";
            return Err(io::Error::new(io::ErrorKind::InvalidData, text));
        }
        if !has_line {
            self.searched = end;
            return Ok(None);
        }
        let rest = self.buffer.split_off(end + 1);
        self.searched = 0;
        Ok(Some(std::mem::replace(&mut self.buffer, rest)))
    }

    /// Waits for more bytes. False at the end of the input.
    pub(crate) async fn fill(&mut self) -> io::Result<bool> {
        self.buffer.reserve(PIECE);
        if self.input.read_buf(&mut self.buffer).await? > 0 {
            return Ok(true);
        }
        if self.buffer.is_empty() {
            return Ok(false);
        }
        let text = "the last message is not complete";
        Err(io::Error::new(io::ErrorKind::UnexpectedEof, text))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::AsyncWriteExt;
    use tokio::time::timeout;

    use super::*;

    async fn lines(input: &[u8], limit: usize) -> (Vec<Vec<u8>>, Option<io::ErrorKind>) {
        let mut reader = LineReader::new(input, limit);
        let mut lines = Vec::new();
        loop {
            match reader.next().await {
                Ok(Some(line)) => lines.push(line),
                Ok(None) => return (lines, None),
                Err(error) => return (lines, Some(error.kind())),
            }
        }
    }

    #[tokio::test]
    async fn the_input_becomes_lines() {
        let line = |text: &str| text.as_bytes().to_vec();
        assert_eq!(lines(b"", 9).await, (vec![], None));
        assert_eq!(
            lines(b"one\n\ntwo\n", 9).await,
            (vec![line("one\n"), line("\n"), line("two\n")], None)
        );
        assert_eq!(
            lines(b"one\ntw", 9).await,
            (vec![line("one\n")], Some(io::ErrorKind::UnexpectedEof))
        );
    }

    #[tokio::test]
    async fn a_line_can_be_as_long_as_the_limit_and_no_longer() {
        assert_eq!(lines(b"1234\n", 5).await.1, None);
        let too_long = io::ErrorKind::InvalidData;
        assert_eq!(lines(b"12345\n", 5).await, (vec![], Some(too_long)));
        // The limit counts before the end of the line comes.
        let (mut far, near) = tokio::io::duplex(1024);
        far.write_all(b"12345").await.unwrap();
        let mut reader = LineReader::new(near, 5);
        let error = timeout(Duration::from_secs(5), reader.next()).await;
        assert_eq!(error.unwrap().unwrap_err().kind(), too_long);
    }

    #[tokio::test]
    async fn a_dropped_read_loses_nothing() {
        let (mut far, near) = tokio::io::duplex(1024);
        let mut reader = LineReader::new(near, 100);
        for byte in b"one line" {
            far.write_all(&[*byte]).await.unwrap();
            let read = timeout(Duration::from_millis(1), reader.next()).await;
            assert!(read.is_err());
        }
        far.write_all(b"\n").await.unwrap();
        let line = reader.next().await.unwrap();
        assert_eq!(line.as_deref(), Some(&b"one line\n"[..]));
    }
}
