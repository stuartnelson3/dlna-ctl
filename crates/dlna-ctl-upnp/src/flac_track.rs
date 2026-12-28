//! The frames of one FLAC file on the media server, from a given time.
//!
//! A FLAC file does not have the same number of bytes for each second, so a
//! time has no known place in it. But each frame has a number. So this guesses
//! a place, reads the number there, and guesses again. If that does not work,
//! it reads the file from its start.

use std::time::Duration;

use bytes::BytesMut;
use tokio::time::timeout;

use crate::address::HttpUrl;
use crate::flac::{FlacError, Frame, FrameReader, StreamInfo, find_frame};
use crate::track_reader::{TrackError, TrackReader};

/// Up to here, it is as fast to read the file from its start.
const SEARCH_FROM: Duration = Duration::from_secs(10);
/// How far before the target to aim. The frames up to the target are read and
/// dropped, which takes less time than another guess.
const AIM_BEFORE: Duration = Duration::from_secs(2);
const MAX_GUESSES: u32 = 10;
/// How many of them go by the size of the file. If a loud part follows a quiet
/// one, that gets close only slowly. The others take the middle.
const GUESSES_BY_SIZE: u32 = 3;
/// How much to read at a guess. It must hold a whole frame and the next header.
const LOOK: usize = 256 * 1024;
/// After this, read the file from its start.
const SEARCH_LIMIT: Duration = Duration::from_secs(3);

/// One FLAC file, frame by frame.
#[derive(Debug)]
pub struct FlacTrack {
    file: TrackReader,
    frames: FrameReader,
    /// Whether `frames` has the whole file.
    is_read: bool,
    position: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlacTrackError {
    File(TrackError),
    Flac(FlacError),
}

impl FlacTrackError {
    /// See [`TrackError::is_outage`].
    pub fn is_outage(&self) -> bool {
        matches!(self, Self::File(error) if error.is_outage())
    }
}

impl From<TrackError> for FlacTrackError {
    fn from(error: TrackError) -> Self {
        Self::File(error)
    }
}

impl From<FlacError> for FlacTrackError {
    fn from(error: FlacError) -> Self {
        Self::Flac(error)
    }
}

/// A frame that begins at this byte of the file, with this sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    byte: u64,
    sample: u64,
}

impl FlacTrack {
    /// Opens the file. The first frame is the first one that begins at `start`
    /// or later.
    pub async fn open(url: HttpUrl, start: Duration) -> Result<Self, FlacTrackError> {
        let mut track = Self {
            file: TrackReader::new(url.clone()),
            frames: FrameReader::new(),
            is_read: false,
            position: 0,
        };
        let Some(info) = track.read_info().await? else {
            return Ok(track);
        };
        if start > SEARCH_FROM
            && let Some(length) = track.file.length()
        {
            let search = search(&url, info, length, start);
            if let Ok(Some(place)) = timeout(SEARCH_LIMIT, search).await {
                track = Self {
                    file: TrackReader::from_byte(url, place.byte, length),
                    frames: FrameReader::from_first_frame(info),
                    is_read: false,
                    position: place.sample,
                };
            }
        }
        while info.format.duration(track.position) < start {
            if track.next_frame().await?.is_none() {
                break;
            }
        }
        Ok(track)
    }

    /// The number of the first sample of the next frame.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// The next frame, or `None` at the end of the file.
    pub async fn next_frame(&mut self) -> Result<Option<Frame>, FlacTrackError> {
        loop {
            if let Some(frame) = self.frames.next_frame()? {
                self.position += u64::from(frame.samples());
                return Ok(Some(frame));
            }
            if self.is_read {
                return Ok(None);
            }
            self.read_piece().await?;
        }
    }

    async fn read_info(&mut self) -> Result<Option<StreamInfo>, FlacTrackError> {
        while self.frames.info().is_none() && !self.is_read {
            self.read_piece().await?;
            self.frames.read_metadata()?;
        }
        Ok(self.frames.info())
    }

    async fn read_piece(&mut self) -> Result<(), TrackError> {
        if let Some(piece) = self.file.next_piece().await? {
            self.frames.push(&piece);
        } else {
            self.frames.end();
            self.is_read = true;
        }
        Ok(())
    }
}

