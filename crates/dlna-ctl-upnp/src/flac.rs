//! FLAC, as far as it is needed to join files: where each frame begins and
//! ends. This does not decode audio.
//!
//! The format is in RFC 9639. A file has a marker, some metadata blocks and
//! then frames. A frame does not say how long it is, so the reader has to look
//! for its end.

use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};

pub(crate) const MARKER: &[u8] = b"fLaC";
pub(crate) const STREAM_INFO: u8 = 0;
pub(crate) const STREAM_INFO_LENGTH: usize = 34;

/// The longest frame header: 4 fixed bytes, a number of up to 7, a block size
/// and a sample rate of up to 2 each, and a checksum.
const MAX_HEADER: usize = 16;

/// The largest frame. A stereo frame of 65,535 samples with 32 bits, and no
/// compression at all, has 512 KB.
const MAX_FRAME: usize = 2 * 1024 * 1024;

/// The most metadata to pass over. It can hold large pictures.
const MAX_METADATA: usize = 64 * 1024 * 1024;

/// How many places that look like a frame to check in one piece. Audio data
/// looks like one very rarely, but a bad server could send many.
const MAX_CANDIDATES: usize = 8;
/// The most data without a meaning after the last frame. With more, the
/// checksum of a damaged frame could be right by chance too often.
const MAX_OTHER_DATA: usize = 1024;

/// What two files must have in common to be in one stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFormat {
    pub sample_rate: u32,
    pub channels: u8,
    pub bits_per_sample: u8,
}

impl StreamFormat {
    /// How long it takes to play this many samples.
    pub fn duration(&self, samples: u64) -> Duration {
        let rate = u64::from(self.sample_rate.max(1));
        let rest = samples % rate * 1_000_000_000 / rate;
        Duration::from_secs(samples / rate) + Duration::from_nanos(rest)
    }

    /// How many samples play in this time.
    pub(crate) fn samples(&self, time: Duration) -> u64 {
        let rate = u64::from(self.sample_rate);
        let rest = u64::from(time.subsec_nanos()) * rate / 1_000_000_000;
        time.as_secs().saturating_mul(rate).saturating_add(rest)
    }
}

/// What the start of a file says about all of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StreamInfo {
    pub(crate) format: StreamFormat,
    /// The samples in each block, if all blocks but the last have the same
    /// size.
    pub(crate) block_size: Option<u32>,
    pub(crate) samples: Option<u64>,
}

/// One frame, with a correct checksum. Only [`FrameReader`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    bytes: Bytes,
    header: FrameHeader,
}

impl Frame {
    /// `None` if there is nothing between the header and the checksum.
    fn new(bytes: Bytes, header: FrameHeader) -> Option<Self> {
        let frame = Self { bytes, header };
        (!frame.audio().is_empty()).then_some(frame)
    }

    /// The frame as it is in the file.
    pub fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// How many samples it has for each channel.
    pub fn samples(&self) -> u32 {
        self.header.samples
    }

    pub fn format(&self) -> StreamFormat {
        self.header.format
    }

    /// The two bytes of the header that say how the audio is stored.
    pub(crate) fn layout(&self) -> &[u8] {
        self.bytes.get(2..4).unwrap_or_default()
    }

    /// The part of the header between the number and the checksum.
    pub(crate) fn sizes(&self) -> &[u8] {
        let end = self.header.length - 1;
        self.bytes
            .get(self.header.number_end..end)
            .unwrap_or_default()
    }

