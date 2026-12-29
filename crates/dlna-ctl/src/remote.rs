//! Sends a command to a player that runs, and gives its reply as text.
//! `control.rs` says what the words mean.

use std::time::Instant;

use dlna_ctl_protocol::{Answer, AskError, Client, Lost};
use tokio::net::UnixStream;

use crate::control::{self, Request};
use crate::link::Address;
use crate::text;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Sends the request, and waits for the reply.
pub fn ask(address: &Address, request: Request) -> Result<String, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let stream = UnixStream::connect(&address.socket)
            .await
            .map_err(|error| address.no_player(&error))?;
        let client = Client::connect(stream, VERSION)
            .await
            .map_err(|error| text::connect_error(&error))?;
        answer(&client, request).await.map_err(|error| match error {
            AskError::Failed(failure) => control::failure(&failure),
            error => text::ask_error(&error),
        })
    })
}

async fn answer(client: &Client, request: Request) -> Result<String, AskError> {
    match request {
        Request::Status => {
            let view = client.view().await?;
            return Ok(control::status(&view.state, view.at.elapsed()));
        }
        Request::Queue => {
            let view = client.view().await?;
            return Ok(control::queue(&view.state, &view.queue));
        }
        _ => {}
    }
    let ask = control::ask(request, &client.hello().run);
    let answer = client.ask(ask).await?;
    let arrived = Instant::now();
    match answer {
        Answer::State(state) => Ok(control::status(&state, arrived.elapsed())),
        Answer::Added(added) => Ok(control::added(&added)),
        Answer::Listing(listing) => Ok(control::listing(&listing)),
        Answer::Failed(failure) => Err(AskError::Failed(failure)),
        // No request here asks for a page.
        Answer::Page(_) => Err(AskError::Lost(Lost::NotValid)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TestPlayer;
    use dlna_ctl_protocol::SOCKET_NAME;
    use dlna_ctl_server::socket::{self, Seat, Socket};
    use std::os::unix::fs::PermissionsExt;

    /// A player without devices, and its socket.
    fn program() -> (tempfile::TempDir, TestPlayer, Socket) {
        let mode = std::fs::Permissions::from_mode(0o700);
        let directory = tempfile::Builder::new()
            .permissions(mode)
            .tempdir()
            .unwrap();
        let player = TestPlayer::new();
        let seat = Seat::take(directory.path()).unwrap();
        let socket = socket::start(seat, player.service.clone()).unwrap();
        (directory, player, socket)
    }

    fn send(directory: &tempfile::TempDir, line: &str) -> Result<String, String> {
        let words: Vec<String> = line.split(' ').map(str::to_string).collect();
        let request = control::parse(&words)?;
        let address = Address {
            socket: directory.path().join(SOCKET_NAME),
            nobody: "nobody is there".to_string(),
        };
        ask(&address, request)
    }

    #[test]
    fn a_command_gets_an_answer() {
        let (directory, _player, socket) = program();
        let status = send(&directory, "status").unwrap();
        assert!(status.starts_with("state\tidle\n"), "{status}");
        assert_eq!(send(&directory, "queue"), Ok(String::new()));
        assert!(send(&directory, "clear").is_ok());
        let error = send(&directory, "remove 5").unwrap_err();
        assert!(error.contains("no entry with the number 5"), "{error}");
        assert!(send(&directory, "dance").is_err());
        // There is no media server.
        for line in ["list", "add x", "search x"] {
            let error = send(&directory, line).unwrap_err();
            assert!(error.contains("media server"), "{error}");
        }
        drop(socket);
        let error = send(&directory, "status").unwrap_err();
        assert!(error == "nobody is there", "{error}");
    }

    #[test]
    fn a_player_that_ended_gives_no_empty_answer() {
        let (directory, player, _socket) = program();
        player.end();
        for line in ["clear", "pause", "list", "add x"] {
            assert!(send(&directory, line).is_err());
        }
    }
}
