//! Joins the frames of several FLAC files into one stream without an end.
//!
//! The audio data does not change. Each frame gets a new number and new
//! checksums, because the numbers of a stream must not start again.

use bytes::{BufMut, Bytes, BytesMut};

use crate::flac::{Frame, MARKER, STREAM_INFO, STREAM_INFO_LENGTH, StreamFormat, crc8, crc16};

/// The start of a frame whose stream has blocks of different sizes. The last
/// frame of a track is shorter than the others, so no other form fits.
const SYNC: [u8; 2] = [0xff, 0xf9];

/// The number of a sample has at most 36 bits. That is four days at 192 kHz.
const MAX_SAMPLES: u64 = 1 << 36;

/// One stream. All its frames have the same format.
#[derive(Debug)]
pub struct Joiner {
    format: StreamFormat,
    samples: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinError {
    /// The frame does not match the stream.
    OtherFormat,
    /// The stream cannot count any further.
    StreamFull,
}

impl Joiner {
    pub fn new(format: StreamFormat) -> Self {
        Self { format, samples: 0 }
    }

    pub fn format(&self) -> StreamFormat {
        self.format
    }

    /// How many samples the stream has so far, for each channel.
    pub fn samples(&self) -> u64 {
        self.samples
    }

    /// What the stream begins with. The length, the sizes of the frames and
    /// the MD5 value are zero, which means "not known".
    pub fn header(&self) -> Bytes {
        let StreamFormat {
            sample_rate,
            channels,
            bits_per_sample,
        } = self.format;
        let mut header = BytesMut::with_capacity(MARKER.len() + 4 + STREAM_INFO_LENGTH);
        header.put_slice(MARKER);
        header.put_u32((0x80 | u32::from(STREAM_INFO)) << 24 | STREAM_INFO_LENGTH as u32);
        header.put_u16(16); // the smallest block that the format allows
        header.put_u16(u16::MAX); // the largest one
        header.put_bytes(0, 6);
        header.put_u32(
            sample_rate << 12
                | u32::from(channels.saturating_sub(1)) << 9
                | u32::from(bits_per_sample.saturating_sub(1)) << 4,
        );
        header.put_bytes(0, 4 + 16);
        header.freeze()
    }

