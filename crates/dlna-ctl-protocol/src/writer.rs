//! Writes lines to the other side, with a limit for the time.

use std::io;

use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

use crate::WRITE_LIMIT;

/// Writes the whole line. An error if the other side takes nothing for
/// [`WRITE_LIMIT`]. A slow side that takes a little is fine.
pub async fn write_line<W: AsyncWrite + Unpin>(output: &mut W, line: &[u8]) -> io::Result<()> {
    let mut rest = line;
    while !rest.is_empty() {
        let written = timeout(WRITE_LIMIT, output.write(rest)).await??;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        rest = rest.get(written..).unwrap_or_default();
    }
    timeout(WRITE_LIMIT, output.flush()).await?
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn only_a_side_that_takes_nothing_is_lost() {
        let (mut near, mut far) = tokio::io::duplex(10);
        let line = [b'a'; 100];
        let slow = async {
            let mut piece = [0; 10];
            for _ in 0..9 {
                tokio::time::sleep(WRITE_LIMIT / 2).await;
                far.read_exact(&mut piece).await.unwrap();
            }
        };
        let (result, ()) = tokio::join!(write_line(&mut near, &line), slow);
        assert!(result.is_ok());
        let error = write_line(&mut near, &line).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
