//! A player with what belongs to it: the socket for clients, and the file with
//! the queue. Each program that plays starts and stops them here.

use std::io;
#[cfg(unix)]
use std::path::Path;

use dlna_ctl_core::config::Settings;
use dlna_ctl_core::controller::Controller;
use dlna_ctl_core::player::StopResult;
use dlna_ctl_core::protocol::HttpUrl;

use crate::service::Service;
#[cfg(unix)]
use crate::{
    lock::LockError,
    memory::{Memory, Store},
    socket::{self, Seat, Socket},
};

/// What a program takes before its player sends anything to the amp. The
/// player also works without them.
#[derive(Debug, Default)]
pub struct Claims {
    #[cfg(unix)]
    pub seat: Option<Seat>,
    #[cfg(unix)]
    pub store: Option<Store>,
}

#[derive(Debug)]
pub struct Running {
    controller: Controller,
    service: Service,
    #[cfg(unix)]
    socket: Option<Socket>,
    #[cfg(unix)]
    memory: Option<Memory>,
}

impl Running {
    #[cfg_attr(not(unix), allow(unused_variables))]
    pub fn start(
        server: HttpUrl,
        renderer: HttpUrl,
        settings: &Settings,
        claims: Claims,
    ) -> io::Result<Self> {
        let controller = Controller::spawn(server.clone(), renderer, settings)?;
        let service = Service::new(controller.handle(), server.host())?;
        #[cfg(unix)]
        let socket = claims.seat.and_then(|seat| {
            socket::start(seat, service.clone())
                .inspect_err(|error| log::warn!("no socket for commands: {error}"))
                .ok()
        });
        #[cfg(unix)]
        let memory = claims
            .store
            .map(|store| Memory::start(store, &server, controller.handle()))
            .transpose()?;
        Ok(Self {
            controller,
            service,
            #[cfg(unix)]
            socket,
            #[cfg(unix)]
            memory,
        })
    }

    /// For a client in this program.
    pub fn service(&self) -> &Service {
        &self.service
    }

    #[cfg(unix)]
    pub fn has_socket(&self) -> bool {
        self.socket.is_some()
    }

    /// Calls `react` when the player ends. Before a stop, only a fault in the
    /// program causes that.
    pub fn watch_end(&self, react: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let mut changes = self.controller.handle().subscribe();
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        std::thread::Builder::new()
            .name("end".to_string())
            .spawn(move || {
                runtime.block_on(async { while changes.changed().await.is_ok() {} });
                react();
            })?;
        Ok(())
    }

    /// Stops the music, and saves the queue.
    pub fn stop(self) -> StopResult {
        // It takes no more commands. But another player that starts before the
        // end of this one would find the file with the queue taken, and both
        // would control the amp. So the seat stays until then.
        #[cfg(unix)]
        let _seat = self.socket.map(Socket::close);
        // The stop forgets the position.
        #[cfg(unix)]
        if let Some(memory) = self.memory {
            memory.finish(&self.controller.handle().snapshot());
        }
        self.controller.shutdown()
    }
}

/// Why a program cannot be the player of this user.
#[cfg(unix)]
#[derive(Debug)]
pub enum NoSeat {
    /// `XDG_RUNTIME_DIR` is not set.
    NoDirectory,
    /// Another player runs.
    Taken,
    Io(io::Error),
}

/// `directory` is that of the socket, if the system has one.
#[cfg(unix)]
pub fn take_seat(directory: Option<&Path>) -> Result<Seat, NoSeat> {
    let directory = directory.ok_or(NoSeat::NoDirectory)?;
    Seat::take(directory).map_err(|error| match error {
        LockError::Taken => NoSeat::Taken,
        LockError::Io(error) => NoSeat::Io(error),
    })
}

/// The file that keeps the queue. `named` is from the command line. A file
/// that the user named must work. The usual one is not worth an error.
#[cfg(unix)]
pub fn queue_store(named: Option<&Path>, settings: &Settings) -> Result<Option<Store>, String> {
    let Some(path) = crate::config::queue_file(named, settings) else {
        return Ok(None);
    };
    let is_named = named.is_some() || settings.queue_file.is_some();
    match Store::open(&path) {
        Ok(store) => Ok(Some(store)),
        Err(LockError::Taken) => {
            log::info!("another dlna-ctl keeps the queue");
            Ok(None)
        }
        Err(LockError::Io(error)) if is_named => Err(format!("{}: {error}", path.display())),
        Err(LockError::Io(error)) => {
            log::warn!("the queue is not saved: {error}");
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dlna_ctl_core::config::Config;
    use dlna_ctl_core::protocol::AddressPolicy;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_program_hears_that_its_player_ended() {
        let policy = AddressPolicy::PrivateLanAndLoopback;
        let nobody = HttpUrl::parse("http://127.0.0.1:9/", policy).unwrap();
        let settings = Config::default().check(policy).unwrap();
        let claims = Claims::default();
        let running = Running::start(nobody.clone(), nobody, &settings, claims).unwrap();
        let (sender, ended) = mpsc::channel();
        running.watch_end(move || sender.send(()).unwrap()).unwrap();
        assert!(ended.recv_timeout(Duration::from_millis(50)).is_err());
        let _ = running.stop();
        assert_eq!(ended.recv_timeout(Duration::from_secs(5)), Ok(()));
    }
}