/// Finds a frame a little before `start`. If the guesses run out, it can be
/// further before it. `None` means that only the start of the file is known.
async fn search(url: &HttpUrl, info: StreamInfo, length: u64, start: Duration) -> Option<Place> {
    let target = info.format.samples(start);
    let before = info.format.samples(AIM_BEFORE);
    let aim = target.saturating_sub(before);
    let mut low = Place { byte: 0, sample: 0 };
    let mut high = Place {
        byte: length,
        sample: info.samples?,
    };
    for count in 0..MAX_GUESSES {
        let Some(by_size) = guess(low, high, aim) else {
            break;
        };
        let byte = if count < GUESSES_BY_SIZE {
            by_size
        } else {
            low.byte + (high.byte - low.byte) / 2
        };
        let Some(found) = look(url, info, length, byte).await else {
            break;
        };
        if found.sample > target {
            // No frame begins between the guess and this one.
            high = Place { byte, ..found };
        } else {
            low = found;
            if target - found.sample <= 2 * before {
                break;
            }
        }
    }
    (low.byte > 0).then_some(low)
}

/// Where `aim` is, if each second between the two places has as many bytes as
/// the others.
fn guess(low: Place, high: Place, aim: u64) -> Option<u64> {
    let samples = high.sample.checked_sub(low.sample)?;
    let bytes = high.byte.checked_sub(low.byte)?;
    let wanted = aim.checked_sub(low.sample)?;
    if wanted >= samples {
        return None;
    }
    let step = u128::from(bytes) * u128::from(wanted) / u128::from(samples);
    let step = u64::try_from(step).ok()?;
    (step > 0).then(|| low.byte + step)
}

