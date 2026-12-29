//! The socket for scripts and agents. A second `dlna-ctl` with a command talks
//! to the one that runs. `control.rs` says what the words mean.
//!
//! This is a frontend of its own, with its own [`Handle`], like the media
//! controls of the desktop. The program also works without it.
//!
//! A request is the words of the command line, each with a zero byte after it.
//! The end of the input is the end of the request. The first line of the reply
//! is `ok` or `error`, and the rest is text for the user.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream as Client;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dlna_ctl_core::controller::Handle;
use dlna_ctl_core::player::Command;
use dlna_ctl_core::snapshot::Snapshot;
use dlna_ctl_server::lock::{Lock, LockError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;
use tokio::time::timeout;

use crate::control::{self, Request};
use crate::text;

const NAME: &str = "dlna-ctl.sock";
const LOCK_NAME: &str = "dlna-ctl.lock";
/// The most bytes of a request.
const MAX_REQUEST: u64 = 64 * 1024;
/// How many clients can talk to the program at the same time.
const MAX_CLIENTS: usize = 8;
/// How long a client can take to send its request, or to read the reply.
const CLIENT_LIMIT: Duration = Duration::from_secs(5);
/// How long to wait for the amp to confirm a volume.
const VOLUME_LIMIT: Duration = Duration::from_secs(1);

const ENDED: &str = "the player ended";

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
        if Client::connect(directory.join(NAME)).is_ok() {
            return Err(LockError::Taken);
        }
        Ok(Self {
            directory: directory.to_path_buf(),
            _lock: lock,
        })
    }
}

/// The socket file. To drop this removes it, and then gives the seat back.
#[derive(Debug)]
pub struct Socket {
    _seat: Seat,
    path: PathBuf,
    /// The device and the number of the file.
    file: (u64, u64),
}

impl Drop for Socket {
    fn drop(&mut self) {
        // Another program can have put its own socket there.
        let is_ours = std::fs::symlink_metadata(&self.path)
            .is_ok_and(|found| (found.dev(), found.ino()) == self.file);
        if is_ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// The directory that belongs only to this user, from the environment.
pub fn directory() -> Option<PathBuf> {
    let directory = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    // The specification says to ignore a relative path.
    directory.is_absolute().then_some(directory)
}

/// Opens the socket, and answers on its own thread.
pub fn start(seat: Seat, handle: Handle) -> io::Result<Socket> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (listener, socket) = {
        let _guard = runtime.enter();
        open(seat)?
    };
    std::thread::Builder::new()
        .name("socket".to_string())
        .spawn(move || runtime.block_on(serve(listener, handle)))?;
    Ok(socket)
}

fn open(seat: Seat) -> io::Result<(UnixListener, Socket)> {
    let path = seat.directory.join(NAME);
    let listener = match UnixListener::bind(&path) {
        Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
            remove_old(&path)?;
            UnixListener::bind(&path)?
        }
        result => result?,
    };
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let file = std::fs::symlink_metadata(&path)?;
    let file = (file.dev(), file.ino());
    let socket = Socket {
        _seat: seat,
        path,
        file,
    };
    Ok((listener, socket))
}

/// Removes the socket of a program that ended without a cleanup. Nobody has it,
/// because this program has the [`Seat`].
fn remove_old(path: &Path) -> io::Result<()> {
    if !std::fs::symlink_metadata(path)?.file_type().is_socket() {
        return Err(io::Error::other("a file that is no socket is in the way"));
    }
    std::fs::remove_file(path)
}

