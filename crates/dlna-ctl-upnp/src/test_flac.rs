//! Makes small FLAC files for the tests.

use crate::flac::{MARKER, STREAM_INFO, STREAM_INFO_LENGTH, StreamFormat, crc8, crc16};

pub(crate) const CD: StreamFormat = StreamFormat {
    sample_rate: 44_100,
    channels: 2,
    bits_per_sample: 16,
};

/// A frame with 16-bit stereo samples and no compression. `number` is
/// already in its coded form.
pub(crate) fn frame_with(sync: u8, sizes: u8, layout: u8, number: &[u8], audio: &[u8]) -> Vec<u8> {
    assert_eq!(audio.len() % 4, 0);
    let mut bytes = vec![0xff, sync, 0x70 | sizes, layout];
    bytes.extend(number);
    bytes.extend((audio.len() as u16 / 4 - 1).to_be_bytes());
    bytes.push(crc8(&bytes));
    for channel in audio.chunks(audio.len() / 2) {
        bytes.push(0b0000_0010); // "not compressed"
        bytes.extend(channel);
    }
    bytes.extend(crc16(0, &bytes).to_be_bytes());
    bytes
}

pub(crate) fn frame(number: u8, audio: &[u8]) -> Vec<u8> {
    frame_with(0xf8, 9, 0x18, &[number], audio)
}

pub(crate) fn metadata(kind: u8, content: &[u8]) -> Vec<u8> {
    let mut bytes = (content.len() as u32).to_be_bytes().to_vec();
    bytes[0] = kind;
    bytes.extend(content);
    bytes
}

pub(crate) fn stream_info(format: StreamFormat) -> Vec<u8> {
    let mut content = vec![0; STREAM_INFO_LENGTH];
    let bits = format.sample_rate << 12
        | u32::from(format.channels - 1) << 9
        | u32::from(format.bits_per_sample - 1) << 4;
    content[10..14].copy_from_slice(&bits.to_be_bytes());
    content
}

pub(crate) fn file(frames: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = MARKER.to_vec();
    bytes.extend(metadata(STREAM_INFO, &stream_info(CD)));
    bytes.extend(metadata(0x84, b"some tags"));
    bytes.extend(frames.concat());
    bytes
}
