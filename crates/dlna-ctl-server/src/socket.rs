//! The socket of the player: who may have it, and who may connect. The rest is
//! in `service.rs`.

use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dlna_ctl_protocol::{SOCKET_NAME, Text, ToClient, encode, write_line};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;

use crate::lock::{Lock, LockError};
use crate::service::Service;

const LOCK_NAME: &str = "dlna-ctl.lock";
/// How many clients can be connected at the same time.
const MAX_CLIENTS: usize = 16;

/// The right to be the player of this user.
///
/// The socket file alone cannot decide this. After a crash, two programs that
/// start together can both remove the old file, and both then have a socket.
#[derive(Debug)]
pub struct Seat {
    directory: PathBuf,
    _lock: Lock,
}

impl Seat {
    pub fn take(directory: &Path) -> Result<Self, LockError> {
        if std::fs::metadata(directory)?.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("other users can open the directory").into());
        }
        let lock = Lock::take(&directory.join(LOCK_NAME))?;
        // Version 0.4.0 and older have a socket, but no lock.
        if std::os::unix::net::UnixStream::connect(directory.join(SOCKET_NAME)).is_ok() {
            return Err(LockError::Taken);
        }
        Ok(Self {
            directory: directory.to_path_buf(),
            _lock: lock,
        })
    }
}

/// The socket, and the right to have it.
#[derive(Debug)]
pub struct Socket {
    /// It goes before the seat.
    file: SocketFile,
    seat: Seat,
}

impl Socket {
    /// Removes the file, so that nobody new connects. The seat stays taken
    /// until the caller drops it.
    pub fn close(self) -> Seat {
        drop(self.file);
        self.seat
    }
}

/// To drop this removes the file.
#[derive(Debug)]
struct SocketFile {
    path: PathBuf,
    /// The device and the number of the file.
    id: (u64, u64),
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        // Another program can have put its own socket there.
        let is_ours = std::fs::symlink_metadata(&self.path)
            .is_ok_and(|found| (found.dev(), found.ino()) == self.id);
        if is_ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Opens the socket, and answers on its own thread.
pub fn start(seat: Seat, service: Service) -> io::Result<Socket> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (listener, socket) = {
        let _guard = runtime.enter();
        open(seat)?
    };
    std::thread::Builder::new()
        .name("socket".to_string())
        .spawn(move || runtime.block_on(serve(listener, service)))?;
    Ok(socket)
}

fn open(seat: Seat) -> io::Result<(UnixListener, Socket)> {
    let path = seat.directory.join(SOCKET_NAME);
    let listener = match UnixListener::bind(&path) {
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            remove_old(&path)?;
            UnixListener::bind(&path)?
        }
        result => result?,
    };
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let file = std::fs::symlink_metadata(&path)?;
    let id = (file.dev(), file.ino());
    let file = SocketFile { path, id };
    Ok((listener, Socket { file, seat }))
}

/// Removes the socket of a program that ended without a cleanup. Nobody has it,
/// because this program has the [`Seat`].
fn remove_old(path: &Path) -> io::Result<()> {
    if !std::fs::symlink_metadata(path)?.file_type().is_socket() {
        return Err(io::Error::other("a file that is no socket is in the way"));
    }
    std::fs::remove_file(path)
}