    /// Adds a frame to the end of the stream, and gives its new bytes.
    pub fn add(&mut self, frame: &Frame) -> Result<Bytes, JoinError> {
        if frame.format() != self.format {
            return Err(JoinError::OtherFormat);
        }
        let samples = self.samples + u64::from(frame.samples());
        if samples > MAX_SAMPLES {
            return Err(JoinError::StreamFull);
        }
        // A number has up to 7 bytes.
        let mut bytes = BytesMut::with_capacity(frame.bytes().len() + 7);
        bytes.put_slice(&SYNC);
        bytes.put_slice(frame.layout());
        put_number(&mut bytes, self.samples);
        bytes.put_slice(frame.sizes());
        bytes.put_u8(crc8(&bytes));
        bytes.put_slice(frame.audio());
        bytes.put_u16(crc16(0, &bytes));
        self.samples = samples;
        Ok(bytes.freeze())
    }
}

/// Writes a number of up to 36 bits in a form like UTF-8. The first byte has
/// as many ones as there are bytes. Each other byte has 6 bits of the number.
pub(crate) fn put_number(bytes: &mut BytesMut, number: u64) {
    if number < 0x80 {
        bytes.put_u8(number as u8);
        return;
    }
    let mut length = 2;
    while length < 7 && number >> (5 * length + 1) != 0 {
        length += 1;
    }
    let ones = 0xff_u8 << (8 - length);
    bytes.put_u8(ones | (number >> (6 * (length - 1))) as u8);
    for index in (0..length - 1).rev() {
        bytes.put_u8(0x80 | (number >> (6 * index)) as u8 & 0x3f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flac::{FrameReader, read_number};
    use crate::test_flac::{CD, file, frame, frame_with};

    fn read(bytes: &[u8]) -> (StreamFormat, Vec<Frame>) {
        let mut reader = FrameReader::new();
        reader.push(bytes);
        reader.end();
        let mut frames = Vec::new();
        while let Some(frame) = reader.next_frame().unwrap() {
            frames.push(frame);
        }
        (reader.format().unwrap(), frames)
    }

    fn number(number: u64) -> Vec<u8> {
        let mut bytes = BytesMut::new();
        put_number(&mut bytes, number);
        bytes.to_vec()
    }

    #[test]
    fn numbers_up_to_0x10ffff_are_utf_8() {
        for value in [
            '\0',
            '\x7f',
            '\u{80}',
            'é',
            '\u{7ff}',
            '\u{800}',
            '€',
            '\u{10ffff}',
        ] {
            let expected = value.to_string().into_bytes();
            assert_eq!(number(value as u64), expected, "{value:?}");
        }
    }

    #[test]
    fn longer_numbers_go_on_in_the_same_way() {
        let cases: [(u64, &[u8]); 7] = [
            (0x1f_ffff, &[0xf7, 0xbf, 0xbf, 0xbf]),
            (0x20_0000, &[0xf8, 0x88, 0x80, 0x80, 0x80]),
            (0x3ff_ffff, &[0xfb, 0xbf, 0xbf, 0xbf, 0xbf]),
            (0x400_0000, &[0xfc, 0x84, 0x80, 0x80, 0x80, 0x80]),
            (0x7fff_ffff, &[0xfd, 0xbf, 0xbf, 0xbf, 0xbf, 0xbf]),
            (0x8000_0000, &[0xfe, 0x82, 0x80, 0x80, 0x80, 0x80, 0x80]),
            (MAX_SAMPLES - 1, &[0xfe, 0xbf, 0xbf, 0xbf, 0xbf, 0xbf, 0xbf]),
        ];
        for (value, expected) in cases {
            assert_eq!(number(value), expected, "{value:x}");
            assert_eq!(read_number(expected), Some((value, expected.len())));
        }
    }

    #[test]
    fn two_files_become_one_stream_with_the_same_audio() {
        let first = file(&[frame(0, &[7; 640]), frame(1, &[0xff; 64])]);
        // Already with blocks of different sizes, and the longest number.
        let long = [0xfe, 0xbf, 0xbf, 0xbf, 0xbf, 0xbf, 0xbf];
        let second = file(&[
            frame_with(0xf9, 9, 0x18, &[0], &[1; 128]),
            frame_with(0xf9, 9, 0x18, &long, &[2; 64]),
        ]);

        let mut joiner = Joiner::new(CD);
        let mut stream = joiner.header().to_vec();
        let mut sources = Vec::new();
        for bytes in [first, second] {
            let (format, frames) = read(&bytes);
            assert_eq!(format, joiner.format());
            for frame in frames {
                stream.extend(joiner.add(&frame).unwrap());
                sources.push(frame);
            }
        }

        let (format, joined) = read(&stream);
        assert_eq!(format, CD);
        assert_eq!(joined.len(), 4);
        let mut samples = 0;
        for (source, joined) in sources.iter().zip(&joined) {
            assert_eq!(joined.audio(), source.audio());
            assert_eq!(joined.samples(), source.samples());
            let start = [&[0xff, 0xf9], source.layout(), &number(samples)].concat();
            assert!(joined.bytes().starts_with(&start));
            samples += u64::from(source.samples());
        }
        assert_eq!(joiner.samples(), samples);
        assert_eq!(samples, 160 + 16 + 32 + 16);
    }

    #[test]
    fn the_header_leaves_open_what_is_not_known() {
        let format = StreamFormat {
            sample_rate: 192_000,
            channels: 8,
            bits_per_sample: 24,
        };
        let mut expected = b"fLaC\x80\0\0\x22\0\x10\xff\xff\0\0\0\0\0\0".to_vec();
        expected.extend([0x2e, 0xe0, 0x0f, 0x70]);
        expected.extend([0; 20]);
        assert_eq!(Joiner::new(format).header(), expected);
    }

    #[test]
    fn a_frame_that_does_not_match_is_refused() {
        let (_, frames) = read(&file(&[frame(0, &[7; 64])]));
        for other in [
            StreamFormat {
                sample_rate: 48_000,
                ..CD
            },
            StreamFormat { channels: 1, ..CD },
            StreamFormat {
                bits_per_sample: 24,
                ..CD
            },
        ] {
            let mut joiner = Joiner::new(other);
            assert_eq!(joiner.add(&frames[0]), Err(JoinError::OtherFormat));
            assert_eq!(joiner.samples(), 0);
        }
    }

    #[test]
    fn a_stream_ends_before_its_numbers_run_out() {
        let (_, frames) = read(&file(&[frame(0, &[7; 64])]));
        let mut joiner = Joiner::new(CD);
        joiner.samples = MAX_SAMPLES - 16;
        assert!(joiner.add(&frames[0]).is_ok());
        assert_eq!(joiner.add(&frames[0]), Err(JoinError::StreamFull));
        assert_eq!(joiner.samples(), MAX_SAMPLES);
    }
}
