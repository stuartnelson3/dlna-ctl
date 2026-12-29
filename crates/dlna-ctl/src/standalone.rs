//! The player in this program, for when no other one runs.
//!
//! Only this module and `choice.rs` know what a player needs. The rest of the
//! program talks to it through the protocol, as to any other player.

use std::io;

use dlna_ctl_core::config::Settings;
use dlna_ctl_core::player::StopResult;
use dlna_ctl_core::protocol::HttpUrl;
use dlna_ctl_server::running::{Claims, Running};
#[cfg(unix)]
use dlna_ctl_server::running::{NoSeat, queue_store, take_seat};
use dlna_ctl_server::{config, text};
pub use dlna_ctl_server::{logging, signals};
use tokio::io::duplex;

use crate::args::Arguments;
use crate::choice;
use crate::link::Player;

/// How much can wait between the two sides of the connection.
const BUFFER: usize = 64 * 1024;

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
    /// Asks the user for the devices that the config file does not have.
    pub fn prepare(arguments: &Arguments) -> Result<Self, String> {
        let settings = config::load(arguments.config.as_deref())?;
        // This comes before the question for the devices, which nobody likes
        // to answer for nothing.
        #[cfg(unix)]
        let seat = seat()?;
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

/// The right to be the player of this user. The program works also without it
/// if there is no place for a socket, but then no command reaches it.
#[cfg(unix)]
fn seat() -> Result<Option<dlna_ctl_server::socket::Seat>, String> {
    match take_seat() {
        Ok(seat) => return Ok(Some(seat)),
        Err(NoSeat::Taken) => {
            return Err(
                "another player runs already, dlna-ctld or a second dlna-ctl. Control it with \
                 commands such as dlna-ctl status, or stop it first"
                    .to_string(),
            );
        }
        Err(NoSeat::NoDirectory) => {
            log::info!("no socket for commands: XDG_RUNTIME_DIR is not set");
        }
        Err(NoSeat::Io(error)) => log::warn!("no socket for commands: {error}"),
    }
    Ok(None)
}
