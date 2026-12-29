//! The real program `dlna-ctld`, with fake devices.
#![cfg(unix)]

#[allow(dead_code, reason = "the tests of the player use more of it")]
#[path = "../../dlna-ctl-core/tests/support/mod.rs"]
mod support;

use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, TcpListener, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dlna_ctl_protocol::{
    AddMode, Answer, Ask, Client, Object, ObjectId, Playback, SOCKET_NAME, View,
};
use dlna_ctl_server::socket::Seat;
use support::flac::file;
use support::{Album, Fakes, Mode};
use tokio::net::UnixStream;

const LIMIT: Duration = Duration::from_secs(20);

/// The program accepts only addresses of a private network. `None` on a
/// computer without one.
fn own_address() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // This chooses a route, and sends nothing. The address is for examples.
    socket.connect(("192.0.2.1", 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(address) if address.is_private() => Some(address),
        _ => None,
    }
}

/// A config file, a directory for the socket, and one for the queue.
struct Home(tempfile::TempDir);

impl Home {
    fn new(config: &str) -> Self {
        let mode = std::fs::Permissions::from_mode(0o700);
        let directory = tempfile::Builder::new()
            .permissions(mode)
            .tempdir()
            .unwrap();
        std::fs::write(directory.path().join("config.toml"), config).unwrap();
        Self(directory)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn start(&self) -> Daemon {
        let child = Command::new(env!("CARGO_BIN_EXE_dlna-ctld"))
            .arg("--config")
            .arg(self.path("config.toml"))
            .arg("--queue-file")
            .arg(self.path("queue"))
            .env("XDG_RUNTIME_DIR", self.0.path())
            .env_remove("RUST_LOG")
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Daemon(child)
    }

    async fn client(&self) -> Client {
        let start = Instant::now();
        loop {
            if let Ok(stream) = UnixStream::connect(self.path(SOCKET_NAME)).await {
                return Client::connect(stream, "test").await.unwrap();
            }
            assert!(start.elapsed() < LIMIT, "no socket");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

struct Daemon(Child);

impl Daemon {
    fn terminate(&self) {
        let id = self.0.id().to_string();
        let status = Command::new("kill").args(["-TERM", &id]).status();
        assert!(status.unwrap().success());
    }

    /// The status, and what it wrote to stderr.
    fn end(mut self) -> (ExitStatus, String) {
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                break status;
            }
            assert!(start.elapsed() < LIMIT, "it does not end");
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut log = String::new();
        let mut output = self.0.stderr.take().unwrap();
        output.read_to_string(&mut log).unwrap();
        (status, log)
    }
}

impl Drop for Daemon {
    /// After a test that failed.
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn config(server: &str, renderer: &str) -> String {
    format!(
        "[server]\nlocation = \"{server}\"\n[renderer]\nlocation = \"{renderer}\"\n\
         [player]\nmax_volume = 40\n"
    )
}

/// Devices at an address where nobody listens.
fn nobody() -> Option<String> {
    let listener = TcpListener::bind((own_address()?, 0)).unwrap();
    let url = format!("http://{}/description.xml", listener.local_addr().unwrap());
    Some(config(&url, &url))
}

async fn wait(client: &Client, what: &str, is_true: impl Fn(&View) -> bool) -> View {
    let start = Instant::now();
    loop {
        let view = client.view().await.unwrap();
        if is_true(&view) {
            return view;
        }
        assert!(start.elapsed() < LIMIT, "{what}: {view:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn a_config_without_the_devices_ends_the_program() {
    let home = Home::new("[player]\nmax_volume = 40\n");
    let (status, log) = home.start().end();
    // The unit for systemd does not start it again after this code.
    assert_eq!(status.code(), Some(78));
    assert!(log.contains("dlna-ctl --discover"), "{log}");
    assert!(!home.path(SOCKET_NAME).exists());
}

#[test]
fn a_second_player_does_not_start() {
    // It must end before it talks to a device, so these do not matter.
    let url = "http://10.0.0.1:9/description.xml";
    let home = Home::new(&config(url, url));
    let _seat = Seat::take(home.0.path()).unwrap();
    let (status, log) = home.start().end();
    assert_eq!(status.code(), Some(1));
    assert!(log.contains("another player runs already"), "{log}");
}

#[tokio::test]
async fn it_runs_without_an_amp() {
    let Some(config) = nobody() else {
        eprintln!("not tested: this computer has no private address");
        return;
    };
    let home = Home::new(&config);
    let daemon = home.start();
    let client = home.client().await;
    wait(&client, "offline", |view| view.state.is_offline).await;
    daemon.terminate();
    let (status, log) = daemon.end();
    assert!(status.success(), "{log}");
    assert!(!home.path(SOCKET_NAME).exists());
}

#[test]
fn a_signal_stops_the_music_and_saves_the_queue() {
    let Some(address) = own_address() else {
        eprintln!("not tested: this computer has no private address");
        return;
    };
    let album = Album {
        id: "1",
        title: "The Album",
        artist: "The Artist",
        format: "sampleFrequency=\"44100\" bitsPerSample=\"16\"",
        files: vec![file("Secret Song", 1, 250), file("Other Song", 2, 250)],
    };
    let fakes = Fakes::start_at(address, vec![album], Mode::Normal);
    // The fakes have a runtime too, so this one starts after them.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(stops_and_saves(address, &fakes));
}

async fn stops_and_saves(address: Ipv4Addr, fakes: &Fakes) {
    let home = Home::new(&config(fakes.server.as_str(), fakes.renderer.as_str()));
    let daemon = home.start();
    let client = home.client().await;
    let answer = client
        .ask(Ask::List {
            container: ObjectId::new("0"),
        })
        .await
        .unwrap();
    let Answer::Listing(listing) = answer else {
        panic!("{answer:?}");
    };
    let ids = listing.objects.iter().map(|object| match object {
        Object::Container { id, .. } | Object::Track { id, .. } => id.clone(),
    });
    let ids = ids.collect();
    let add = Ask::Add {
        ids,
        mode: AddMode::Replace,
    };
    let answer = client.ask(add).await.unwrap();
    assert!(matches!(answer, Answer::Added(_)), "{answer:?}");
    let is_playing = |view: &View| view.state.playback == Playback::Playing;
    wait(&client, "the music", is_playing).await;
    daemon.terminate();
    let (status, log) = daemon.end();
    assert!(status.success(), "{log}");
    {
        let amp = fakes.amp.lock();
        assert!(!amp.is_playing());
        assert_eq!(amp.commands.last().map(String::as_str), Some("Stop"));
    }
    // The log is for the system, and other people can perhaps read it.
    assert!(log.contains("INFO dlna-ctld"), "{log}");
    for secret in ["Song", "Album", &address.to_string()] {
        assert!(!log.contains(secret), "{log}");
    }

    // The next start has the queue, and makes no sound.
    let daemon = home.start();
    let client = home.client().await;
    let view = wait(&client, "the queue", |view| !view.queue.entries.is_empty()).await;
    assert_eq!(view.queue.entries.len(), 2);
    let view = wait(&client, "the pause", |view| {
        view.state.playback == Playback::Paused
    })
    .await;
    assert_eq!(view.queue.entries[0].title.as_str(), "Secret Song");
    assert!(!fakes.amp.lock().is_playing());
    daemon.terminate();
    assert!(daemon.end().0.success());
}
