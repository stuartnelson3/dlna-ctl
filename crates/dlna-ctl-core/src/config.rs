//! The settings of the user, and the rules for them. A frontend reads them
//! from where it wants, for example from a TOML file.

use std::path::PathBuf;
use std::time::Duration;

use dlna_ctl_upnp::address::{AddressPolicy, HttpUrl, UrlError};
use serde::Deserialize;

use crate::devices::Finder;
use crate::player::VolumeRules;

const DEFAULT_SEARCH: Duration = Duration::from_secs(3);
/// A search takes all of its time, so more than this is a mistake.
const MAX_SEARCH: u64 = 60;
/// Quiet on the SA2, which can start with 40.
const START_VOLUME: u16 = 20;

/// The settings as the user writes them. Each one is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub server: DeviceConfig,
    pub renderer: DeviceConfig,
    pub discovery: DiscoveryConfig,
    pub player: PlayerConfig,
    pub stream: StreamConfig,
    pub client: ClientConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DeviceConfig {
    /// The URL of the description of the device.
    pub location: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DiscoveryConfig {
    /// For example `eth0`. A VPN or a Docker bridge can make it necessary.
    pub interface: Option<String>,
    /// How long to search, for example `3s`.
    pub timeout: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PlayerConfig {
    /// A key press never makes the amp louder than this.
    pub max_volume: Option<u16>,
    /// The volume at the start of the program.
    pub start_volume: Option<u16>,
    /// Whether the next start has the same queue. Without it, yes.
    pub remember_queue: Option<bool>,
    /// Where the queue is kept, if not in the usual place.
    pub queue_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StreamConfig {
    /// The port that the amp connects to. Without it, the system chooses one.
    pub port: Option<u16>,
}

/// For a program that uses a player, and is not one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ClientConfig {
    /// The socket of the player, if it is not the one of this computer.
    pub socket: Option<PathBuf>,
}

/// Settings that follow the rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Missing if the user must still choose.
    pub server: Option<HttpUrl>,
    pub renderer: Option<HttpUrl>,
    pub finder: Finder,
    pub volume: VolumeRules,
    /// For the frontend, which keeps the queue.
    pub remember_queue: bool,
    pub queue_file: Option<PathBuf>,
    pub stream_port: Option<u16>,
    /// For the frontend. With it, no player starts.
    pub client_socket: Option<PathBuf>,
}

/// The first setting that breaks a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    ServerLocation(UrlError),
    RendererLocation(UrlError),
    /// It must be a number of seconds from 1 to 60, such as `3s`.
    SearchTime,
    /// A port below 1024 needs root on many systems.
    StreamPort,
    /// Without a full path, it would depend on the current directory.
    QueueFile,
    /// The same.
    ClientSocket,
}

impl Config {
    /// `policy` is [`AddressPolicy::PrivateLan`], except in a test.
    pub fn check(&self, policy: AddressPolicy) -> Result<Settings, ConfigError> {
        let location = |device: &DeviceConfig| {
            let location = device.location.as_deref();
            location.map(|url| HttpUrl::parse(url, policy)).transpose()
        };
        let duration = match &self.discovery.timeout {
            Some(text) => seconds(text).ok_or(ConfigError::SearchTime)?,
            None => DEFAULT_SEARCH,
        };
        if self.stream.port.is_some_and(|port| port < 1024) {
            return Err(ConfigError::StreamPort);
        }
        let queue_file = self.player.queue_file.as_ref();
        if queue_file.is_some_and(|path| !path.is_absolute()) {
            return Err(ConfigError::QueueFile);
        }
        let client_socket = self.client.socket.as_ref();
        if client_socket.is_some_and(|path| !path.is_absolute()) {
            return Err(ConfigError::ClientSocket);
        }
        Ok(Settings {
            server: location(&self.server).map_err(ConfigError::ServerLocation)?,
            renderer: location(&self.renderer).map_err(ConfigError::RendererLocation)?,
            finder: Finder {
                interface: self.discovery.interface.clone(),
                duration,
                policy,
            },
            volume: VolumeRules {
                start: Some(self.player.start_volume.unwrap_or(START_VOLUME)),
                max: self.player.max_volume,
            },
            queue_file: self.player.queue_file.clone(),
            remember_queue: self.player.remember_queue.unwrap_or(true),
            stream_port: self.stream.port,
            client_socket: client_socket.cloned(),
        })
    }
}

fn seconds(text: &str) -> Option<Duration> {
    let number: u64 = text.strip_suffix('s')?.parse().ok()?;
    (1..=MAX_SEARCH)
        .contains(&number)
        .then(|| Duration::from_secs(number))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(config: &Config) -> Result<Settings, ConfigError> {
        config.check(AddressPolicy::PrivateLan)
    }

    #[test]
    fn no_settings_are_fine() {
        let settings = check(&Config::default()).unwrap();
        assert_eq!((settings.server, settings.renderer), (None, None));
        assert_eq!(settings.finder.duration, seconds("3s").unwrap());
        assert_eq!(
            (settings.volume.start, settings.volume.max),
            (Some(20), None)
        );
    }

    #[test]
    fn a_location_must_be_in_the_local_network() {
        let device = |url: &str| DeviceConfig {
            location: Some(url.to_string()),
        };
        let mut config = Config {
            server: device("http://192.168.1.10:8200/description.xml"),
            renderer: device("http://10.0.0.2:49152/description.xml"),
            ..Config::default()
        };
        let settings = check(&config).unwrap();
        assert_eq!(settings.server.unwrap().port(), 8200);
        config.renderer = device("http://8.8.8.8/x");
        assert!(matches!(
            check(&config),
            Err(ConfigError::RendererLocation(_))
        ));
        config.server = device("amp.local");
        assert!(matches!(
            check(&config),
            Err(ConfigError::ServerLocation(_))
        ));
    }

    #[test]
    fn a_socket_needs_a_full_path() {
        let mut config = Config::default();
        assert_eq!(check(&config).unwrap().client_socket, None);
        for (path, is_valid) in [("/run/amp.sock", true), ("amp.sock", false)] {
            config.client.socket = Some(path.into());
            let socket = check(&config).map(|settings| settings.client_socket);
            let expected = is_valid
                .then(|| Some(path.into()))
                .ok_or(ConfigError::ClientSocket);
            assert_eq!(socket, expected);
        }
    }

    #[test]
    fn a_search_time_is_a_number_of_seconds() {
        assert_eq!(seconds("60s"), Some(Duration::from_secs(60)));
        for text in ["", "s", "3", "0s", "61s", "-1s", "3m", "3 s", "1.5s"] {
            assert_eq!(seconds(text), None, "{text:?}");
        }
        let mut config = Config::default();
        config.discovery.timeout = Some("soon".to_string());
        assert_eq!(check(&config), Err(ConfigError::SearchTime));
    }

    #[test]
    fn a_port_must_not_need_root() {
        let mut config = Config::default();
        config.stream.port = Some(80);
        assert_eq!(check(&config), Err(ConfigError::StreamPort));
        config.stream.port = Some(8202);
        assert_eq!(check(&config).unwrap().stream_port, Some(8202));
    }
}
