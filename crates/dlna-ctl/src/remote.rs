//! Sends a command to a player that runs, and gives its reply as text.
//! `control.rs` says what the words mean.

use std::io;
use std::path::Path;
use std::time::Instant;

use dlna_ctl_protocol::{Answer, AskError, Client, ConnectError, Lost, PROTOCOL};
use tokio::net::UnixStream;

use crate::control::{self, Request};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Sends the request, and waits for the reply. `socket` is that of the player.
pub fn ask(socket: &Path, request: Request) -> Result<String, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let stream = UnixStream::connect(socket)
            .await
            .map_err(|error| no_player(&error))?;
        let client = Client::connect(stream, VERSION)
            .await
            .map_err(|error| connect_error(&error))?;
        answer(&client, request)
            .await
            .map_err(|error| ask_error(&error))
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

fn no_player(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            "no dlna-ctl runs. Start one in a terminal first".to_string()
        }
        _ => format!("socket: {error}"),
    }
}

fn connect_error(error: &ConnectError) -> String {
    match error {
        ConnectError::NoHello => {
            "the dlna-ctl that runs is too old for this one, or it does not answer. Quit it, and \
             start it again"
                .to_string()
        }
        ConnectError::OtherProtocol { protocol, version } if *protocol < PROTOCOL => format!(
            "the dlna-ctl that runs has the older version {version}, and this one has {VERSION}. \
             Quit it, and start it again"
        ),
        ConnectError::OtherProtocol { version, .. } => format!(
            "this dlna-ctl has the older version {VERSION}, and the one that runs has {version}. \
             Install the new version here too"
        ),
        ConnectError::Refused(reason) => reason.to_string(),
        ConnectError::Io(error) => format!("socket: {error}"),
    }
}

fn ask_error(error: &AskError) -> String {
    match error {
        AskError::Failed(failure) => control::failure(failure),
        AskError::TooLong => "the command is too long".to_string(),
        AskError::Lost(Lost::Refused(reason)) => reason.to_string(),
        AskError::Lost(Lost::NotValid) => "the player sent a reply that is not valid".to_string(),
        AskError::Lost(Lost::Closed | Lost::Silent | Lost::Io(_)) => {
            "the player ended before it answered".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dlna_ctl_core::config::Config;
    use dlna_ctl_core::controller::Controller;
    use dlna_ctl_core::protocol::{AddressPolicy, HttpUrl};
    use dlna_ctl_protocol::{SOCKET_NAME, Text};
    use dlna_ctl_server::service::Service;
    use dlna_ctl_server::socket::{self, Seat, Socket};
    use std::os::unix::fs::PermissionsExt;

    /// A player without devices, and its socket.
    fn program() -> (tempfile::TempDir, Controller, Socket) {
        let policy = AddressPolicy::PrivateLanAndLoopback;
        let nobody = HttpUrl::parse("http://127.0.0.1:9/", policy).unwrap();
        let settings = Config::default().check(policy).unwrap();
        let host = nobody.host();
        let controller = Controller::spawn(nobody.clone(), nobody, &settings).unwrap();
        let mode = std::fs::Permissions::from_mode(0o700);
        let directory = tempfile::Builder::new()
            .permissions(mode)
            .tempdir()
            .unwrap();
        let service = Service::new(controller.handle(), host).unwrap();
        let socket = socket::start(Seat::take(directory.path()).unwrap(), service).unwrap();
        (directory, controller, socket)
    }

    fn send(directory: &tempfile::TempDir, line: &str) -> Result<String, String> {
        let words: Vec<String> = line.split(' ').map(str::to_string).collect();
        let request = control::parse(&words)?;
        ask(&directory.path().join(SOCKET_NAME), request)
    }

    #[test]
    fn a_command_gets_an_answer() {
        let (directory, _controller, socket) = program();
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
        assert!(error.contains("no dlna-ctl runs"), "{error}");
    }

    #[test]
    fn a_player_that_ended_gives_no_empty_answer() {
        let (directory, controller, _socket) = program();
        let _ = controller.shutdown();
        for line in ["clear", "pause", "list", "add x"] {
            assert!(send(&directory, line).is_err());
        }
    }

    #[test]
    fn the_user_learns_which_program_is_old() {
        let other = |protocol| {
            let version = Text::new("9.9.9");
            connect_error(&ConnectError::OtherProtocol { protocol, version })
        };
        assert!(
            other(PROTOCOL - 1).starts_with("the dlna-ctl that runs has the older version 9.9.9")
        );
        assert!(other(PROTOCOL + 1).starts_with("this dlna-ctl has the older version"));
    }
}
