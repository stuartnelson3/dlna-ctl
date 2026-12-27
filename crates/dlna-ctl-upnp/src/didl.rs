//! DIDL-Lite: the list of containers and tracks in a `Browse` reply.

use std::time::Duration;

use quick_xml::events::{BytesStart, Event};

use crate::address::{HttpUrl, UrlError};
use crate::source_format::SourceFormat;
use crate::text::DisplayText;
use crate::time;
use crate::xml::{XmlError, XmlReader, attribute, local_name};

/// The ID of an object on a media server.
///
/// Its content has meaning only for the server. Send it back as it is, and do
/// not show it: this type has no `Display`, and nothing cleans the text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjectId(String);

impl ObjectId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The container that holds everything. UPnP gives it this ID.
    pub fn root() -> Self {
        Self::new("0")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "a full list of 10,000 objects needs only 3 MB"
)]
pub enum Object {
    Container(Container),
    Item(Item),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    pub id: ObjectId,
    pub title: DisplayText,
    pub child_count: Option<u32>,
    /// The artist of an album.
    pub artist: Option<DisplayText>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: ObjectId,
    pub title: DisplayText,
    pub artist: Option<DisplayText>,
    pub album: Option<DisplayText>,
    /// A picture of the album, on the media server.
    pub cover: Option<HttpUrl>,
    /// The file to play, or the reason that there is none.
    pub resource: Result<Resource, Unplayable>,
}

/// A file on the media server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub url: HttpUrl,
    /// What the server says about the format. The amp needs it unchanged.
    pub protocol_info: String,
    pub duration: Option<Duration>,
    pub source_format: SourceFormat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unplayable {
    /// The item has no file that a renderer can get over HTTP.
    NoHttpResource,
    /// The URL was refused. It must be on the media server.
    Url(UrlError),
}

/// Reads the objects in the order of the document. The server chose that
/// order, and it is the only track order there is.
///
/// `server` is a URL on the media server.
pub(crate) fn parse(document: &str, server: &HttpUrl) -> Result<Vec<Object>, XmlError> {
    let mut reader = XmlReader::new(document);
    find_root(&mut reader)?;

    let mut objects = Vec::new();
    loop {
        match reader.next()? {
            Event::Start(element) => match local_name(&element).as_str() {
                "container" => {
                    objects.push(Object::Container(read_container(&mut reader, &element)?));
                }
                "item" => objects.push(Object::Item(read_item(&mut reader, &element, server)?)),
                _ => reader.skip_element()?,
            },
            Event::End(_) => return Ok(objects),
            _ => {}
        }
    }
}

fn find_root(reader: &mut XmlReader<'_>) -> Result<(), XmlError> {
    loop {
        match reader.next()? {
            Event::Start(element) if local_name(&element) == "DIDL-Lite" => return Ok(()),
            Event::Start(_) => return Err(XmlError::Missing),
            _ => {}
        }
    }
}

fn read_container(
    reader: &mut XmlReader<'_>,
    element: &BytesStart<'_>,
) -> Result<Container, XmlError> {
    let mut title = None;
    let mut artist = None;
    let mut creator = None;
    loop {
        match reader.next()? {
            Event::Start(child) => match local_name(&child).as_str() {
                "title" => keep_first(&mut title, reader.read_text()?),
                "artist" => keep_first(&mut artist, reader.read_text()?),
                "creator" => keep_first(&mut creator, reader.read_text()?),
                _ => reader.skip_element()?,
            },
            Event::End(_) => break,
            _ => {}
        }
    }
    Ok(Container {
        id: read_id(element)?,
        title: title.unwrap_or_default(),
        child_count: attribute(element, "childCount")?.and_then(|count| time::number(&count)),
        artist: artist.or(creator),
    })
}

