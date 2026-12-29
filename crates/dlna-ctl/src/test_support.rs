//! Values for the tests, and a player without devices.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use dlna_ctl_core::config::Config;
use dlna_ctl_core::controller::Controller;
use dlna_ctl_core::protocol::{AddressPolicy, HttpUrl};
use dlna_ctl_protocol::{
    Entry, Millis, NextTrack, Object, ObjectId, Playback, Queue, SourceFormat, State, Text,
    Unplayable, View,
};
use dlna_ctl_server::service::Service;

use crate::link::{Now, Player};

pub fn container(title: &str) -> Object {
    Object::Container {
        id: ObjectId::new(title),
        title: Text::new(title),
        child_count: Some(12),
        artist: None,
    }
}

pub fn album(title: &str, artist: &str) -> Object {
    Object::Container {
        id: ObjectId::new(title),
        title: Text::new(title),
        child_count: Some(12),
        artist: Some(Text::new(artist)),
    }
}

/// A track of 3:20.
pub fn track(title: &str) -> Object {
    let entry = entry(0, title);
    Object::Track {
        id: ObjectId::new(title),
        title: entry.title,
        artist: entry.artist,
        album: entry.album,
        duration: entry.duration,
        unplayable: None,
    }
}

pub fn unplayable_track(title: &str) -> Object {
    Object::Track {
        id: ObjectId::new(title),
        title: Text::new(title),
        artist: None,
        album: None,
        duration: None,
        unplayable: Some(Unplayable::NoFile),
    }
}

pub fn entry(number: u64, title: &str) -> Entry {
    Entry {
        number,
        title: Text::new(title),
        artist: Some(Text::new("The Artist")),
        album: Some(Text::new("The Album")),
        duration: Some(Millis(200_000)),
    }
}

pub fn flac() -> SourceFormat {
    SourceFormat {
        file_type: Some(Text::new("FLAC")),
        bits_per_second: Some(5_204_000),
        sample_frequency_hz: Some(192_000),
        bits_per_sample: Some(24),
    }
}

/// A player that does nothing yet, with tracks in its queue.
pub fn idle(tracks: u64) -> Now {
    let entries = (0..tracks).map(|number| entry(number, &format!("track {}", number + 1)));
    let state = State {
        queue: 0,
        playback: Playback::Idle,
        is_offline: false,
        current: None,
        queue_index: None,
        coming: None,
        next: NextTrack::Nothing,
        volume: Some(24),
        amp_max_volume: Some(100),
        error: None,
        adding: 0,
    };
    Now {
        view: View {
            state,
            queue: Arc::new(Queue {
                revision: 0,
                entries: entries.collect(),
            }),
            at: Instant::now(),
        },
        run: "run".into(),
        is_standalone: true,
        problem: None,
        lost: None,
    }
}

/// A real player. Nobody answers at the addresses of its devices.
pub struct TestPlayer {
    pub service: Service,
    controller: Mutex<Option<Controller>>,
}

impl TestPlayer {
    pub fn new() -> Self {
        let policy = AddressPolicy::PrivateLanAndLoopback;
        let nobody = HttpUrl::parse("http://127.0.0.1:9/", policy).unwrap();
        let mut config = Config::default();
        // The player searches for a device that does not answer.
        config.discovery.timeout = Some("1s".to_string());
        let settings = config.check(policy).unwrap();
        let host = nobody.host();
        let controller = Controller::spawn(nobody.clone(), nobody, &settings).unwrap();
        Self {
            service: Service::new(controller.handle(), host).unwrap(),
            controller: Mutex::new(Some(controller)),
        }
    }

    /// The way to it for a link.
    pub fn own(&self) -> Player {
        let service = self.service.clone();
        Player::Own(Box::new(move || {
            let (ours, theirs) = tokio::io::duplex(1024);
            let service = service.clone();
            tokio::spawn(async move { service.talk(ours).await });
            theirs
        }))
    }

    pub fn end(&self) {
        if let Some(controller) = self.controller.lock().unwrap().take() {
            let _ = controller.shutdown();
        }
    }
}