async fn serve(listener: UnixListener, handle: Handle) {
    let places = Arc::new(Semaphore::new(MAX_CLIENTS));
    let mut changes = handle.subscribe();
    loop {
        let Ok(place) = Arc::clone(&places).acquire_owned().await else {
            return;
        };
        let client = tokio::select! {
            client = listener.accept() => client,
            // The player ends, and nothing here has a use then.
            () = ended(&mut changes) => return,
        };
        match client {
            Ok((client, _)) => {
                let handle = handle.clone();
                tokio::spawn(async move {
                    if let Err(error) = talk(client, &handle).await {
                        log::debug!("socket: {error}");
                    }
                    drop(place);
                });
            }
            Err(error) => {
                log::warn!("socket: {error}");
                // Too many open files, for example. Do not try without end.
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn ended(changes: &mut tokio::sync::watch::Receiver<Arc<Snapshot>>) {
    while changes.changed().await.is_ok() {}
}

async fn talk(mut client: UnixStream, handle: &Handle) -> io::Result<()> {
    let mut request = Vec::new();
    let mut input = (&mut client).take(MAX_REQUEST + 1);
    timeout(CLIENT_LIMIT, input.read_to_end(&mut request)).await??;
    let reply = match read(&request) {
        Ok(request) => answer(request, handle).await,
        Err(error) => Err(error),
    };
    let reply = match reply {
        Ok(text) => format!("ok\n{text}"),
        Err(text) => format!("error\n{text}\n"),
    };
    timeout(CLIENT_LIMIT, client.write_all(reply.as_bytes())).await??;
    client.shutdown().await
}

fn read(request: &[u8]) -> Result<Request, String> {
    if request.len() as u64 > MAX_REQUEST {
        return Err("the command is too long".to_string());
    }
    let words = request
        .strip_suffix(b"\0")
        .ok_or("the command is not complete")?
        .split(|byte| *byte == 0)
        .map(|word| String::from_utf8(word.to_vec()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "the command is not UTF-8")?;
    control::parse(&words)
}

async fn answer(request: Request, handle: &Handle) -> Result<String, String> {
    match request {
        Request::Status => Ok(control::status(&handle.snapshot(), Instant::now())),
        Request::Queue => Ok(control::queue(&handle.snapshot())),
        Request::List(container) => match handle.list(container).await {
            Ok(Ok(list)) => Ok(control::listing(&list)),
            Ok(Err(error)) => Err(text::library_error(&error)),
            Err(_) => Err(ENDED.to_string()),
        },
        Request::Search(words) => match handle.search(words).await {
            Ok(Ok(found)) => Ok(control::listing(&found)),
            Ok(Err(error)) => Err(control::search_error(&error)),
            Err(_) => Err(ENDED.to_string()),
        },
        Request::Add(objects, mode) => match handle.add_objects(objects, mode).await {
            Ok(Ok(added)) => Ok(control::added(&added)),
            Ok(Err(error)) => Err(control::add_error(&error)),
            Err(_) => {
                handle.settled().await.map_err(|_| ENDED)?;
                Err("nothing was added: the queue was cleared or replaced before that".to_string())
            }
        },
        Request::Player(action) => {
            let command = control::command(action, &handle.snapshot())?;
            let now = run(command, handle).await.ok_or(ENDED)?;
            match &now.error {
                Some(error) => Err(text::player_error(error)),
                None => Ok(control::status(&now, Instant::now())),
            }
        }
    }
}

/// Sends the command, and waits until the player has it.
async fn run(command: Command, handle: &Handle) -> Option<Arc<Snapshot>> {
    let is_volume = matches!(
        command,
        Command::VolumeUp | Command::VolumeDown | Command::VolumeTowards(_)
    );
    let before = handle.snapshot().volume;
    handle.send(command);
    let now = handle.settled().await.ok()?;
    if !is_volume || now.error.is_some() {
        return Some(now);
    }
    // The amp says what the volume is now. At a limit, nothing changes.
    let mut changes = handle.subscribe();
    let change = changes.wait_for(|now| now.volume != before || now.error.is_some());
    if let Ok(Err(_)) = timeout(VOLUME_LIMIT, change).await {
        return None;
    }
    Some(handle.snapshot())
}

/// The client: sends a command to the program that runs, and gives its reply.
pub fn ask(directory: &Path, words: &[String]) -> Result<String, String> {
    let error = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            "no dlna-ctl runs. Start one in a terminal first".to_string()
        }
        _ => format!("socket: {error}"),
    };
    let mut program = Client::connect(directory.join(NAME)).map_err(error)?;
    let mut request = words.join("\0").into_bytes();
    request.push(0);
    program.write_all(&request).map_err(error)?;
    program.shutdown(Shutdown::Write).map_err(error)?;
    let mut reply = String::new();
    program.read_to_string(&mut reply).map_err(error)?;
    match reply.split_once('\n') {
        Some(("ok", text)) => Ok(text.to_string()),
        Some(("error", text)) => Err(text.trim_end().to_string()),
        _ => Err("it ended before it answered".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dlna_ctl_core::config::Config;
    use dlna_ctl_core::controller::Controller;
    use dlna_ctl_core::protocol::{AddressPolicy, HttpUrl};

    /// Like the runtime directory of a user.
    fn private_directory() -> tempfile::TempDir {
        let mode = std::fs::Permissions::from_mode(0o700);
        tempfile::Builder::new()
            .permissions(mode)
            .tempdir()
            .unwrap()
    }

    fn start_in(directory: &Path, handle: Handle) -> Result<Socket, LockError> {
        Ok(start(Seat::take(directory)?, handle)?)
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

    fn send(directory: &Path, line: &str) -> Result<String, String> {
        let words: Vec<String> = line.split(' ').map(str::to_string).collect();
        ask(directory, &words)
    }

    /// Sends bytes that the client would not send.
    fn send_bytes(directory: &Path, bytes: &[u8]) -> String {
        let mut program = Client::connect(directory.join(NAME)).unwrap();
        // The program can answer before it has all of it.
        let _ = program.write_all(bytes);
        let _ = program.shutdown(Shutdown::Write);
        let mut reply = Vec::new();
        let _ = program.read_to_end(&mut reply);
        String::from_utf8(reply).unwrap()
    }

    /// Leaves a socket file behind, like a crash.
    fn crash(path: &Path) {
        drop(std::os::unix::net::UnixListener::bind(path).unwrap());
        wait_until_nobody_answers(path);
    }

    /// Another test can start a program, which has a copy of the socket for a
    /// short time.
    fn wait_until_nobody_answers(path: &Path) {
        while Client::connect(path).is_ok() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_command_gets_an_answer() {
        let (directory, _controller, _socket) = program();
        let status = send(directory.path(), "status").unwrap();
        assert!(status.starts_with("state\tidle\n"), "{status}");
        assert_eq!(send(directory.path(), "queue"), Ok(String::new()));
        assert!(send(directory.path(), "clear").is_ok());
        let error = send(directory.path(), "remove 5").unwrap_err();
        assert!(error.contains("no entry with the number 5"), "{error}");
        assert!(send(directory.path(), "dance").is_err());
        // There is no media server.
        for line in ["list", "add x", "search x"] {
            let error = send(directory.path(), line).unwrap_err();
            assert!(error.contains("media server"), "{error}");
        }
    }

    #[test]
    fn only_the_user_can_open_the_socket() {
        let (directory, controller, socket) = program();
        let mode = std::fs::metadata(&socket.path).unwrap().permissions();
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
        assert!(send(directory.path(), "status").is_ok());
        drop(socket);
        let error = send(directory.path(), "status").unwrap_err();
        assert!(error.contains("no dlna-ctl runs"), "{error}");
    }

    #[test]
    fn the_file_of_a_program_that_crashed_is_replaced() {
        let (_first, controller, _socket) = program();
        let directory = private_directory();
        let path = directory.path().join(NAME);
        crash(&path);
        let error = send(directory.path(), "status").unwrap_err();
        assert!(error.contains("no dlna-ctl runs"), "{error}");
        let elsewhere = private_directory();
        let old = Socket {
            _seat: Seat::take(elsewhere.path()).unwrap(),
            path: path.clone(),
            file: (0, 0),
        };
        let new = start_in(directory.path(), controller.handle()).unwrap();
        // The cleanup of another program does not remove the new one.
        drop(old);
        assert!(send(directory.path(), "status").is_ok());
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
            crash(&directory.path().join(NAME));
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
            assert!(send(directory.path(), "status").is_ok());
        }
    }

    #[test]
    fn an_old_program_without_a_lock_keeps_its_socket() {
        let directory = private_directory();
        let path = directory.path().join(NAME);
        let old = std::os::unix::net::UnixListener::bind(&path).unwrap();
        for _ in 0..2 {
            let new = Seat::take(directory.path());
            assert!(matches!(new, Err(LockError::Taken)), "{new:?}");
        }
        drop(old);
        wait_until_nobody_answers(&path);
        assert!(Seat::take(directory.path()).is_ok());
    }

    #[test]
    fn a_strange_request_is_refused() {
        let (directory, _controller, _socket) = program();
        let long = vec![b'a'; 100_000];
        for bytes in [&b""[..], b"status", b"\0", b"\xff\0", b"status\0\0", &long] {
            let reply = send_bytes(directory.path(), bytes);
            // The kernel can drop the reply if some of the input is not read.
            let is_refused = reply.starts_with("error\n") || bytes.len() > 65_536;
            assert!(is_refused, "{reply:?}");
        }
        assert!(send(directory.path(), "status").is_ok());
    }

    #[test]
    fn clients_that_say_nothing_block_nobody_for_long() {
        let (directory, _controller, _socket) = program();
        let silent: Vec<Client> = (0..MAX_CLIENTS)
            .map(|_| Client::connect(directory.path().join(NAME)).unwrap())
            .collect();
        let start = Instant::now();
        assert!(send(directory.path(), "status").is_ok());
        assert!(start.elapsed() < CLIENT_LIMIT * 2);
        drop(silent);
    }

    #[test]
    fn a_player_that_ended_gives_no_empty_answer() {
        let (directory, controller, _socket) = program();
        let _ = controller.shutdown();
        for line in ["clear", "pause", "list", "add x"] {
            assert!(send(directory.path(), line).is_err());
        }
    }
}