fn read_item(
    reader: &mut XmlReader<'_>,
    element: &BytesStart<'_>,
    server: &HttpUrl,
) -> Result<Item, XmlError> {
    let mut title = None;
    let mut artist = None;
    let mut creator = None;
    let mut album = None;
    let mut cover = None;
    let mut resource = Err(Unplayable::NoHttpResource);
    loop {
        match reader.next()? {
            Event::Start(child) => match local_name(&child).as_str() {
                "title" => keep_first(&mut title, reader.read_text()?),
                "artist" => keep_first(&mut artist, reader.read_text()?),
                "creator" => keep_first(&mut creator, reader.read_text()?),
                "album" => keep_first(&mut album, reader.read_text()?),
                "albumArtURI" => {
                    let url = reader.read_text()?;
                    // An empty one would be the URL of the server itself.
                    if cover.is_none() && !url.is_empty() {
                        cover = server.resolve(&url).ok();
                    }
                }
                "res" => {
                    let url = reader.read_text()?;
                    // The first file that can play wins.
                    if resource.is_err()
                        && let Some(result) = read_resource(&child, &url, server)?
                    {
                        resource = result;
                    }
                }
                _ => reader.skip_element()?,
            },
            Event::End(_) => break,
            _ => {}
        }
    }
    Ok(Item {
        id: read_id(element)?,
        title: title.unwrap_or_default(),
        artist: artist.or(creator),
        album,
        cover,
        resource,
    })
}

/// Whether this is a picture or a video. An unknown type can still be music.
fn is_seen(protocol_info: &str) -> bool {
    let mime = protocol_info.split(':').nth(2).unwrap_or_default();
    let kind = mime.split('/').next().unwrap_or_default();
    ["image", "video"]
        .iter()
        .any(|seen| kind.eq_ignore_ascii_case(seen))
}

/// Reads a `<res>` element. The result is `None` if it is not for HTTP, or if
/// it is a picture or a video.
fn read_resource(
    element: &BytesStart<'_>,
    url: &str,
    server: &HttpUrl,
) -> Result<Option<Result<Resource, Unplayable>>, XmlError> {
    let protocol_info = attribute(element, "protocolInfo")?.unwrap_or_default();
    if !protocol_info.starts_with("http-get:") || is_seen(&protocol_info) {
        return Ok(None);
    }
    let url = match server.resolve(url) {
        Ok(url) => url,
        Err(error) => return Ok(Some(Err(Unplayable::Url(error)))),
    };
    Ok(Some(Ok(Resource {
        url,
        source_format: SourceFormat::read(element, &protocol_info)?,
        protocol_info,
        duration: attribute(element, "duration")?
            .and_then(|duration| time::parse(&duration))
            // A zero means that the server does not know it.
            .filter(|duration| !duration.is_zero()),
    })))
}

fn read_id(element: &BytesStart<'_>) -> Result<ObjectId, XmlError> {
    attribute(element, "id")?
        .map(ObjectId)
        .ok_or(XmlError::Missing)
}

