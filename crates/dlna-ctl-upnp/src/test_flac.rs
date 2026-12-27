//! Makes small FLAC files for the tests.

use bytes::{BufMut, BytesMut};

use crate::flac::{MARKER, STREAM_INFO, STREAM_INFO_LENGTH, StreamFormat, crc8, crc16};
use crate::flac_joiner::put_number;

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

/// A frame that says it has 8192 samples of stereo. The audio can be anything,
/// because nothing here decodes it.
pub(crate) fn frame_of(sync: u8, number: u64, audio: &[u8]) -> Vec<u8> {
    let mut bytes = BytesMut::from([0xff, sync, 0xd9, 0x18].as_slice());
    put_number(&mut bytes, number);
    bytes.put_u8(crc8(&bytes));
    bytes.put_slice(audio);
    bytes.put_u16(crc16(0, &bytes));
    bytes.to_vec()
}

/// A file that says how large its blocks are and how many samples it has.
pub(crate) fn file_with(block: u16, samples: u64, frames: &[Vec<u8>]) -> Vec<u8> {
    let mut info = stream_info(CD);
    info[..2].copy_from_slice(&block.to_be_bytes());
    info[2..4].copy_from_slice(&block.to_be_bytes());
    let bits = u64::from_be_bytes(info[10..18].try_into().unwrap()) | samples;
    info[10..18].copy_from_slice(&bits.to_be_bytes());
    file_of(&info, frames)
}

pub(crate) fn file(frames: &[Vec<u8>]) -> Vec<u8> {
    file_of(&stream_info(CD), frames)
}

fn file_of(info: &[u8], frames: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = MARKER.to_vec();
    bytes.extend(metadata(STREAM_INFO, info));
    bytes.extend(metadata(0x84, b"some tags"));
    bytes.extend(frames.concat());
    bytes
}
