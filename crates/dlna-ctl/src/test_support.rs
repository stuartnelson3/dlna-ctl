//! Values for the tests.

use std::sync::Arc;
use std::time::Duration;

use dlna_ctl_core::protocol::{
    AddressPolicy, Container, DisplayText, FileType, HttpUrl, Item, Object, ObjectId, Resource,
    SourceFormat, Unplayable,
};
use dlna_ctl_core::queue::{Queue, Track};
use dlna_ctl_core::snapshot::{NextTrack, Playback, Snapshot};

pub fn container(title: &str) -> Object {
    Object::Container(Container {
        id: ObjectId::new(title),
        title: DisplayText::new(title),
        child_count: Some(12),
        artist: None,
    })
}

pub fn album(title: &str, artist: &str) -> Object {
    let Object::Container(container) = container(title) else {
        unreachable!()
    };
    Object::Container(Container {
        artist: Some(DisplayText::new(artist)),
        ..container
    })
}

/// A track of 3:20.
pub fn item(title: &str) -> Item {
    let url = "http://10.0.0.1/file";
    Item {
        id: ObjectId::new(title),
        title: DisplayText::new(title),
        artist: Some(DisplayText::new("The Artist")),
        album: Some(DisplayText::new("The Album")),
        cover: Some(HttpUrl::parse("http://10.0.0.1/cover", AddressPolicy::PrivateLan).unwrap()),
        resource: Ok(Resource {
            url: HttpUrl::parse(url, AddressPolicy::PrivateLan).unwrap(),
            protocol_info: "http-get:*:audio/flac:*".to_string(),
            duration: Some(Duration::from_secs(200)),
            source_format: SourceFormat {
                file_type: Some(FileType::Flac),
                bits_per_second: Some(5_204_000),
                sample_frequency_hz: Some(192_000),
                bits_per_sample: Some(24),
            },
        }),
    }
}

pub fn unplayable_item(title: &str) -> Item {
    Item {
        resource: Err(Unplayable::NoHttpResource),
        ..item(title)
    }
}

/// A player that does nothing yet, with tracks in its queue.
pub fn snapshot(tracks: usize) -> Snapshot {
    let mut queue = Queue::default();
    let titles = (1..=tracks).map(|number| format!("track {number}"));
    queue.add(
        titles
            .map(|title| Track::new(item(&title)).unwrap())
            .collect(),
    );
    Snapshot {
        playback: Playback::Idle,
        is_offline: false,
        current: None,
        queue: Arc::clone(queue.entries()),
        queue_index: None,
        cursor: queue.cursor(),
        coming: None,
        seek_from: None,
        next: NextTrack::Nothing,
        volume: Some(24),
        amp_max_volume: Some(100),
        error: None,
        adding: 0,
        clears: 0,
    }
}
