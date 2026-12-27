//! The description of a track that goes to the amp with its URL.
//!
//! This writes a new DIDL-Lite document from the values that this crate read.
//! It never passes on the XML of the server.

use quick_xml::escape::escape;

use crate::didl::{Item, Resource};
use crate::time;

/// Writes the metadata of `item`, for the file in `resource`.
pub fn write(item: &Item, resource: &Resource) -> String {
    format!(
        concat!(
            r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" "#,
            r#"xmlns:dc="http://purl.org/dc/elements/1.1/" "#,
            r#"xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/">"#,
            r#"<item id="{id}" parentID="-1" restricted="1">"#,
            r#"<dc:title>{title}</dc:title>{details}"#,
            r#"<upnp:class>object.item.audioItem.musicTrack</upnp:class>"#,
            r#"<res protocolInfo="{protocol_info}"{attributes}>{url}</res>"#,
            r#"</item></DIDL-Lite>"#,
        ),
        id = escape(item.id.as_str()),
        title = escape(item.title.as_str()),
        details = details(item),
        protocol_info = escape(resource.protocol_info.as_str()),
        attributes = attributes(resource),
        url = escape(resource.url.as_str()),
    )
}

fn details(item: &Item) -> String {
    let mut xml = String::new();
    if let Some(artist) = &item.artist {
        let artist = escape(artist.as_str());
        // Renderers disagree on which of the two they read.
        xml += &format!("<dc:creator>{artist}</dc:creator><upnp:artist>{artist}</upnp:artist>");
    }
    if let Some(album) = &item.album {
        xml += &format!("<upnp:album>{}</upnp:album>", escape(album.as_str()));
    }
    xml
}

/// The attributes that are known. Each one is a number or a time, so there is
/// nothing to escape.
fn attributes(resource: &Resource) -> String {
    let format = resource.source_format;
    let duration = resource.duration.map(time::with_milliseconds);
    // UPnP wants bytes per second here.
    let bitrate = format.bits_per_second.map(|bits| bits / 8);
    [
        duration.map(|time| format!(r#" duration="{time}""#)),
        bitrate.map(|rate| format!(r#" bitrate="{rate}""#)),
        format
            .sample_frequency_hz
            .map(|rate| format!(r#" sampleFrequency="{rate}""#)),
        format
            .bits_per_sample
            .map(|bits| format!(r#" bitsPerSample="{bits}""#)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::{AddressPolicy, HttpUrl};
    use crate::didl::{self, Object, ObjectId};
    use crate::source_format::{FileType, SourceFormat};
    use crate::text::DisplayText;
    use std::time::Duration;

    fn url(text: &str) -> HttpUrl {
        HttpUrl::parse(text, AddressPolicy::PrivateLan).unwrap()
    }

    fn track() -> (Item, Resource) {
        let resource = Resource {
            url: url("http://192.168.1.10:8200/item/a$1?x=1&y=2"),
            protocol_info: r#"http-get:*:audio/flac:DLNA.ORG_OP=01;X="<&>""#.to_string(),
            duration: Some(Duration::from_millis(3_849_533)),
            source_format: SourceFormat {
                file_type: Some(FileType::Flac),
                bits_per_second: Some(5_204_000),
                sample_frequency_hz: Some(192_000),
                bits_per_sample: Some(24),
            },
        };
        let item = Item {
            id: ObjectId::new(r#"a$1" x="<&"#),
            title: DisplayText::new("Q & A <live> \"1\" </dc:title>"),
            artist: Some(DisplayText::new("Danger Mouse & Black Thought")),
            album: Some(DisplayText::new("<Album>")),
            cover: None,
            resource: Ok(resource.clone()),
        };
        (item, resource)
    }

    /// Reads the document back with the parser of this crate.
    fn read_back(document: &str) -> Item {
        match didl::parse(document, &url("http://192.168.1.10/"))
            .unwrap()
            .as_slice()
        {
            [Object::Item(item)] => item.clone(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn every_value_is_kept() {
        let (item, resource) = track();
        let document = write(&item, &resource);
        assert_eq!(read_back(&document), item);
        assert!(document.contains(r#" duration="1:04:09.533" bitrate="650500" "#));
    }

    #[test]
    fn unknown_values_are_left_out() {
        let (mut item, mut resource) = track();
        item.artist = None;
        item.album = None;
        resource.duration = None;
        resource.source_format = SourceFormat::default();
        let document = write(&item, &resource);
        let result = read_back(&document);
        assert_eq!((result.artist, result.album), (None, None));
        assert_eq!(result.resource.unwrap().duration, None);
        for name in [
            "creator", "artist", "album", "duration", "bitrate", "Freq", "bits",
        ] {
            assert!(!document.contains(name), "{name}");
        }
    }
}