async fn serve(listener: UnixListener, service: Service) {
    let places = Arc::new(Semaphore::new(MAX_CLIENTS));
    loop {
        let client = tokio::select! {
            client = listener.accept() => client,
            // Nothing here has a use then.
            () = service.ended() => return,
        };
        match client {
            Ok((client, _)) => match Arc::clone(&places).try_acquire_owned() {
                Ok(place) => {
                    let service = service.clone();
                    tokio::spawn(async move {
                        if let Err(error) = service.talk(client).await {
                            log::debug!("socket: {error}");
                        }
                        drop(place);
                    });
                }
                Err(_) => refuse(client).await,
            },
            Err(error) => {
                log::warn!("socket: {error}");
                // Too many open files, for example. Do not try without end.
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// The text is short, so it always fits into the empty socket.
async fn refuse(mut client: UnixStream) {
    let reason = format!("{MAX_CLIENTS} clients use the player already");
    if let Ok(line) = encode(&ToClient::Refused(Text::new(&reason))) {
        let _ = write_line(&mut client, &line).await;
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use dlna_ctl_core::config::Config;
    use dlna_ctl_core::controller::{Controller, Handle};
    use dlna_ctl_core::protocol::{AddressPolicy, HttpUrl};
    use dlna_ctl_protocol::{Client, ConnectError};

    /// Like the runtime directory of a user.
    fn private_directory() -> tempfile::TempDir {
        let mode = std::fs::Permissions::from_mode(0o700);
        tempfile::Builder::new()
            .permissions(mode)
            .tempdir()
            .unwrap()
    }

    fn start_in(directory: &Path, handle: Handle) -> Result<Socket, LockError> {
        let service = Service::new(handle, Ipv4Addr::LOCALHOST)?;
        Ok(start(Seat::take(directory)?, service)?)
    }

    /// A player without devices, and its socket.
    fn program() -> (tempfile::TempDir, Controller, Socket) {
        let policy = AddressPolicy::PrivateLanAndLoopback;
        let nobody = HttpUrl::parse("http://127.0.0.1:9/", policy).unwrap();
        let settings = Config::default().check(policy).unwrap();
        let controller = Controller::spawn(nobody.clone(), nobody, &settings).unwrap();
        let directory = private_directory();
        let socket = start_in(directory.path(), controller.handle()).unwrap();
        (directory, controller, socket)
    }

    async fn connect(directory: &Path) -> Result<Client, ConnectError> {
        let stream = UnixStream::connect(directory.join(SOCKET_NAME)).await?;
        Client::connect(stream, "0.5.0").await
    }

    /// Whether a player answers there.
    fn has_player(directory: &Path) -> bool {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            match connect(directory).await {
                Ok(client) => client.view().await.is_ok(),
                Err(_) => false,
            }
        })
    }

    /// Leaves a socket file behind, like a crash.
    fn crash(path: &Path) {
        drop(std::os::unix::net::UnixListener::bind(path).unwrap());
        wait_until_nobody_answers(path);
    }

    /// Another test can start a program, which has a copy of the socket for a
    /// short time.
    fn wait_until_nobody_answers(path: &Path) {
        while std::os::unix::net::UnixStream::connect(path).is_ok() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn only_the_user_can_open_the_socket() {
        let (directory, controller, socket) = program();
        let mode = std::fs::metadata(&socket.file.path).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);

        let open_to_all = directory.path().join("open");
        std::fs::create_dir(&open_to_all).unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&open_to_all, mode).unwrap();
        assert!(start_in(&open_to_all, controller.handle()).is_err());
    }

    #[test]
    fn the_file_goes_with_the_program() {
        let (directory, _controller, socket) = program();
        // A second program does not take it away.
        let second = Seat::take(directory.path());
        assert!(matches!(second, Err(LockError::Taken)), "{second:?}");
        assert!(has_player(directory.path()));
        // Nobody new connects, but the music did not stop yet.
        let seat = socket.close();
        assert!(!has_player(directory.path()));
        let second = Seat::take(directory.path());
        assert!(matches!(second, Err(LockError::Taken)), "{second:?}");
        drop(seat);
        assert!(Seat::take(directory.path()).is_ok());
    }

    #[test]
    fn the_file_of_a_program_that_crashed_is_replaced() {
        let (_first, controller, _socket) = program();
        let directory = private_directory();
        let path = directory.path().join(SOCKET_NAME);
        crash(&path);
        assert!(!has_player(directory.path()));
        let old = SocketFile {
            path: path.clone(),
            id: (0, 0),
        };
        let new = start_in(directory.path(), controller.handle()).unwrap();
        // The cleanup of another program does not remove the new one.
        drop(old);
        assert!(has_player(directory.path()));
        drop(new);
        // Any other file stays.
        std::fs::write(&path, "mine").unwrap();
        assert!(start_in(directory.path(), controller.handle()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
    }

    #[test]
    fn only_one_of_several_programs_gets_the_socket_after_a_crash() {
        let (_first, controller, _socket) = program();
        for _ in 0..100 {
            let directory = private_directory();
            crash(&directory.path().join(SOCKET_NAME));
            let all_ready = std::sync::Barrier::new(4);
            let sockets: Vec<_> = std::thread::scope(|scope| {
                let threads: Vec<_> = (0..4)
                    .map(|_| {
                        scope.spawn(|| {
                            all_ready.wait();
                            start_in(directory.path(), controller.handle())
                        })
                    })
                    .collect();
                let results = threads.into_iter().map(|thread| thread.join().unwrap());
                results.filter_map(Result::ok).collect()
            });
            assert_eq!(sockets.len(), 1);
            assert!(has_player(directory.path()));
        }
    }

    #[test]
    fn an_old_program_without_a_lock_keeps_its_socket() {
        let directory = private_directory();
        let path = directory.path().join(SOCKET_NAME);
        let old = std::os::unix::net::UnixListener::bind(&path).unwrap();
        for _ in 0..2 {
            let new = Seat::take(directory.path());
            assert!(matches!(new, Err(LockError::Taken)), "{new:?}");
        }
        drop(old);
        wait_until_nobody_answers(&path);
        assert!(Seat::take(directory.path()).is_ok());
    }

    #[tokio::test]
    async fn a_client_too_many_hears_why() {
        let (directory, _controller, _socket) = program();
        let mut clients = Vec::new();
        for _ in 0..MAX_CLIENTS {
            clients.push(connect(directory.path()).await.unwrap());
        }
        match connect(directory.path()).await {
            Err(ConnectError::Refused(reason)) => {
                assert!(reason.as_str().starts_with("16 clients"), "{reason}");
            }
            other => panic!("{other:?}"),
        }
        assert!(clients[0].view().await.is_ok());
        // A place is free again some time after a client leaves.
        clients.pop();
        while connect(directory.path()).await.is_err() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    #[tokio::test]
    async fn the_end_of_the_player_ends_the_socket() {
        let (directory, controller, _socket) = program();
        let client = connect(directory.path()).await.unwrap();
        let _ = controller.shutdown();
        assert!(client.view().await.is_err());
        while connect(directory.path()).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}