    /// Everything between the header and the checksum.
    pub(crate) fn audio(&self) -> &[u8] {
        let end = self.bytes.len().saturating_sub(2);
        self.bytes.get(self.header.length..end).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlacError {
    /// It is another type of file, or it does not begin with the marker.
    NotFlac,
    /// The metadata or the first frame is not valid.
    Malformed,
    TooMuchMetadata,
    FrameTooLarge,
    /// A frame does not have the format that the file promised.
    FormatChanged,
    /// The file ends in the middle of a frame or of the metadata.
    Truncated,
}

/// Reads a file that arrives in pieces.
///
/// Call [`push`](Self::push) for each piece, and then
/// [`next_frame`](Self::next_frame) until it gives `None`. It keeps no more
/// than one frame and the last piece in memory.
#[derive(Debug)]
pub struct FrameReader {
    buffer: BytesMut,
    ended: bool,
    state: State,
    info: Option<StreamInfo>,
    metadata: usize,
    /// How much of the frame at the start of `buffer` was searched for its
    /// end, and the checksum of that part.
    searched: usize,
    checksum: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Marker,
    MetadataHeader,
    /// Inside a block that does not matter here.
    Metadata {
        left: usize,
        is_last: bool,
    },
    Frames,
    Done,
}

impl Default for FrameReader {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameReader {
    pub fn new() -> Self {
        Self {
            buffer: BytesMut::new(),
            ended: false,
            state: State::Marker,
            info: None,
            metadata: 0,
            searched: 0,
            checksum: 0,
        }
    }

    /// Reads on in the middle of a file. The first byte must be the first one
    /// of a frame.
    pub(crate) fn from_first_frame(info: StreamInfo) -> Self {
        Self {
            state: State::Frames,
            info: Some(info),
            ..Self::new()
        }
    }

    /// Adds the next piece of the file.
    pub fn push(&mut self, piece: &[u8]) {
        if self.state != State::Done {
            self.buffer.extend_from_slice(piece);
        }
    }

    /// Says that the file has no more pieces.
    pub fn end(&mut self) {
        self.ended = true;
    }

    /// The format of the file. It is known before the first frame.
    pub fn format(&self) -> Option<StreamFormat> {
        self.info.map(|info| info.format)
    }

    pub(crate) fn info(&self) -> Option<StreamInfo> {
        self.info
    }

    /// Reads as much of the metadata as there is, and no frame.
    pub(crate) fn read_metadata(&mut self) -> Result<(), FlacError> {
        self.advance_to_frames().map(drop)
    }

    /// Gives the next whole frame. `None` means that it needs another piece,
    /// or after [`end`](Self::end), that there are no more frames.
    ///
    /// After an error, it gives only `None`.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, FlacError> {
        let result = self.advance();
        if result.is_err() {
            self.finish();
        }
        result
    }

    fn finish(&mut self) {
        self.state = State::Done;
        self.buffer = BytesMut::new();
    }

    fn advance(&mut self) -> Result<Option<Frame>, FlacError> {
        if self.advance_to_frames()? {
            self.read_frame()
        } else {
            Ok(None)
        }
    }

    /// Whether the frames can be read now.
    fn advance_to_frames(&mut self) -> Result<bool, FlacError> {
        loop {
            let has_moved = match self.state {
                State::Marker => self.read_marker()?,
                State::MetadataHeader => self.read_metadata_header()?,
                State::Metadata { left, is_last } => self.pass_metadata(left, is_last)?,
                State::Frames => return Ok(true),
                State::Done => return Ok(false),
            };
            if !has_moved {
                return if self.ended {
                    Err(FlacError::Truncated)
                } else {
                    Ok(false)
                };
            }
        }
    }

    // The next three return whether there was enough data to move on.

    fn read_marker(&mut self) -> Result<bool, FlacError> {
        let length = self.buffer.len().min(MARKER.len());
        if self.buffer.get(..length) != MARKER.get(..length) || (self.ended && length == 0) {
            return Err(FlacError::NotFlac);
        }
        if length < MARKER.len() {
            return Ok(false);
        }
        self.buffer.advance(length);
        self.state = State::MetadataHeader;
        Ok(true)
    }

    fn read_metadata_header(&mut self) -> Result<bool, FlacError> {
        let Some(&[kind, a, b, c]) = self.buffer.first_chunk() else {
            return Ok(false);
        };
        let is_last = kind & 0x80 != 0;
        let length = u32::from_be_bytes([0, a, b, c]) as usize;
        // Count the header too, or empty blocks could go on without end.
        self.metadata += 4 + length;
        if self.metadata > MAX_METADATA {
            return Err(FlacError::TooMuchMetadata);
        }
        if self.info.is_none() {
            // The first block must be this one.
            if kind & 0x7f != STREAM_INFO || length != STREAM_INFO_LENGTH {
                return Err(FlacError::Malformed);
            }
            let Some(info) = self.buffer.get(4..4 + STREAM_INFO_LENGTH) else {
                return Ok(false);
            };
            self.info = Some(read_stream_info(info).ok_or(FlacError::Malformed)?);
        }
        self.buffer.advance(4);
        self.state = State::Metadata {
            left: length,
            is_last,
        };
        Ok(true)
    }

    fn pass_metadata(&mut self, left: usize, is_last: bool) -> Result<bool, FlacError> {
        let length = left.min(self.buffer.len());
        self.buffer.advance(length);
        let left = left - length;
        self.state = match (left, is_last) {
            (0, true) => State::Frames,
            (0, false) => State::MetadataHeader,
            _ => State::Metadata { left, is_last },
        };
        Ok(left == 0)
    }

    fn read_frame(&mut self) -> Result<Option<Frame>, FlacError> {
        if self.buffer.len() < MAX_HEADER && !self.ended {
            return Ok(None);
        }
        if self.buffer.is_empty() {
            self.finish();
            return Ok(None);
        }
        let format = self.format().ok_or(FlacError::Malformed)?;
        let Some(header) = FrameHeader::read(&self.buffer, format) else {
            return Err(if is_cut_off_header(&self.buffer) {
                FlacError::Truncated
            } else {
                FlacError::Malformed
            });
        };
        if header.format != format {
            return Err(FlacError::FormatChanged);
        }
        let Some(length) = self.find_end(&header)? else {
            return Ok(None);
        };
        self.searched = 0;
        self.checksum = 0;
        let bytes = self.buffer.split_to(length).freeze();
        let frame = Frame::new(bytes, header).ok_or(FlacError::Malformed)?;
        Ok(Some(frame))
    }

    /// Finds the length of the frame at the start of the buffer. `None` means
    /// that it needs another piece.
    ///
    /// The checksum at the end of a frame makes the checksum of the whole
    /// frame zero. That alone happens by chance in one of 65,536 places, so
    /// the header of the next frame must follow.
    fn find_end(&mut self, header: &FrameHeader) -> Result<Option<usize>, FlacError> {
        if self.searched == 0 {
            self.search_on(header.length);
        }
        loop {
            let rest = self.buffer.get(self.searched..).unwrap_or_default();
            let to_sync = rest.iter().position(|byte| *byte == 0xff);
            self.search_on(to_sync.unwrap_or(rest.len()));
            if self.searched > MAX_FRAME {
                return Err(FlacError::FrameTooLarge);
            }
            let rest = self.buffer.get(self.searched..).unwrap_or_default();
            if rest.len() < MAX_HEADER && !self.ended {
                return Ok(None);
            }
            if rest.is_empty() {
                return self.find_last_end(header).map(Some);
            }
            if self.checksum == 0
                && FrameHeader::read(rest, header.format).is_some_and(|next| header.precedes(&next))
            {
                return Ok(Some(self.searched));
            }
            self.search_on(1);
        }
    }

    /// Adds the next bytes to the checksum.
    fn search_on(&mut self, length: usize) {
        let end = self.searched + length;
        if let Some(bytes) = self.buffer.get(self.searched..end) {
            self.checksum = crc16(self.checksum, bytes);
            self.searched = end;
        }
    }

    /// Finds the end of the last frame. Three things can follow it that are
    /// not a frame: a tag, zeros, or a header that is cut off. Other data can
    /// follow too, if the file says that this frame has its last sample.
    fn find_last_end(&mut self, header: &FrameHeader) -> Result<usize, FlacError> {
        let length = self.buffer.len();
        let has_last_sample = self.info.is_some_and(|info| header.ends_file(info));
        let mut before_other_data = None;
        let zeros = self.buffer.iter().rev().take_while(|b| **b == 0).count();
        let mut checksum = 0;
        for (position, byte) in self.buffer.iter().enumerate() {
            if checksum == 0 && position > 0 {
                let rest = self.buffer.get(position..).unwrap_or_default();
                // Zeros do not change a checksum of zero. One or two can be
                // the checksum itself.
                let is_padding = rest.len() > 2 && rest.len() <= zeros;
                if is_padding || is_tag(rest) {
                    self.buffer.truncate(position);
                    return Ok(position);
                }
                if is_cut_off_header(rest) && !has_last_sample {
                    return Ok(position);
                }
                // The checksum can also be right by chance inside the frame,
                // which is longer than the data after it. So take the last one.
                if has_last_sample && rest.len() <= MAX_OTHER_DATA {
                    before_other_data = Some(position);
                }
            }
            checksum = crc16(checksum, &[*byte]);
        }
        if checksum == 0 {
            return Ok(length);
        }
        let end = before_other_data.ok_or(FlacError::Truncated)?;
        self.buffer.truncate(end);
        Ok(end)
    }
}

/// Finds the first whole frame in a piece from the middle of a file. Gives
/// where it begins, and the number of its first sample.
///
/// Audio data can look like a header. So the whole frame must be right, and
/// the header of the next one must follow.
pub(crate) fn find_frame(bytes: &[u8], info: StreamInfo) -> Option<(usize, u64)> {
    let headers = bytes.iter().enumerate().filter_map(|(at, byte)| {
        let rest = bytes.get(at..).filter(|_| *byte == 0xff)?;
        let header = FrameHeader::read(rest, info.format)?;
        let sample = header.first_sample(info)?;
        Some((at, sample))
    });
    headers.take(MAX_CANDIDATES).find(|(at, _)| {
        let mut reader = FrameReader::from_first_frame(info);
        reader.push(bytes.get(*at..).unwrap_or_default());
        matches!(reader.next_frame(), Ok(Some(_)))
    })
}

fn is_cut_off_header(bytes: &[u8]) -> bool {
    bytes.len() < MAX_HEADER && matches!(bytes, [0xff] | [0xff, 0xf8 | 0xf9, ..])
}

fn is_tag(bytes: &[u8]) -> bool {
    [b"TAG".as_slice(), b"APETAGEX", b"ID3"]
        .iter()
        .any(|tag| bytes.starts_with(tag))
}

fn read_stream_info(block: &[u8]) -> Option<StreamInfo> {
    let (smallest, rest) = block.split_first_chunk()?;
    let (largest, _) = rest.split_first_chunk()?;
    let block_size = u32::from(u16::from_be_bytes(*smallest));
    let is_fixed = smallest == largest && block_size > 0;
    // 20 bits of sample rate, 3 of channels and 5 of sample size.
    let (_, rest) = block.split_at_checked(10)?;
    // Then 36 bits for the number of samples. Zero means "not known".
    let samples = u64::from_be_bytes(*rest.first_chunk()?) & 0xf_ffff_ffff;
    let bits = u32::from_be_bytes(*rest.first_chunk()?);
    let format = StreamFormat {
        sample_rate: bits >> 12,
        channels: (bits >> 9 & 0b111) as u8 + 1,
        bits_per_sample: (bits >> 4 & 0b1_1111) as u8 + 1,
    };
    (format.sample_rate > 0 && format.bits_per_sample >= 4).then_some(StreamInfo {
        format,
        block_size: is_fixed.then_some(block_size),
        samples: (samples > 0).then_some(samples),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameHeader {
    /// In bytes, with the checksum.
    length: usize,
    /// The number of the frame, or of its first sample if the blocks of the
    /// file have different sizes.
    number: u64,
    /// Where that number ends.
    number_end: usize,
    has_variable_blocks: bool,
    samples: u32,
    format: StreamFormat,
}

impl FrameHeader {
    /// Reads the header at the start of `bytes`. A header can leave out parts
    /// of the format, and `file` then has them.
    fn read(bytes: &[u8], file: StreamFormat) -> Option<Self> {
        let (&[0xff, sync, sizes, layout], rest) = bytes.split_first_chunk()? else {
            return None;
        };
        if sync & 0xfe != 0xf8 || layout & 1 != 0 {
            return None;
        }
        let (number, number_length) = read_number(rest)?;
        let mut rest = rest.get(number_length..)?;

        let samples = match sizes >> 4 {
            0 => return None,
            1 => 192,
            code @ 2..=5 => 576 << (code - 2),
            6 => u32::from(take::<1>(&mut rest)?[0]) + 1,
            // A block has at most 65,535 samples.
            7 => u32::from(u16::from_be_bytes(take(&mut rest)?).checked_add(1)?),
            code => 256 << (code - 8),
        };
        let sample_rate = match sizes & 0x0f {
            0 => file.sample_rate,
            1 => 88_200,
            2 => 176_400,
            3 => 192_000,
            4 => 8_000,
            5 => 16_000,
            6 => 22_050,
            7 => 24_000,
            8 => 32_000,
            9 => 44_100,
            10 => 48_000,
            11 => 96_000,
            12 => u32::from(take::<1>(&mut rest)?[0]) * 1000,
            13 => u32::from(u16::from_be_bytes(take(&mut rest)?)),
            14 => u32::from(u16::from_be_bytes(take(&mut rest)?)) * 10,
            _ => return None,
        };
        let channels = match layout >> 4 {
            code @ 0..=7 => code + 1,
            // Two channels, stored as one and a difference.
            8..=10 => 2,
            _ => return None,
        };
        let bits_per_sample = match layout >> 1 & 0b111 {
            0 => file.bits_per_sample,
            1 => 8,
            2 => 12,
            4 => 16,
            5 => 20,
            6 => 24,
            7 => 32,
            _ => return None,
        };

        let without_checksum = bytes.len() - rest.len();
        let [checksum] = take(&mut rest)?;
        if crc8(bytes.get(..without_checksum)?) != checksum {
            return None;
        }
        Some(Self {
            length: without_checksum + 1,
            number,
            number_end: 4 + number_length,
            has_variable_blocks: sync & 1 != 0,
            samples,
            format: StreamFormat {
                sample_rate,
                channels,
                bits_per_sample,
            },
        })
    }

    fn first_sample(&self, file: StreamInfo) -> Option<u64> {
        if self.has_variable_blocks {
            Some(self.number)
        } else {
            self.number.checked_mul(u64::from(file.block_size?))
        }
    }

    /// Whether this frame has the last sample of the file.
    fn ends_file(&self, file: StreamInfo) -> bool {
        let end = self
            .first_sample(file)
            .and_then(|first| first.checked_add(u64::from(self.samples)));
        end.is_some() && end == file.samples
    }

    /// Whether `next` can be the frame after this one. Audio data can look like
    /// a header by chance, but it rarely looks like one of the same file.
    ///
    /// A frame with another format and the right number is real. The file is
    /// then wrong, and the reader reports it.
    fn precedes(&self, next: &Self) -> bool {
        let step = if self.has_variable_blocks {
            u64::from(self.samples)
        } else {
            1
        };
        next.has_variable_blocks == self.has_variable_blocks
            && (next.format == self.format || next.number == self.number + step)
    }
}

/// Reads the number of a frame or a sample, and how many bytes it has. It has
/// a form like UTF-8 with up to 7 bytes. The first byte says how many.
pub(crate) fn read_number(bytes: &[u8]) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let (length, start) = match first.leading_ones() {
        0 => (1, first),
        ones @ 2..=7 => (ones as usize, first & 0x7f >> ones),
        _ => return None,
    };
    let mut number = u64::from(start);
    for byte in bytes.get(1..length)? {
        if byte & 0xc0 != 0x80 {
            return None;
        }
        number = number << 6 | u64::from(byte & 0x3f);
    }
    Some((number, length))
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
    let (taken, rest) = bytes.split_first_chunk()?;
    *bytes = rest;
    Some(*taken)
}

const CRC8: [u8; 256] = {
    let wide = crc_table(0x07 << 8);
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        #[expect(
            clippy::indexing_slicing,
            reason = "a bad index in a const does not compile"
        )]
        {
            table[index] = (wide[index] >> 8) as u8;
        }
        index += 1;
    }
    table
};
const CRC16: [u16; 256] = crc_table(0x8005);

/// The checksum of each single byte, most significant bit first. A polynomial
/// of 8 bits goes in the upper half.
const fn crc_table(polynomial: u16) -> [u16; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = (index as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            let carry = value & 0x8000 != 0;
            value <<= 1;
            if carry {
                value ^= polynomial;
            }
            bit += 1;
        }
        #[expect(
            clippy::indexing_slicing,
            reason = "a bad index in a const does not compile"
        )]
        {
            table[index] = value;
        }
        index += 1;
    }
    table
}

