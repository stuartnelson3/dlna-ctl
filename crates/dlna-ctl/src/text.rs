//! All words that the program shows, and how it writes numbers.

use std::time::Duration;

use dlna_ctl_core::config::ConfigError;
use dlna_ctl_core::library::LibraryError;
use dlna_ctl_core::player::PlayerError;
use dlna_ctl_core::protocol::{
    BrowseError, DescriptionError, FlacError, FlacTrackError, HttpError, NotUsable, OpenError,
    PinnedError, SoapError, SourceFormat, TrackError, Unplayable, UrlError,
};
use dlna_ctl_core::snapshot::{GapReason, NextTrack};
use dlna_ctl_core::stream::Place;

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
    source_format(format).map(|format| format!("source: {format}"))
}

/// The same, without the first word.
pub fn source_format(format: &SourceFormat) -> Option<String> {
    let bits = format.bits_per_sample.map(|bits| format!("{bits}-bit"));
    let rate = format
        .sample_frequency_hz
        .map(|hertz| format!("{} kHz", f64::from(hertz) / 1000.0));
    let quality: Vec<String> = bits.into_iter().chain(rate).collect();
    let file_type = format.file_type.map(|file| file.name().to_string());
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

pub fn player_error(error: &PlayerError) -> String {
    match error {
        PlayerError::Offline => "The amplifier does not answer.".to_string(),
        PlayerError::PortFailed(OpenError::Io(kind)) => {
            format!("The port for the amplifier did not open: {kind}.")
        }
        PlayerError::PortFailed(OpenError::LocalAddress(_)) => {
            "This computer has no address in the network of the amplifier.".to_string()
        }
        PlayerError::NeverOpened => {
            "The amplifier did not get the music. A firewall can be the cause.".to_string()
        }
        PlayerError::DidNotStart => "The amplifier did not start to play.".to_string(),
        PlayerError::Refused(Some(code)) => {
            format!("The amplifier refused the command (UPnP error {code}).")
        }
        PlayerError::Refused(None) => "The amplifier refused the command.".to_string(),
        PlayerError::StopNotConfirmed => "The amplifier did not confirm the stop.".to_string(),
        PlayerError::TrackFailed(entry, error) => {
            format!("{}: {}", entry.track.item.title, track_error(error))
        }
        PlayerError::StoppedEarly => {
            "The amplifier stopped before the end of the track.".to_string()
        }
        PlayerError::LengthUnknown => {
            "The track stopped. Its length is not known, so the queue stops too.".to_string()
        }
        PlayerError::VolumeUnknown => {
            "The amplifier gives no volume, so a change is not safe.".to_string()
        }
        PlayerError::QueueFull => "The queue is full. Some tracks were left out.".to_string(),
        PlayerError::NothingToAdd => "This container has no tracks of its own.".to_string(),
        PlayerError::Library(error) => library_error(error),
        PlayerError::SavedQueueWaits => {
            "The queue from last time waits for the media server.".to_string()
        }
        PlayerError::SavedTracksMissing(1) => {
            "1 track from last time is no longer on the media server.".to_string()
        }
        PlayerError::SavedTracksMissing(count) => {
            format!("{count} tracks from last time are no longer on the media server.")
        }
    }
}

fn track_error(error: &FlacTrackError) -> &'static str {
    match error {
        FlacTrackError::File(TrackError::Status(503)) => "the media server is not ready.",
        FlacTrackError::File(TrackError::Status(_)) => "the media server refused the file.",
        FlacTrackError::File(TrackError::FileChanged) => "the file changed on the media server.",
        FlacTrackError::File(TrackError::CannotContinue | TrackError::Connection(_)) => {
            "the connection to the media server broke."
        }
        FlacTrackError::Flac(FlacError::Truncated) => "the file ends too early.",
        FlacTrackError::Flac(_) => "the file is damaged.",
    }
}

pub fn library_error(error: &LibraryError) -> String {
    match error {
        LibraryError::NotFound(PinnedError::Search(kind)) => format!("The search failed: {kind}."),
        LibraryError::NotFound(PinnedError::NotFound(NotUsable::NoService)) => {
            "This device is not a media server.".to_string()
        }
        LibraryError::NotFound(PinnedError::NotFound(NotUsable::Description(error))) => match error
        {
            DescriptionError::Http(_) => "The media server does not answer.".to_string(),
            DescriptionError::Status(_) | DescriptionError::Xml(_) => {
                "The media server does not describe itself.".to_string()
            }
        },
        LibraryError::Browse(BrowseError::Soap(SoapError::Fault(fault))) => {
            format!("The media server says: {}", fault.description)
        }
        LibraryError::Browse(BrowseError::Soap(SoapError::Http(
            HttpError::Connect(_) | HttpError::Timeout,
        ))) => "The media server does not answer.".to_string(),
        LibraryError::Browse(BrowseError::Soap(SoapError::Http(HttpError::TooLarge))) => {
            "The reply of the media server is too large.".to_string()
        }
        LibraryError::Service(_) | LibraryError::Browse(_) => {
            "The media server sent a reply that is not valid.".to_string()
        }
        LibraryError::Closed => "The player ended.".to_string(),
    }
}

pub fn unplayable(reason: Unplayable) -> &'static str {
    match reason {
        Unplayable::NoHttpResource => "This item has no file that the amplifier can get.",
        Unplayable::Url(_) => "The address of this file is not safe, so it is not used.",
    }
}

pub fn config_error(error: &ConfigError) -> String {
    let location = |section: &str, error: &UrlError| {
        let reason = match error {
            UrlError::AddressNotAllowed(address) => {
                format!("{address} is not a private address")
            }
            UrlError::HostNotIpv4 => "the host must be an IPv4 address".to_string(),
            UrlError::BadPort => "the port is not valid".to_string(),
            _ => "it must be a URL such as http://192.168.1.10:8200/description.xml".to_string(),
        };
        format!("[{section}] location: {reason}")
    };
    match error {
        ConfigError::ServerLocation(error) => location("server", error),
        ConfigError::RendererLocation(error) => location("renderer", error),
        ConfigError::SearchTime => {
            "[discovery] timeout: it must be from 1 to 60 seconds, such as \"3s\"".to_string()
        }
        ConfigError::StreamPort => "[stream] port: it must be 1024 or more".to_string(),
        ConfigError::QueueFile => {
            "[player] queue_file: it must be a full path, such as \"/home/me/queue\"".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dlna_ctl_core::protocol::FileType;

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

    #[test]
    fn a_wrong_address_says_what_is_wrong() {
        use dlna_ctl_core::config::{Config, DeviceConfig};
        use dlna_ctl_core::protocol::AddressPolicy;

        let error = |location: &str| {
            let config = Config {
                renderer: DeviceConfig {
                    location: Some(location.to_string()),
                },
                ..Config::default()
            };
            config_error(&config.check(AddressPolicy::PrivateLan).unwrap_err())
        };
        assert_eq!(
            error("http://8.8.8.8/x"),
            "[renderer] location: 8.8.8.8 is not a private address"
        );
        assert_eq!(
            error("http://amp.local/x"),
            "[renderer] location: the host must be an IPv4 address"
        );
    }
}