fn keep_first(slot: &mut Option<DisplayText>, value: String) {
    slot.get_or_insert_with(|| DisplayText::new(&value));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::AddressPolicy;
    use crate::source_format::FileType;
    use std::net::Ipv4Addr;

    const FLAC: &str =
        "http-get:*:audio/flac:DLNA.ORG_OP=01;DLNA.ORG_FLAGS=01700000000000000000000000000000";

    fn server() -> HttpUrl {
        let text = "http://192.168.1.10:8200/ContentDirectory/control";
        HttpUrl::parse(text, AddressPolicy::PrivateLan).unwrap()
    }

    fn didl(objects: &str) -> String {
        format!(
            r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/">{objects}</DIDL-Lite>"#
        )
    }

    /// An item in the form that dlna-rs sends.
    fn item(res: &str) -> String {
        didl(&format!(
            r#"<item id="albums$1f" parentID="albums$1" restricted="1"><dc:title>One &amp; Two</dc:title><dc:creator>Someone</dc:creator><upnp:artist>Someone</upnp:artist><upnp:album>An Album</upnp:album><upnp:genre>Jazz</upnp:genre><upnp:class>object.item.audioItem.musicTrack</upnp:class>{res}</item>"#
        ))
    }

    fn res(attributes: &str) -> String {
        format!(
            r#"<res protocolInfo="{FLAC}" {attributes}>http://192.168.1.10:8200/item/albums$1f</res>"#
        )
    }

    fn read_one(document: &str) -> Item {
        let mut objects = parse(document, &server()).unwrap();
        assert_eq!(objects.len(), 1);
        match objects.pop() {
            Some(Object::Item(item)) => item,
            other => panic!("not an item: {other:?}"),
        }
    }

    fn resource(attributes: &str) -> Resource {
        read_one(&item(&res(attributes))).resource.unwrap()
    }

    #[test]
    fn a_track_from_dlna_rs_is_read() {
        let attributes = r#"size="24768926" duration="0:04:09.533" bitrate="99250" sampleFrequency="192000" bitsPerSample="24" nrAudioChannels="2""#;
        let item = read_one(&item(&res(attributes)));
        assert_eq!(item.id.as_str(), "albums$1f");
        assert_eq!(item.title.as_str(), "One & Two");
        assert_eq!(item.artist, Some(DisplayText::new("Someone")));
        assert_eq!(item.album, Some(DisplayText::new("An Album")));

        let resource = item.resource.unwrap();
        assert_eq!(
            resource.url.as_str(),
            "http://192.168.1.10:8200/item/albums$1f"
        );
        assert_eq!(resource.protocol_info, FLAC);
        assert_eq!(resource.duration, Some(Duration::from_millis(249_533)));
        assert_eq!(
            resource.source_format,
            SourceFormat {
                file_type: Some(FileType::Flac),
                bits_per_second: Some(794_000),
                sample_frequency_hz: Some(192_000),
                bits_per_sample: Some(24),
            }
        );
    }

    #[test]
    fn a_track_with_no_usable_attributes_still_plays() {
        for value in ["0", "", "abc", "4294967296"] {
            let resource = resource(&format!(
                r#"bitrate="{value}" bitsPerSample="{value}" duration="{value}""#
            ));
            assert_eq!(resource.source_format.bits_per_second, None, "{value}");
            assert_eq!(resource.source_format.bits_per_sample, None, "{value}");
            assert_eq!(resource.duration, None, "{value}");
        }
        assert_eq!(resource("").duration, None);
        assert_eq!(resource(r#"duration="0:00:00.000""#).duration, None);
    }

    #[test]
    fn containers_and_items_stay_in_the_order_of_the_server() {
        let document = didl(
            r#"<container id="b$2" childCount="12"><dc:title>B</dc:title></container>
            <item id="z"><dc:title>Z</dc:title></item>
            <container id="a$1" childCount="x"><dc:title>A</dc:title></container>"#,
        );
        let objects = parse(&document, &server()).unwrap();
        let summary: Vec<_> = objects
            .iter()
            .map(|object| match object {
                Object::Container(c) => (c.id.as_str(), c.title.as_str(), c.child_count),
                Object::Item(i) => (i.id.as_str(), i.title.as_str(), None),
            })
            .collect();
        assert_eq!(
            summary,
            [("b$2", "B", Some(12)), ("z", "Z", None), ("a$1", "A", None)]
        );
    }

    #[test]
    fn an_album_can_have_an_artist() {
        let artist = |fields: &str| {
            let text = format!(r#"<container id="1"><dc:title>A</dc:title>{fields}</container>"#);
            match parse(&didl(&text), &server()).unwrap().pop() {
                Some(Object::Container(container)) => container.artist,
                other => panic!("not a container: {other:?}"),
            }
        };
        let name = |name| Some(DisplayText::new(name));
        assert_eq!(artist(""), None);
        assert_eq!(artist("<dc:creator>B&#27;</dc:creator>"), name("B"));
        let both = "<dc:creator>B</dc:creator><upnp:artist>C &amp; D</upnp:artist>";
        assert_eq!(artist(both), name("C & D"));
    }

    #[test]
    fn a_cover_must_be_on_the_media_server() {
        let cover = |urls: &[&str]| {
            let art = |url: &&str| format!("<upnp:albumArtURI>{url}</upnp:albumArtURI>");
            let art: String = urls.iter().map(art).collect();
            let item = read_one(&didl(&format!(r#"<item id="1">{art}</item>"#)));
            item.cover.map(|url| url.as_str().to_string())
        };
        let good = "http://192.168.1.10:8200/art/albums$1f";
        assert_eq!(cover(&[good]).as_deref(), Some(good));
        assert_eq!(cover(&["/art/albums$1f"]).as_deref(), Some(good));
        let bad = [
            "http://192.168.1.1/art",
            "http://example.com/art",
            "https://192.168.1.10/art",
            "file:///etc/passwd",
            "",
            " ",
        ];
        for url in bad {
            assert_eq!(cover(&[url]), None, "{url:?}");
        }
        assert_eq!(cover(&[]), None);
        // The first good one counts.
        let more = [bad[0], good, "/other"];
        assert_eq!(cover(&more).as_deref(), Some(good));
    }

    #[test]
    fn an_id_is_kept_and_a_title_is_cleaned() {
        let document = didl(
            r#"<item id=" a&amp;b&#27;%20&#233; "><dc:title>a&#27;[2Jb &lt;i&gt; "c"</dc:title></item>"#,
        );
        let item = read_one(&document);
        assert_eq!(item.id.as_str(), " a&b\u{1b}%20é ");
        assert_eq!(item.title.as_str(), "a[2Jb <i> \"c\"");
    }

    #[test]
    fn a_track_on_another_host_is_unplayable() {
        let document = item(&res("").replace("192.168.1.10", "192.168.1.1"));
        assert_eq!(
            read_one(&document).resource,
            Err(Unplayable::Url(UrlError::DifferentHost {
                expected: Ipv4Addr::new(192, 168, 1, 10),
                found: Ipv4Addr::new(192, 168, 1, 1),
            }))
        );
        for url in ["https://192.168.1.10/a", "file:///etc/passwd"] {
            let document = item(&format!(r#"<res protocolInfo="{FLAC}">{url}</res>"#));
            assert_eq!(
                read_one(&document).resource,
                Err(Unplayable::Url(UrlError::NotHttp))
            );
        }
    }

    #[test]
    fn the_first_playable_file_is_used_with_its_own_format() {
        let other_protocol = r#"<res protocolInfo="rtsp-rtp-udp:*:audio/L16:*" bitsPerSample="8">rtsp://192.168.1.10/a</res>"#;
        let other_host = r#"<res protocolInfo="http-get:*:audio/flac:*" bitsPerSample="8">http://192.168.1.1/a</res>"#;
        let good = res(r#"bitsPerSample="24""#);
        let second = res(r#"bitsPerSample="16""#);
        let all = format!("{other_protocol}{other_host}{good}{second}");
        let resource = read_one(&item(&all)).resource.unwrap();
        assert_eq!(resource.source_format.bits_per_sample, Some(24));

        for no_http in ["", other_protocol, "<res>http://192.168.1.10/a</res>"] {
            assert_eq!(
                read_one(&item(no_http)).resource,
                Err(Unplayable::NoHttpResource)
            );
        }
    }

    #[test]
    fn a_picture_or_a_video_is_not_a_track() {
        for mime in ["image/jpeg", "video/mp4", "IMAGE/png"] {
            let picture =
                format!(r#"<res protocolInfo="http-get:*:{mime}:*">http://192.168.1.10/a</res>"#);
            assert_eq!(
                read_one(&item(&picture)).resource,
                Err(Unplayable::NoHttpResource)
            );
            // The cover can come before the music.
            let all = format!("{picture}{}", res(""));
            assert!(read_one(&item(&all)).resource.is_ok());
        }
    }

    #[test]
    fn the_artist_can_come_from_the_creator() {
        let document = didl(r#"<item id="1"><dc:creator>C</dc:creator></item>"#);
        assert_eq!(read_one(&document).artist, Some(DisplayText::new("C")));
        let document = didl(
            r#"<item id="1"><dc:creator>C</dc:creator><upnp:artist>A</upnp:artist><upnp:artist>B</upnp:artist></item>"#,
        );
        assert_eq!(read_one(&document).artist, Some(DisplayText::new("A")));
    }

    #[test]
    fn an_unknown_element_does_not_disturb_the_rest() {
        let document = didl(
            r#"<desc id="x"><item id="no"><title>no</title></item></desc>
            <item id="1"><desc><title>no</title><res>no</res></desc><dc:title>yes</dc:title></item>"#,
        );
        assert_eq!(read_one(&document).title.as_str(), "yes");
    }

    #[test]
    fn an_empty_list_is_valid() {
        assert_eq!(parse(&didl(""), &server()), Ok(Vec::new()));
        assert_eq!(parse("<DIDL-Lite/>", &server()), Ok(Vec::new()));
    }

    #[test]
    fn bad_documents_are_errors() {
        let cut_off = item("").replace("</DIDL-Lite>", "");
        for (document, error) in [
            ("", XmlError::Missing),
            ("<html/>", XmlError::Missing),
            (
                &didl("<item><title>no ID</title></item>"),
                XmlError::Missing,
            ),
            (&cut_off, XmlError::Missing),
            ("<!DOCTYPE x><DIDL-Lite/>", XmlError::Doctype),
            (
                &didl("<item id='1'><title>&x;</title></item>"),
                XmlError::UnknownEntity,
            ),
        ] {
            assert_eq!(parse(document, &server()), Err(error), "{document}");
        }
    }
}
