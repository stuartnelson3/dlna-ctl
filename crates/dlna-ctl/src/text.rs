//! All words that the program shows, and how it writes numbers.

use std::time::Duration;

use dlna_ctl_core::protocol::{FileType, SourceFormat, Unplayable};
use dlna_ctl_core::snapshot::{GapReason, NextTrack};
use dlna_ctl_core::stream::Place;
pub use dlna_ctl_server::text::{library_error, player_error};

/// `4:05`, or `1:04:05` from an hour on.
pub fn time(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// `source: FLAC 24-bit / 192 kHz, 5204 kbps`, with only the known parts.
///
/// This is the file on the server. The amp can convert it, so never call it
/// the output.
pub fn source(format: &SourceFormat) -> Option<String> {
    self::format(
        format.file_type.map(FileType::name),
        format.bits_per_sample,
        format.sample_frequency_hz,
        format.bits_per_second,
    )
    .map(|format| format!("source: {format}"))
}

/// The same, without the first word.
pub fn format(
    file_type: Option<&str>,
    bits_per_sample: Option<u32>,
    sample_frequency_hz: Option<u32>,
    bits_per_second: Option<u64>,
) -> Option<String> {
    let bits = bits_per_sample.map(|bits| format!("{bits}-bit"));
    let rate = sample_frequency_hz.map(|hertz| format!("{} kHz", f64::from(hertz) / 1000.0));
    let quality: Vec<String> = bits.into_iter().chain(rate).collect();
    let words: Vec<String> = file_type
        .map(ToString::to_string)
        .into_iter()
        .chain((!quality.is_empty()).then(|| quality.join(" / ")))
        .collect();
    let bitrate = bits_per_second.map(|bits| format!("{} kbps", (bits + 500) / 1000));
    let parts: Vec<String> = (!words.is_empty())
        .then(|| words.join(" "))
        .into_iter()
        .chain(bitrate)
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// How the next track follows. Nothing if there is no next track.
pub fn next(next: NextTrack) -> Option<String> {
    follows(next).map(|follows| format!("next: {follows}"))
}

/// The same, without the first word.
pub fn follows(next: NextTrack) -> Option<&'static str> {
    match next {
        NextTrack::Nothing => None,
        NextTrack::NoGap => Some("no gap"),
        NextTrack::Gap(GapReason::OtherFormat) => Some("gap, other format"),
        NextTrack::Gap(GapReason::NotFlac) => Some("gap, not FLAC"),
        NextTrack::Gap(GapReason::ChangedTooLate) => Some("gap, changed too late"),
    }
}

/// Where the music goes on soon. `from` is the start of a seek inside the
/// track that plays until then.
pub fn coming(place: &Place, from: Option<Duration>) -> String {
    let title = &place.entry.track.item.title;
    let position = time(place.position);
    match from {
        _ if place.position.is_zero() => format!("Soon: {title}"),
        None => format!("Soon: {title}, {position}"),
        Some(from) => {
            let sign = if place.position < from { '-' } else { '+' };
            let distance = time(place.position.abs_diff(from));
            format!("Soon: {position} ({sign}{distance})")
        }
    }
}

pub fn unplayable(reason: Unplayable) -> &'static str {
    match reason {
        Unplayable::NoHttpResource => "This item has no file that the amplifier can get.",
        Unplayable::Url(_) => "The address of this file is not safe, so it is not used.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_short() {
        let text = |seconds| time(Duration::from_secs(seconds));
        assert_eq!(text(0), "0:00");
        assert_eq!(text(65), "1:05");
        assert_eq!(text(3599), "59:59");
        assert_eq!(text(3600), "1:00:00");
        assert_eq!(text(3725), "1:02:05");
    }

    #[test]
    fn the_source_shows_only_known_parts() {
        let all = SourceFormat {
            file_type: Some(FileType::Flac),
            bits_per_second: Some(5_204_000),
            sample_frequency_hz: Some(192_000),
            bits_per_sample: Some(24),
        };
        let nothing = SourceFormat::default();
        let cases = [
            (all, Some("source: FLAC 24-bit / 192 kHz, 5204 kbps")),
            (nothing, None),
            (
                SourceFormat {
                    file_type: Some(FileType::Mp3),
                    bits_per_second: Some(320_000),
                    sample_frequency_hz: Some(44_100),
                    ..nothing
                },
                Some("source: MP3 44.1 kHz, 320 kbps"),
            ),
            (
                SourceFormat {
                    sample_frequency_hz: Some(22_050),
                    ..nothing
                },
                Some("source: 22.05 kHz"),
            ),
            (
                SourceFormat {
                    bits_per_second: Some(127_600),
                    ..nothing
                },
                Some("source: 128 kbps"),
            ),
        ];
        for (format, expected) in cases {
            assert_eq!(source(&format).as_deref(), expected);
        }
    }
}