pub(crate) fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |checksum, byte| {
        let index = usize::from(checksum ^ byte);
        CRC8.get(index).copied().unwrap_or_default()
    })
}

pub(crate) fn crc16(checksum: u16, bytes: &[u8]) -> u16 {
    bytes.iter().fold(checksum, |checksum, byte| {
        let [high, low] = checksum.to_be_bytes();
        let value = CRC16.get(usize::from(high ^ byte)).copied();
        value.unwrap_or_default() ^ u16::from(low) << 8
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_flac::{
        CD, file, file_with, frame, frame_of, frame_with, metadata, stream_info,
    };

    /// Reads a file in pieces of one size.
    fn read(bytes: &[u8], piece: usize) -> (Vec<Vec<u8>>, Result<(), FlacError>) {
        let mut reader = FrameReader::new();
        let mut frames = Vec::new();
        let mut pieces = bytes.chunks(piece);
        loop {
            match pieces.next() {
                Some(piece) => reader.push(piece),
                None => reader.end(),
            }
            loop {
                match reader.next_frame() {
                    Ok(Some(frame)) => frames.push(frame.bytes().to_vec()),
                    Ok(None) => break,
                    Err(error) => {
                        assert_eq!(reader.next_frame(), Ok(None));
                        return (frames, Err(error));
                    }
                }
            }
            if reader.ended {
                return (frames, Ok(()));
            }
        }
    }

    fn read_whole(bytes: &[u8]) -> (Vec<Vec<u8>>, Result<(), FlacError>) {
        read(bytes, usize::MAX)
    }

    fn three_frames() -> Vec<Vec<u8>> {
        vec![frame(0, &[7; 64]), frame(1, &[0xff; 64]), frame(2, &[9; 8])]
    }

    #[test]
    fn the_checksums_are_those_of_flac() {
        // The check values of CRC-8/SMBUS and CRC-16/UMTS.
        assert_eq!(crc8(b"123456789"), 0xf4);
        assert_eq!(crc16(0, b"123456789"), 0xfee8);
    }

    #[test]
    fn a_file_in_pieces_of_any_size_gives_the_same_frames() {
        let bytes = file(&three_frames());
        for piece in 1..=bytes.len() {
            assert_eq!(read(&bytes, piece), (three_frames(), Ok(())), "{piece}");
        }
    }

    #[test]
    fn the_format_and_the_samples_are_read() {
        let mut reader = FrameReader::new();
        assert_eq!(reader.format(), None);
        reader.push(&file(&three_frames()));
        let frame = reader.next_frame().unwrap().unwrap();
        assert_eq!(frame.samples(), 16);
        assert_eq!(reader.format(), Some(CD));

        let hi_res = StreamFormat {
            sample_rate: 192_000,
            channels: 8,
            bits_per_sample: 24,
        };
        let info = read_stream_info(&stream_info(hi_res)).unwrap();
        assert_eq!(info.format, hi_res);
        assert_eq!((info.block_size, info.samples), (None, None));
        // The sizes of the smallest and the largest block, and the samples.
        for (sizes, block_size) in [([16, 0, 16, 0], Some(4096)), ([16, 0, 32, 0], None)] {
            let mut block = stream_info(CD);
            block[..4].copy_from_slice(&sizes);
            block[13] |= 0xf;
            block[17] = 1;
            let info = read_stream_info(&block).unwrap();
            assert_eq!((info.format, info.block_size), (CD, block_size));
            assert_eq!(info.samples, Some(0xf_0000_0001));
        }
    }

    #[test]
    fn the_duration_is_exact_and_does_not_overflow() {
        assert_eq!(CD.duration(1_470_000), Duration::from_nanos(33_333_333_333));
        assert_eq!(CD.duration(44_100 * 3600), Duration::from_secs(3600));
        assert!(CD.duration(u64::MAX) > Duration::from_secs(1 << 40));
    }

    #[test]
    fn each_way_to_write_a_header_is_known() {
        let header = |bytes: &[u8]| {
            let mut bytes = bytes.to_vec();
            bytes.push(crc8(&bytes));
            FrameHeader::read(&bytes, CD).map(|h| {
                assert_eq!(h.length, bytes.len());
                (
                    h.samples,
                    h.format.sample_rate,
                    h.format.channels,
                    h.format.bits_per_sample,
                )
            })
        };
        // The form that most files have: 4096 samples, 44.1 kHz.
        assert_eq!(
            header(&[0xff, 0xf8, 0xc9, 0x18, 0]),
            Some((4096, 44_100, 2, 16))
        );
        // Stereo as a difference, 24-bit/192 kHz.
        assert_eq!(
            header(&[0xff, 0xf8, 0xc3, 0xac, 0]),
            Some((4096, 192_000, 2, 24))
        );
        // Nothing but what the file says.
        assert_eq!(
            header(&[0xff, 0xf8, 0x10, 0x10, 0]),
            Some((192, 44_100, 2, 16))
        );
        // Block size and sample rate after the number.
        assert_eq!(
            header(&[0xff, 0xf9, 0x6c, 0x08, 0, 99, 96]),
            Some((100, 96_000, 1, 16))
        );
        assert_eq!(
            header(&[0xff, 0xf9, 0x7d, 0x08, 0, 0xff, 0xfe, 0xac, 0x44]),
            Some((65_535, 44_100, 1, 16))
        );
        assert_eq!(
            header(&[0xff, 0xf9, 0x5e, 0x08, 0, 0x11, 0x3a]),
            Some((4608, 44_100, 1, 16))
        );
        // The longest number.
        let long = [
            0xff, 0xf9, 0xc9, 0x18, 0xfe, 0xbf, 0xbf, 0xbf, 0xbf, 0xbf, 0xbf,
        ];
        assert!(header(&long).is_some());

        // One sample more than a file can have in a block.
        assert_eq!(header(&[0xff, 0xf9, 0x79, 0x08, 0, 0xff, 0xff]), None);
        for bad in [
            [0xff, 0xfa, 0xc9, 0x18, 0],    // a reserved bit
            [0xff, 0xf8, 0xc9, 0x19, 0],    // another one
            [0xff, 0xf8, 0x09, 0x18, 0],    // no block size
            [0xff, 0xf8, 0xcf, 0x18, 0],    // no sample rate
            [0xff, 0xf8, 0xc9, 0xb8, 0],    // no such layout
            [0xff, 0xf8, 0xc9, 0x16, 0],    // no such sample size
            [0xff, 0xf8, 0xc9, 0x18, 0x80], // a number cannot begin like this
            [0xff, 0xf8, 0xc9, 0x18, 0xc2], // a number that is cut off
        ] {
            assert_eq!(header(&bad), None, "{bad:x?}");
        }
    }

    #[test]
    fn audio_that_looks_like_a_header_does_not_end_a_frame() {
        let header = &frame(1, &[0; 8])[..8];
        assert!(FrameHeader::read(header, CD).is_some());
        let frames = vec![frame(0, &header.repeat(8)), frame(1, &header.repeat(4))];
        assert_eq!(read_whole(&file(&frames)), (frames, Ok(())));
    }

    #[test]
    fn a_checksum_that_is_right_by_chance_does_not_end_a_frame() {
        let mut bad_header = frame(1, &[0; 8])[..8].to_vec();
        bad_header[7] ^= 1;
        // Correct headers, but not of this file.
        let other_format = frame_with(0xf8, 10, 0x18, &[2], &[0; 8])[..8].to_vec();
        let other_form = frame_with(0xf9, 9, 0x18, &[1], &[0; 8])[..8].to_vec();
        for follows in [vec![0xff; 8], bad_header, other_format, other_form] {
            // The audio has the checksum of all that comes before it.
            let start = &frame(0, &[0; 32])[..9];
            let mut audio = crc16(0, start).to_be_bytes().to_vec();
            audio.extend(follows);
            audio.resize(32, 5);
            let frames = vec![frame(0, &audio), frame(1, &[9; 8])];
            assert_eq!(read_whole(&file(&frames)), (frames, Ok(())));
        }
    }

    #[test]
    fn a_frame_without_audio_is_refused() {
        // The header, and then the checksum of the header at once.
        let mut empty = frame(0, &[0; 8])[..8].to_vec();
        empty.extend(crc16(0, &empty).to_be_bytes());
        let bytes = file(&[empty, frame(1, &[9; 8])]);
        assert_eq!(read_whole(&bytes), (Vec::new(), Err(FlacError::Malformed)));
    }

    #[test]
    fn a_tag_after_the_last_frame_is_dropped() {
        for tag in ["TAG and 125 bytes", "APETAGEX and more", "ID3"] {
            let mut bytes = file(&three_frames());
            bytes.extend(tag.as_bytes());
            for piece in [1, 10, bytes.len()] {
                assert_eq!(read(&bytes, piece), (three_frames(), Ok(())), "{tag}");
            }
        }
    }

    #[test]
    fn zeros_after_the_last_frame_are_dropped() {
        for count in [3, 100, 5000] {
            let mut bytes = file(&three_frames());
            bytes.extend(vec![0; count]);
            for piece in [1, 10, bytes.len()] {
                assert_eq!(read(&bytes, piece), (three_frames(), Ok(())), "{count}");
            }
        }
    }

    /// Three frames of a file that says it has this many.
    fn file_of_frames(number: u64) -> (Vec<Vec<u8>>, Vec<u8>) {
        let frames: Vec<_> = (0..3).map(|n| frame_of(0xf8, n, &[7; 100])).collect();
        let bytes = file_with(8192, 8192 * number, &frames);
        (frames, bytes)
    }

    #[test]
    fn other_data_after_the_last_frame_is_dropped() {
        // A real file had 32 bytes that mean nothing.
        let noise = b"\x16\x3d\x83\x3e\x19\xd8\xe3\x1c".repeat(4);
        for data in [&noise[..], &[1], &[0xff; 40], &[5; MAX_OTHER_DATA]] {
            let (frames, mut bytes) = file_of_frames(3);
            bytes.extend(data);
            for piece in [1, 10, bytes.len()] {
                assert_eq!(read(&bytes, piece), (frames.clone(), Ok(())), "{data:?}");
            }
        }
    }

    #[test]
    fn other_data_is_an_error_if_more_frames_must_follow() {
        for (number, length) in [(4, 32), (0, 32), (3, MAX_OTHER_DATA + 1)] {
            let (frames, mut bytes) = file_of_frames(number);
            bytes.extend(vec![5; length]);
            let expected = (frames[..2].to_vec(), Err(FlacError::Truncated));
            assert_eq!(read_whole(&bytes), expected, "{number} {length}");
        }
    }

    #[test]
    fn a_last_frame_that_is_cut_off_is_an_error_if_the_length_is_known() {
        let (frames, bytes) = file_of_frames(3);
        for missing in 1..frames[2].len() {
            let (read, result) = read_whole(&bytes[..bytes.len() - missing]);
            assert_eq!(read, frames[..2], "{missing}");
            assert_eq!(result, Err(FlacError::Truncated), "{missing}");
        }
    }

    #[test]
    fn a_checksum_that_ends_with_zero_is_kept() {
        let last = (0..=u16::MAX)
            .map(|value| frame(1, &[value.to_be_bytes(), [1, 2], [3, 4], [5, 6]].concat()))
            .find(|frame| frame.ends_with(&[0]))
            .unwrap();
        let frames = vec![frame(0, &[7; 64]), last];
        assert_eq!(read_whole(&file(&frames)), (frames, Ok(())));
    }

    #[test]
    fn a_file_that_is_cut_off_gives_its_whole_frames() {
        let whole = file(&three_frames());
        let last = three_frames()[2].len();
        for missing in 1..last {
            let (frames, result) = read_whole(&whole[..whole.len() - missing]);
            assert_eq!(frames, three_frames()[..2], "{missing}");
            assert_eq!(result, Err(FlacError::Truncated), "{missing}");
        }
        for length in 1..whole.len() - three_frames().concat().len() {
            let result = read_whole(&whole[..length]);
            assert_eq!(result, (Vec::new(), Err(FlacError::Truncated)), "{length}");
        }
    }

    #[test]
    fn a_damaged_frame_never_comes_out() {
        let whole = file(&three_frames());
        let start = whole.len() - three_frames().concat().len();
        for position in start..whole.len() {
            let mut damaged = whole.clone();
            damaged[position] ^= 0x10;
            let (frames, result) = read_whole(&damaged);
            assert!(result.is_err(), "{position}");
            assert!(frames.len() < 3, "{position}");
            assert!(frames.iter().all(|f| three_frames().contains(f)));
        }
    }

    #[test]
    fn a_frame_with_another_format_is_refused() {
        // The number of the second frame, if the blocks have one size or not.
        for (sync, second) in [(0xf8, 1), (0xf9, 16)] {
            for (sizes, layout) in [(10, 0x18), (9, 0x08), (9, 0x1c)] {
                let first = frame_with(sync, 9, 0x18, &[0], &[7; 64]);
                let other = frame_with(sync, sizes, layout, &[second], &[0; 16]);
                let bytes = file(&[first.clone(), other]);
                let expected = (vec![first], Err(FlacError::FormatChanged));
                assert_eq!(read_whole(&bytes), expected);
            }
        }
    }

    #[test]
    fn other_files_are_refused() {
        for bytes in [&b""[..], b"ID3 and an MP3", b"RIFF", b"fLa!", b"OggS"] {
            assert_eq!(read_whole(bytes), (Vec::new(), Err(FlacError::NotFlac)));
        }
        let not_first = [MARKER, &metadata(0x84, b"tags")].concat();
        let too_short = [MARKER, &metadata(0x80, &[0; 33])].concat();
        let no_rate = [MARKER, &metadata(0x80, &[0; 34])].concat();
        let no_frame = [file(&[]), vec![0; 100]].concat();
        for bytes in [not_first, too_short, no_rate, no_frame] {
            assert_eq!(read_whole(&bytes), (Vec::new(), Err(FlacError::Malformed)));
        }
        assert_eq!(read_whole(&file(&[])), (Vec::new(), Ok(())));
    }

    #[test]
    fn metadata_has_a_limit_and_is_not_kept() {
        let mut reader = FrameReader::new();
        reader.push(MARKER);
        reader.push(&metadata(STREAM_INFO, &stream_info(CD)));
        let block = metadata(6, &vec![0; 0xff_ffff]);
        for _ in 0..3 {
            assert_eq!(reader.next_frame(), Ok(None));
            for piece in block.chunks(65_536) {
                reader.push(piece);
                assert_eq!(reader.next_frame(), Ok(None));
                assert!(reader.buffer.len() < MAX_HEADER);
            }
        }
        reader.push(&block[..4]);
        assert_eq!(reader.next_frame(), Err(FlacError::TooMuchMetadata));
    }

    #[test]
    fn empty_metadata_blocks_count_too() {
        let mut reader = FrameReader::new();
        reader.push(MARKER);
        reader.push(&metadata(STREAM_INFO, &stream_info(CD)));
        let blocks = metadata(6, &[]).repeat(16_384);
        let error = (0..=MAX_METADATA / blocks.len()).find_map(|_| {
            reader.push(&blocks);
            reader.next_frame().err()
        });
        assert_eq!(error, Some(FlacError::TooMuchMetadata));
    }

    #[test]
    fn a_frame_without_an_end_is_refused_soon() {
        // The slowest content: each byte could begin a header.
        let started = std::time::Instant::now();
        let mut reader = FrameReader::new();
        reader.push(&file(&[]));
        reader.push(&frame(0, &[0; 8])[..10]);
        let piece = [0xff; 1000];
        let mut pushed = 0;
        let error = loop {
            reader.push(&piece);
            pushed += piece.len();
            if let Err(error) = reader.next_frame() {
                break error;
            }
        };
        assert_eq!(error, FlacError::FrameTooLarge);
        assert!(pushed < MAX_FRAME + 2 * piece.len());
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    const INFO: StreamInfo = StreamInfo {
        format: CD,
        block_size: Some(8192),
        samples: None,
    };

    #[test]
    fn a_whole_frame_is_found_in_the_middle_of_a_file() {
        let frames = [
            frame_of(0xf8, 70, b"first"),
            frame_of(0xf8, 71, b"second"),
            frame_of(0xf8, 72, b"the third one"),
        ];
        let bytes = frames.concat();
        let second = frames[0].len();
        assert_eq!(find_frame(&bytes, INFO), Some((0, 70 * 8192)));
        for from in 1..=second {
            let found = find_frame(&bytes[from..], INFO);
            assert_eq!(found, Some((second - from, 71 * 8192)), "{from}");
        }
        // Nothing shows that the last one is whole.
        assert_eq!(find_frame(&bytes[second + 1..], INFO), None);
        assert_eq!(find_frame(&[], INFO), None);
        assert_eq!(find_frame(&[0xff; 500], INFO), None);
    }

    #[test]
    fn a_frame_with_variable_blocks_has_the_number_of_its_sample() {
        let bytes = [
            frame_of(0xf9, 5000, b"a"),
            frame_of(0xf9, 13192, b"bcdefghi"),
        ]
        .concat();
        for block_size in [None, Some(8192)] {
            let info = StreamInfo { block_size, ..INFO };
            assert_eq!(find_frame(&bytes, info), Some((0, 5000)));
        }
        let bytes = [frame_of(0xf8, 5, b"a"), frame_of(0xf8, 6, b"bcdefghi")].concat();
        let info = StreamInfo {
            block_size: None,
            ..INFO
        };
        assert_eq!(find_frame(&bytes, info), None);
    }

    #[test]
    fn audio_that_looks_like_a_frame_is_passed_over() {
        // Only the header is right.
        let mut fake = frame_of(0xf8, 9, b"fake");
        *fake.last_mut().unwrap() ^= 1;
        let real = [
            frame_of(0xf8, 71, b"one"),
            frame_of(0xf8, 72, b"the next one"),
        ]
        .concat();
        for (fakes, is_found) in [(0, true), (1, true), (7, true), (8, false), (500, false)] {
            let before = fake.repeat(fakes);
            let bytes = [before.as_slice(), &real].concat();
            let expected = is_found.then_some((before.len(), 71 * 8192));
            assert_eq!(find_frame(&bytes, INFO), expected, "{fakes}");
        }
        // It is of another file.
        let other = StreamInfo {
            format: StreamFormat {
                bits_per_sample: 24,
                ..CD
            },
            ..INFO
        };
        assert_eq!(find_frame(&real, other), None);
    }

    #[test]
    fn the_samples_of_a_time_are_exact() {
        for (nanos, samples) in [(0, 0), (1_000_000_000, 44_100), (2_500_000_000, 110_250)] {
            assert_eq!(CD.samples(Duration::from_nanos(nanos)), samples);
        }
        assert_eq!(CD.samples(Duration::MAX), u64::MAX);
    }
}
