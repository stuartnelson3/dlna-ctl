//! All words that the program shows, and how it writes numbers.

use std::io;
use std::time::Duration;

use dlna_ctl_protocol::{
    AskError, Coming, ConnectError, GapReason, Lost, NextTrack, PROTOCOL, SourceFormat, Text,
    Unplayable,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const NOT_CONNECTED: &str = "There is no connection to the player. Trying again...";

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

/// `FLAC 24-bit / 192 kHz, 5204 kbps`, with only the known parts.
///
/// This is the file on the server. The amp can convert it, so never call it
/// the output.
pub fn source(format: &SourceFormat) -> Option<String> {
    let bits = format.bits_per_sample.map(|bits| format!("{bits}-bit"));
    let rate = format
        .sample_frequency_hz
        .map(|hertz| format!("{} kHz", f64::from(hertz) / 1000.0));
    let quality: Vec<String> = bits.into_iter().chain(rate).collect();
    let file_type = format.file_type.as_ref().map(Text::to_string);
    let words: Vec<String> = file_type
        .into_iter()
        .chain((!quality.is_empty()).then(|| quality.join(" / ")))
        .collect();
    let bitrate = format
        .bits_per_second
        .map(|bits| format!("{} kbps", (bits + 500) / 1000));
    let parts: Vec<String> = (!words.is_empty())
        .then(|| words.join(" "))
        .into_iter()
        .chain(bitrate)
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// How the next track follows. Nothing if there is no next track.
pub fn follows(next: NextTrack) -> Option<&'static str> {
    match next {
        NextTrack::Nothing => None,
        NextTrack::NoGap => Some("no gap"),
        NextTrack::Gap(GapReason::OtherFormat) => Some("gap, other format"),
        NextTrack::Gap(GapReason::NotFlac) => Some("gap, not FLAC"),
        NextTrack::Gap(GapReason::ChangedTooLate) => Some("gap, changed too late"),
    }
}

/// Where the music goes on soon.
pub fn coming(place: &Coming) -> String {
    let title = &place.entry.title;
    let position = Duration::from(place.position);
    let shown = time(position);
    match place.seek_from.map(Duration::from) {
        _ if position.is_zero() => format!("Soon: {title}"),
        None => format!("Soon: {title}, {shown}"),
        Some(from) => {
            let sign = if position < from { '-' } else { '+' };
            let distance = time(position.abs_diff(from));
            format!("Soon: {shown} ({sign}{distance})")
        }
    }
}

pub fn unplayable(reason: Unplayable) -> &'static str {
    match reason {
        Unplayable::NoFile => "This item has no file that the amplifier can get.",
        Unplayable::UnsafeAddress => "The address of this file is not safe, so it is not used.",
    }
}

/// The errors for a command have no capital letter and no point at the end,
/// because the name of the program comes before them.
pub fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(char::to_uppercase);
    let end = if text.ends_with(['.', '!', '?']) || text.is_empty() {
        ""
    } else {
        "."
    };
    first
        .into_iter()
        .flatten()
        .chain(letters)
        .collect::<String>()
        + end
}

pub fn no_player(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
            "no dlna-ctl runs. Start one in a terminal first".to_string()
        }
        _ => format!("socket: {error}"),
    }
}

pub fn connect_error(error: &ConnectError) -> String {
    match error {
        ConnectError::NoHello => {
            "the dlna-ctl that runs is too old for this one, or it does not answer. Quit it, and \
             start it again"
                .to_string()
        }
        ConnectError::OtherProtocol { protocol, version } if *protocol < PROTOCOL => format!(
            "the dlna-ctl that runs has the older version {version}, and this one has {VERSION}. \
             Quit it, and start it again"
        ),
        ConnectError::OtherProtocol { version, .. } => format!(
            "this dlna-ctl has the older version {VERSION}, and the one that runs has {version}. \
             Install the new version here too"
        ),
        ConnectError::Refused(reason) => reason.to_string(),
        ConnectError::Io(error) => format!("socket: {error}"),
    }
}

pub fn ask_error(error: &AskError) -> String {
    match error {
        AskError::Failed(failure) => failure.text.to_string(),
        AskError::TooLong => "the command is too long".to_string(),
        AskError::Lost(Lost::Refused(reason)) => reason.to_string(),
        AskError::Lost(Lost::NotValid) => "the player sent a reply that is not valid".to_string(),
        AskError::Lost(Lost::Closed | Lost::Silent | Lost::Io(_)) => {
            "the player ended before it answered".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::flac;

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
        let nothing = SourceFormat::default();
        let cases = [
            (flac(), Some("FLAC 24-bit / 192 kHz, 5204 kbps")),
            (nothing.clone(), None),
            (
                SourceFormat {
                    file_type: Some(Text::new("MP3")),
                    bits_per_second: Some(320_000),
                    sample_frequency_hz: Some(44_100),
                    ..nothing.clone()
                },
                Some("MP3 44.1 kHz, 320 kbps"),
            ),
            (
                SourceFormat {
                    sample_frequency_hz: Some(22_050),
                    ..nothing.clone()
                },
                Some("22.05 kHz"),
            ),
            (
                SourceFormat {
                    bits_per_second: Some(127_600),
                    ..nothing.clone()
                },
                Some("128 kbps"),
            ),
        ];
        for (format, expected) in cases {
            assert_eq!(source(&format).as_deref(), expected);
        }
    }

    #[test]
    fn an_error_of_a_command_becomes_a_sentence() {
        for (text, expected) in [
            ("the queue is empty", "The queue is empty."),
            ("It broke.", "It broke."),
            ("étude", "Étude."),
            ("", ""),
        ] {
            assert_eq!(sentence(text), expected);
        }
    }

    #[test]
    fn the_user_learns_which_program_is_old() {
        let other = |protocol| {
            let version = Text::new("9.9.9");
            connect_error(&ConnectError::OtherProtocol { protocol, version })
        };
        assert!(
            other(PROTOCOL - 1).starts_with("the dlna-ctl that runs has the older version 9.9.9")
        );
        assert!(other(PROTOCOL + 1).starts_with("this dlna-ctl has the older version"));
    }
}
