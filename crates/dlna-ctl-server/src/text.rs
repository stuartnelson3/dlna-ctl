//! The texts of all errors, for a person to read.

use dlna_ctl_core::config::ConfigError;
use dlna_ctl_core::library::LibraryError;
use dlna_ctl_core::player::PlayerError;
use dlna_ctl_core::protocol::{
    BrowseError, DescriptionError, Fault, FlacError, FlacTrackError, HttpError, NotUsable,
    OpenError, PinnedError, SoapError, TrackError, UrlError,
};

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

/// After a stop that got no answer.
pub const NOT_STOPPED: &str = "The amplifier did not confirm the stop. It can play on for up to \
     15 seconds, or to the end of a file that is not FLAC.";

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

pub fn search_error(error: &LibraryError) -> String {
    match error {
        // "Invalid action", or "optional action not implemented".
        LibraryError::Browse(BrowseError::Soap(SoapError::Fault(Fault {
            code: Some(401 | 602),
            ..
        }))) => "This media server cannot search.".to_string(),
        error => library_error(error),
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
        ConfigError::ClientSocket => {
            "[client] socket: it must be a full path, such as \"/run/user/1000/amp.sock\""
                .to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dlna_ctl_core::protocol::DisplayText;

    #[test]
    fn a_server_without_a_search_says_so() {
        let fault = |code| {
            let description = DisplayText::new("No");
            let fault = SoapError::Fault(Fault { code, description });
            search_error(&LibraryError::Browse(BrowseError::Soap(fault)))
        };
        assert_eq!(fault(Some(401)), "This media server cannot search.");
        assert_eq!(fault(Some(602)), "This media server cannot search.");
        assert_eq!(fault(Some(708)), "The media server says: No");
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
