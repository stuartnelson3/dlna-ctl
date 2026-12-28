//! Makes FLAC files with a number in each frame, to see which ones arrive.

use std::time::Duration;

use super::File;

/// Samples in each frame.
pub const BLOCK: u32 = 4096;

/// A valid file at 44.1 kHz. Frame 2 of track 3 has the number `0x0302`.
pub fn file(name: &'static str, track: u8, frames: u16) -> File {
    file_at(name, track, frames, 44_100)
}

/// How many frames of a loud file are large. All of them would take a long time
/// to make.
const LOUD_FRAMES: u16 = 300;

/// Like [`file`], but the frames of the first 28 seconds are as large as those
/// of loud music.
pub fn loud(name: &'static str, track: u8, frames: u16) -> File {
    build(name, track, frames, 44_100, LOUD_FRAMES)
}

/// `rate` is 44,100 or 96,000.
pub fn file_at(name: &'static str, track: u8, frames: u16, rate: u32) -> File {
    build(name, track, frames, rate, 0)
}

/// The first `large` frames have their number once for each sample, and the
/// others once for all.
fn build(name: &'static str, track: u8, frames: u16, rate: u32, large: u16) -> File {
    let samples = u64::from(frames) * u64::from(BLOCK);
    let mut bytes = b"fLaC".to_vec();
    bytes.extend([0x80, 0, 0, 34]);
    bytes.extend([(BLOCK >> 8) as u8, 0, (BLOCK >> 8) as u8, 0]);
    bytes.extend([0; 6]);
    // 20 bits of rate, 3 of channels, 5 of depth and 36 of length.
    let format = u64::from(rate) << 44 | 1 << 41 | 15 << 36 | samples;
    bytes.extend(format.to_be_bytes());
    bytes.extend([0; 16]);
    for number in 0..frames {
        let value = u16::from(track) << 8 | number & 0xff;
        let values = if number < large { BLOCK as usize } else { 1 };
        bytes.extend(frame(number, value, rate, values));
    }
    File {
        name,
        mime: "audio/flac",
        bytes,
        duration: Duration::from_millis(samples * 1000 / u64::from(rate)),
        breaks_at: None,
    }
}

/// A file that is not FLAC.
pub fn other(name: &'static str) -> File {
    File {
        name,
        mime: "audio/mpeg",
        bytes: vec![0x55; 20_000],
        duration: super::OTHER_LENGTH,
        breaks_at: None,
    }
}

/// The numbers of the first `frames` frames of a track.
pub fn numbers(track: u8, frames: u8) -> impl Iterator<Item = u16> {
    (0..frames).map(move |number| u16::from_be_bytes([track, number]))
}

/// The number in a frame, also if the frame has another header now.
pub fn number_in(frame: &[u8]) -> u16 {
    // The last sample has two bytes, and a checksum of two bytes follows.
    let value = frame[frame.len() - 4..frame.len() - 2].try_into().unwrap();
    u16::from_be_bytes(value)
}

/// A frame of stereo with 16 bits, where each sample has the same value.
fn frame(number: u16, value: u16, rate: u32, values: usize) -> Vec<u8> {
    let rate = if rate == 96_000 { 0x0b } else { 0x09 };
    let mut bytes = vec![0xff, 0xf8, 0xc0 | rate, 0x18];
    // FLAC writes the number like a character in UTF-8. No frame of a test
    // reaches the numbers that are not characters.
    let number = char::from_u32(number.into()).unwrap();
    bytes.extend(number.to_string().bytes());
    bytes.push(crc(8, 0x07, &bytes) as u8);
    for _channel in 0..2 {
        // The type is "constant" or "verbatim".
        bytes.push(if values == 1 { 0 } else { 2 });
        bytes.extend(value.to_be_bytes().repeat(values));
    }
    bytes.extend(crc(16, 0x8005, &bytes).to_be_bytes());
    bytes
}

fn crc(bits: u32, polynomial: u16, bytes: &[u8]) -> u16 {
    let top = 1 << (bits - 1);
    let mask = (top - 1) | top;
    bytes.iter().fold(0, |crc, byte| {
        (0..8).fold(crc ^ u16::from(*byte) << (bits - 8), |crc, _| {
            let next = (crc << 1) & mask;
            if crc & top == 0 {
                next
            } else {
                next ^ polynomial
            }
        })
    })
}
