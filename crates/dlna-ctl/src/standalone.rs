//! The player in this program, for when no other one runs. This module also
//! decides which of the two it is.
//!
//! Only this module and `choice.rs` know what a player needs. The rest of the
//! program talks to it through the protocol, as to any other player.

use std::io;
#[cfg(unix)]
use std::path::{Path, PathBuf};

use dlna_ctl_core::config::Settings;
use dlna_ctl_core::player::StopResult;
use dlna_ctl_core::protocol::HttpUrl;
use dlna_ctl_server::running::Claims;
pub use dlna_ctl_server::running::Running;
#[cfg(unix)]
use dlna_ctl_server::running::{NoSeat, queue_store, take_seat};
use dlna_ctl_server::{config, text};
pub use dlna_ctl_server::{logging, signals};
use tokio::io::duplex;

use crate::args::Arguments;
use crate::choice;
#[cfg(unix)]
use crate::link::Address;
use crate::link::Player;
#[cfg(unix)]
use dlna_ctl_protocol::SOCKET_NAME;

/// How much can wait between the two sides of the connection.
const BUFFER: usize = 64 * 1024;

/// The player for the terminal.
pub enum Found {
    /// None runs, so this program must start one.
    Own(Box<Standalone>),
    #[cfg(unix)]
    Other(Address),
}

/// Finds the player for the terminal. `directory` is that of the usual socket.
///
/// If the user names a socket, this never gives [`Found::Own`]. The player is
/// then on another computer, and a second one here would fight with it over
/// the amp.
#[cfg(unix)]
pub fn find(arguments: &Arguments, directory: Option<&Path>) -> Result<Found, String> {
    if let Some(address) = named(arguments)? {
        return Ok(Found::Other(address));
    }
    let seat = match take_seat(directory) {
        Ok(seat) => Some(seat),
        Err(NoSeat::Taken) => {
            return Ok(Found::Other(Address {
                socket: usual_socket(directory),
                nobody: "another player runs, but it does not answer. Perhaps it starts or ends \
                         right now, so try again in a moment"
                    .to_string(),
            }));
        }
        // The program works also without a socket, but then no command reaches
        // it.
        Err(NoSeat::NoDirectory) => {
            log::info!("no socket for commands: XDG_RUNTIME_DIR is not set");
            None
        }
        Err(NoSeat::Io(error)) => {
            log::warn!("no socket for commands: {error}");
            None
        }
    };
    Standalone::prepare(arguments, seat).map(|own| Found::Own(Box::new(own)))
}

#[cfg(not(unix))]
pub fn find(arguments: &Arguments) -> Result<Found, String> {
    let settings = config::load(arguments.config.as_deref())?;
    if arguments.socket.is_some() || settings.client_socket.is_some() {
        return Err("a socket does not work on this system".to_string());
    }
    Standalone::prepare(arguments).map(|own| Found::Own(Box::new(own)))
}

/// Where a command for scripts goes.
#[cfg(unix)]
pub fn address(arguments: &Arguments, directory: Option<&Path>) -> Result<Address, String> {
    if let Some(address) = named(arguments)? {
        return Ok(address);
    }
    if directory.is_none() {
        return Err("XDG_RUNTIME_DIR is not set".to_string());
    }
    Ok(Address {
        socket: usual_socket(directory),
        nobody: "no dlna-ctl runs. Start one in a terminal first".to_string(),
    })
}

#[cfg(unix)]
fn usual_socket(directory: Option<&Path>) -> PathBuf {
    directory.unwrap_or(Path::new("")).join(SOCKET_NAME)
}

/// The socket that the user names. The option wins over the config file, and
/// also works without one.
#[cfg(unix)]
fn named(arguments: &Arguments) -> Result<Option<Address>, String> {
    let socket = match &arguments.socket {
        Some(socket) => Some(socket.clone()),
        None => config::load(arguments.config.as_deref())?.client_socket,
    };
    Ok(socket.map(|socket| Address {
        nobody: format!("no player answers at {}", socket.display()),
        socket,
    }))
}

/// All that a player needs, before it sends anything.
pub struct Standalone {
    server: HttpUrl,
    renderer: HttpUrl,
    settings: Settings,
    claims: Claims,
}

pub fn print_devices(arguments: &Arguments) -> Result<(), String> {
    let settings = config::load(arguments.config.as_deref())?;
    choice::print_devices(&settings.finder, &mut io::stdout())
}

