//! Tracks for the tests.

use std::time::Duration;

use dlna_ctl_upnp::address::{AddressPolicy, HttpUrl};
use dlna_ctl_upnp::didl::{Item, ObjectId, Resource};
use dlna_ctl_upnp::source_format::{FileType, SourceFormat};
use dlna_ctl_upnp::text::DisplayText;

use crate::queue::Track;

pub(crate) fn url(path: &str) -> HttpUrl {
    HttpUrl::parse(
        &format!("http://10.0.0.1/{path}"),
        AddressPolicy::PrivateLan,
    )
    .unwrap()
}

/// A track of 200 seconds.
pub(crate) fn track(title: &str, file_type: FileType) -> Track {
    let resource = Resource {
        url: url(&title.replace(' ', "-")),
        protocol_info: "http-get:*:audio/x:*".to_string(),
        duration: Some(Duration::from_secs(200)),
        source_format: SourceFormat {
            file_type: Some(file_type),
            ..SourceFormat::default()
        },
    };
    Track::new(Item {
        id: ObjectId::new(title),
        title: DisplayText::new(title),
        artist: None,
        album: None,
        cover: None,
        resource: Ok(resource),
    })
    .unwrap()
}

pub(crate) fn flac(title: &str) -> Track {
    track(title, FileType::Flac)
}

pub(crate) fn mp3(title: &str) -> Track {
    track(title, FileType::Mp3)
}

/// FLAC tracks with the titles `track 0`, `track 1` and so on.
pub(crate) fn tracks(count: usize) -> Vec<Track> {
    (0..count)
        .map(|number| flac(&format!("track {number}")))
        .collect()
}
