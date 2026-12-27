//! What the fuzz targets in `fuzz/` need from the private parts of this crate.
//! No other build has this module.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};

use crate::address::{AddressPolicy, HttpUrl};
use crate::description::Description;
use crate::didl::Object;
use crate::flac::{self, FrameReader};
use crate::http::Reply;
use crate::rendering_control::VolumeRange;
use crate::soap::{Arguments, SoapError};
use crate::xml::XmlError;
use crate::{description, didl, discovery, rendering_control, soap, stream_server, test_flac};

/// The device that sent the bytes.
pub const SENDER: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 10);
pub const STREAM_PATH: &str = "/1.flac";

#[allow(clippy::unwrap_used)]
fn location() -> HttpUrl {
    HttpUrl::parse("http://192.168.1.10:8200/a/b", AddressPolicy::PrivateLan).unwrap()
}

pub fn read_search_reply(reply: &[u8]) -> Option<HttpUrl> {
    discovery::read_reply(reply, SENDER, AddressPolicy::PrivateLan).ok()
}

pub fn parse_description(document: &[u8]) -> Result<Description, XmlError> {
    description::parse(document, &location())
}

pub fn parse_volume_range(document: &[u8]) -> Result<VolumeRange, XmlError> {
    rendering_control::parse_range(document)
}

pub fn read_soap_reply(action: &str, status: u16, body: &[u8]) -> Result<Arguments, SoapError> {
    let body = body.to_vec();
    soap::read_reply(action, &Reply { status, body })
}

pub fn parse_didl(text: &str) -> Result<Vec<Object>, XmlError> {
    didl::parse(text, &location())
}

/// Answers one connection, on a stream that is already complete.
pub async fn answer_request(connection: impl AsyncRead + AsyncWrite + Unpin) {
    let path = Arc::from(STREAM_PATH);
    stream_server::Answer::complete(path, Duration::from_secs(1))
        .run(connection)
        .await;
}

pub fn crc16(bytes: &[u8]) -> u16 {
    flac::crc16(0, bytes)
}

/// Searches `bytes` for a frame of the file that `reader` reads.
pub fn find_frame(reader: &FrameReader, bytes: &[u8]) {
    if let Some(info) = reader.info() {
        let _ = flac::find_frame(bytes, info);
    }
}

/// A file with good checksums. Each frame has up to 64 bytes of `audio`.
pub fn flac_file(audio: &[u8]) -> Vec<u8> {
    let frames: Vec<_> = audio
        .chunks(64)
        .zip(0..)
        .map(|(audio, number)| test_flac::frame_of(0xf8, number, audio))
        .collect();
    test_flac::file(&frames)
}