impl Standalone {
    /// Asks the user for the devices that the config file does not have. The
    /// seat comes before that, because nobody likes to answer for nothing.
    fn prepare(
        arguments: &Arguments,
        #[cfg(unix)] seat: Option<dlna_ctl_server::socket::Seat>,
    ) -> Result<Self, String> {
        let settings = config::load(arguments.config.as_deref())?;
        let (server, renderer) = choice::devices(
            settings.server.clone(),
            settings.renderer.clone(),
            &settings.finder,
        )?;
        let claims = Claims {
            #[cfg(unix)]
            seat,
            #[cfg(unix)]
            store: queue_store(arguments.queue_file.as_deref(), &settings)?,
        };
        Ok(Self {
            server,
            renderer,
            settings,
            claims,
        })
    }

    pub fn start(self) -> io::Result<Running> {
        Running::start(self.server, self.renderer, &self.settings, self.claims)
    }
}

/// The way to a player in this program.
pub fn connection(running: &Running) -> Player {
    let service = running.service().clone();
    Player::Own(Box::new(move || {
        let (ours, theirs) = duplex(BUFFER);
        let service = service.clone();
        tokio::spawn(async move { service.talk(ours).await });
        theirs
    }))
}

/// Stops the music, and gives what the user must know about that.
pub fn stop(running: Running) -> Option<&'static str> {
    (running.stop() == StopResult::NotConfirmed).then_some(text::NOT_STOPPED)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use dlna_ctl_server::socket::Seat;
    use std::os::unix::fs::PermissionsExt;

    /// A directory for a socket, and arguments with a config file in it.
    fn place(client: &str) -> (tempfile::TempDir, Arguments) {
        let mode = std::fs::Permissions::from_mode(0o700);
        let directory = tempfile::Builder::new()
            .permissions(mode)
            .tempdir()
            .unwrap();
        // Nothing at these addresses gets a request.
        let location = "location = \"http://10.0.0.1:9/description.xml\"";
        let config = directory.path().join("config.toml");
        let queue_file = directory.path().join("queue");
        let content = format!("[server]\n{location}\n[renderer]\n{location}\n{client}");
        std::fs::write(&config, content).unwrap();
        let arguments = Arguments {
            config: Some(config),
            queue_file: Some(queue_file),
            ..Arguments::default()
        };
        (directory, arguments)
    }

    /// The socket of the player, or nothing if this program starts one.
    fn found(arguments: &Arguments, directory: Option<&Path>) -> Option<PathBuf> {
        match find(arguments, directory).unwrap() {
            Found::Own(_) => None,
            Found::Other(address) => Some(address.socket),
        }
    }

    #[test]
    fn the_lock_decides_who_is_the_player() {
        let (directory, arguments) = place("");
        let directory = directory.path();
        assert_eq!(found(&arguments, Some(directory)), None);
        let seat = Seat::take(directory).unwrap();
        let socket = Some(directory.join(SOCKET_NAME));
        assert_eq!(found(&arguments, Some(directory)), socket);
        drop(seat);
        assert_eq!(found(&arguments, Some(directory)), None);
        // Without a place for a socket, nobody can know about another player.
        assert_eq!(found(&arguments, None), None);
    }

    #[test]
    fn a_named_socket_never_starts_a_player() {
        let (directory, mut arguments) = place("[client]\nsocket = \"/nobody/config.sock\"\n");
        // The lock is free, and nobody answers.
        let config = Some("/nobody/config.sock".into());
        assert_eq!(found(&arguments, Some(directory.path())), config);
        assert_eq!(found(&arguments, None), config);
        let command = address(&arguments, None).unwrap();
        assert_eq!(command.socket, Path::new("/nobody/config.sock"));
        assert!(command.nobody.contains("/nobody/config.sock"));

        // The option wins, and needs no config file.
        arguments.socket = Some("option.sock".into());
        for config in [arguments.config.clone(), Some("/no/such/file".into())] {
            arguments.config = config;
            let option = Some("option.sock".into());
            assert_eq!(found(&arguments, Some(directory.path())), option);
            let command = address(&arguments, None).unwrap();
            assert_eq!(command.socket, Path::new("option.sock"));
        }
    }

    #[test]
    fn a_command_goes_to_the_usual_socket() {
        let (directory, arguments) = place("");
        let command = address(&arguments, Some(directory.path())).unwrap();
        assert_eq!(command.socket, directory.path().join(SOCKET_NAME));
        assert!(address(&arguments, None).is_err());
    }
}