/// Finds the first frame after this byte.
async fn look(url: &HttpUrl, info: StreamInfo, length: u64, byte: u64) -> Option<Place> {
    let mut file = TrackReader::from_byte(url.clone(), byte, length);
    let mut bytes = BytesMut::new();
    while bytes.len() < LOOK {
        let Some(piece) = file.next_piece().await.ok()? else {
            break;
        };
        bytes.extend_from_slice(&piece);
    }
    let (offset, sample) = find_frame(&bytes, info)?;
    Some(Place {
        byte: byte + offset as u64,
        sample,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::address::AddressPolicy;
    use crate::test_flac::{CD, file_with, frame_of};
    use bytes::Bytes;
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const BLOCK: u64 = 8192;
    const FRAMES: u64 = 160;

    /// About 30 seconds. The second half has much more data than the first.
    fn track(sync: u8, total: u64) -> Vec<u8> {
        track_with(
            sync,
            total,
            |number| if number < FRAMES / 2 { 200 } else { 9000 },
        )
    }

    /// A track with this many bytes in each frame.
    fn track_with(sync: u8, total: u64, size: impl Fn(u64) -> u32) -> Vec<u8> {
        let mut noise = 1_u32;
        let frames: Vec<_> = (0..FRAMES)
            .map(|number| {
                let length = size(number);
                let audio: Vec<u8> = (0..length)
                    .map(|_| {
                        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        (noise >> 24) as u8
                    })
                    .collect();
                let number = if sync == 0xf9 { number * BLOCK } else { number };
                frame_of(sync, number, &audio)
            })
            .collect();
        file_with(BLOCK as u16, total, &frames)
    }

    /// A media server with one file.
    async fn serve(file: Vec<u8>, has_ranges: bool) -> HttpUrl {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/track");
        let url = HttpUrl::parse(&url, AddressPolicy::PrivateLanAndLoopback).unwrap();
        let file = Arc::new(file);
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let file = Arc::clone(&file);
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        request.push(stream.read_u8().await.unwrap());
                    }
                    let request = String::from_utf8(request).unwrap();
                    let range = request.split_once("bytes=").filter(|_| has_ranges);
                    let start = range.map_or(0, |(_, rest)| {
                        rest.split_once('-').unwrap().0.parse::<usize>().unwrap()
                    });
                    let (end, length) = (file.len() - 1, file.len() - start);
                    let head = if start > 0 {
                        format!("206 X\r\nContent-Range: bytes {start}-{end}/{}", file.len())
                    } else {
                        "200 OK".to_string()
                    };
                    let head = format!("HTTP/1.1 {head}\r\nContent-Length: {length}\r\n\r\n");
                    let _ = stream.write_all(head.as_bytes()).await;
                    // The client may close first.
                    let _ = stream.write_all(&file[start..]).await;
                });
            }
        });
        url
    }

    /// The position of each frame, and the frame.
    async fn read(url: &HttpUrl, start: Duration) -> Vec<(u64, Bytes)> {
        let mut track = FlacTrack::open(url.clone(), start).await.unwrap();
        let mut frames = Vec::new();
        loop {
            let position = track.position();
            let Some(frame) = track.next_frame().await.unwrap() else {
                return frames;
            };
            frames.push((position, frame.bytes().clone()));
        }
    }

    const TOTAL: u64 = BLOCK * FRAMES;

    #[tokio::test]
    async fn a_start_in_the_middle_gives_the_same_frames() {
        for (sync, total, has_ranges) in [
            (0xf8, TOTAL, true),
            (0xf9, TOTAL, true),
            // Without one of these, the file is read from its start.
            (0xf8, TOTAL, false),
            (0xf8, 0, true),
            // The file says something wrong about its length.
            (0xf8, TOTAL * 3, true),
            (0xf8, TOTAL / 2, true),
        ] {
            let url = serve(track(sync, total), has_ranges).await;
            let all = read(&url, Duration::ZERO).await;
            assert_eq!(all.len(), FRAMES as usize);
            for tenths in [1, 99, 101, 130, 149, 200, 295, 400] {
                let start = Duration::from_millis(tenths * 100);
                let frames = read(&url, start).await;
                let expected: Vec<_> = all
                    .iter()
                    .filter(|(position, _)| CD.duration(*position) >= start)
                    .cloned()
                    .collect();
                assert_eq!(frames, expected, "{sync:x} {total} {has_ranges} {tenths}");
            }
        }
    }

    #[tokio::test]
    async fn the_search_lands_a_little_before_the_target() {
        for file in [
            track(0xf8, TOTAL),
            // Several guesses find the frame after the large one.
            track_with(
                0xf8,
                TOTAL,
                |number| if number == 80 { 200_000 } else { 200 },
            ),
        ] {
            lands_before_each_target(file).await;
        }
    }

    async fn lands_before_each_target(file: Vec<u8>) {
        let length = file.len() as u64;
        let url = serve(file, true).await;
        let mut reader = FlacTrack::open(url.clone(), Duration::ZERO).await.unwrap();
        let info = reader.read_info().await.unwrap().unwrap();
        for seconds in 11..30 {
            let target = Duration::from_secs(seconds);
            let place = search(&url, info, length, target).await.unwrap();
            let time = CD.duration(place.sample);
            assert!(time <= target, "{seconds}: {time:?}");
            assert!(target - time <= 2 * AIM_BEFORE, "{seconds}: {time:?}");
        }
    }

    #[tokio::test]
    async fn a_file_that_is_not_flac_is_refused() {
        for start in [0, 60] {
            let url = serve(b"ID3 this is an MP3 file".to_vec(), true).await;
            let track = FlacTrack::open(url, Duration::from_secs(start)).await;
            assert_eq!(track.unwrap_err(), FlacTrackError::Flac(FlacError::NotFlac));
        }
        let url = serve(b"fLaC".to_vec(), true).await;
        let track = FlacTrack::open(url, Duration::ZERO).await;
        assert_eq!(
            track.unwrap_err(),
            FlacTrackError::Flac(FlacError::Truncated)
        );
    }

    #[test]
    fn a_guess_is_between_the_two_places() {
        let place = |byte, sample| Place { byte, sample };
        let (low, high) = (place(1000, 100), place(3000, 200));
        assert_eq!(guess(low, high, 150), Some(2000));
        assert_eq!(guess(low, high, 101), Some(1020));
        assert_eq!(guess(low, high, 199), Some(2980));
        // There is nothing to guess.
        for (low, high, aim) in [
            (low, high, 100),
            (low, high, 99),
            (low, high, 200),
            (high, low, 150),
            (low, place(1000, 200), 150),
            (low, low, 100),
        ] {
            assert_eq!(guess(low, high, aim), None, "{low:?} {high:?} {aim}");
        }
        let end = place(u64::MAX, u64::MAX);
        let half = u64::MAX / 2;
        assert_eq!(guess(place(0, 0), end, half), Some(half));
    }
}
