//! A real player with its socket, for the tests. It has no devices.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use dlna_ctl_core::config::Config;
use dlna_ctl_core::controller::Controller;
use dlna_ctl_core::player::Command;
use dlna_ctl_core::protocol::{
    AddressPolicy, DisplayText, HttpUrl, Item, ObjectId, Resource, SourceFormat,
};
use dlna_ctl_core::queue::Track;
use dlna_ctl_protocol::SOCKET_NAME;
use dlna_ctl_server::service::Service;
use dlna_ctl_server::socket::{self, Seat, Socket};

/// The place for the socket. The player in it can end and start again.
pub struct Home(tempfile::TempDir);

pub struct TestPlayer {
    pub controller: Controller,
    socket: Socket,
}

impl Home {
    pub fn new() -> Self {
        let mode = std::fs::Permissions::from_mode(0o700);
        let directory = tempfile::Builder::new().permissions(mode).tempdir();
        Self(directory.unwrap())
    }

    pub fn socket(&self) -> PathBuf {
        self.0.path().join(SOCKET_NAME)
    }

    pub fn start(&self) -> TestPlayer {
        let policy = AddressPolicy::PrivateLanAndLoopback;
        let nobody = HttpUrl::parse("http://127.0.0.1:9/", policy).unwrap();
        let mut config = Config::default();
        // The player searches for a device that does not answer.
        config.discovery.timeout = Some("1s".to_string());
        let settings = config.check(policy).unwrap();
        let host = nobody.host();
        let controller = Controller::spawn(nobody.clone(), nobody, &settings).unwrap();
        let service = Service::new(controller.handle(), host).unwrap();
        let seat = Seat::take(self.0.path()).unwrap();
        let socket = socket::start(seat, service).unwrap();
        TestPlayer { controller, socket }
    }
}

impl TestPlayer {
    pub fn add(&self, titles: impl IntoIterator<Item = String>) {
        let tracks = titles.into_iter().map(|title| track(&title)).collect();
        self.controller.handle().send(Command::Add(tracks));
    }

    pub fn end(self) {
        drop(self.socket);
        let _ = self.controller.shutdown();
    }
}

fn track(title: &str) -> Track {
    let url = HttpUrl::parse("http://10.0.0.1/file", AddressPolicy::PrivateLan).unwrap();
    let item = Item {
        id: ObjectId::new(title),
        title: DisplayText::new(title),
        artist: None,
        album: None,
        cover: None,
        resource: Ok(Resource {
            url,
            protocol_info: "http-get:*:audio/flac:*".to_string(),
            duration: None,
            source_format: SourceFormat::default(),
        }),
    };
    Track::new(item).unwrap()
}
