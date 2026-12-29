//! The config file. It is not the one of the player, because they share no
//! setting.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};

use serde::Deserialize;

const DEFAULT_PORT: u16 = 8203;
/// The most bytes of a name in DNS.
const MAX_NAME: usize = 253;

/// The settings as the user writes them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The address of this computer in the local network.
    pub address: Option<String>,
    pub port: Option<u16>,
    /// What people can type in the browser in place of the address.
    #[serde(default)]
    pub names: Vec<String>,
}

/// Settings that follow the rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub address: Ipv4Addr,
    pub port: u16,
    /// In small letters.
    pub names: Vec<String>,
    pub network: Network,
}

/// Who can connect, and where the program listens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    /// The private addresses of RFC 1918.
    Lan,
    /// For tests. The program has no way to choose this.
    #[cfg(test)]
    LanAndLoopback,
}

impl Network {
    pub fn allows(self, address: Ipv4Addr) -> bool {
        match self {
            Self::Lan => address.is_private(),
            #[cfg(test)]
            Self::LanAndLoopback => address.is_private() || address.is_loopback(),
        }
    }
}

impl Settings {
    pub fn socket_address(&self) -> SocketAddrV4 {
        SocketAddrV4::new(self.address, self.port)
    }
}

impl Config {
    pub fn check(&self, network: Network) -> Result<Settings, String> {
        let address = self.address.as_deref();
        let address =
            address.ok_or("address: it is missing. Write the address of this computer")?;
        // This also refuses 0.0.0.0, which means all addresses.
        let address = address
            .parse()
            .ok()
            .filter(|address| network.allows(*address))
            .ok_or("address: it must be a private one, such as \"192.168.1.10\"")?;
        let port = self.port.unwrap_or(DEFAULT_PORT);
        if port < 1024 {
            return Err("port: it must be 1024 or more".to_string());
        }
        let names = self.names.iter().map(|name| {
            let name = name.to_ascii_lowercase();
            is_name(&name)
                .then_some(name)
                .ok_or("names: write them without a port, such as \"music.local\"")
        });
        Ok(Settings {
            address,
            port,
            names: names.collect::<Result<_, _>>()?,
            network,
        })
    }
}

fn is_name(name: &str) -> bool {
    let is_plain = |byte: u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.');
    (1..=MAX_NAME).contains(&name.len())
        && name.bytes().all(is_plain)
        // An address does not belong here.
        && name.bytes().any(|byte| byte.is_ascii_lowercase())
}

/// Reads the file that the user names, or the usual one.
pub fn load(named: Option<&Path>, network: Network) -> Result<Settings, String> {
    let path = named.map(Path::to_path_buf).or_else(usual_path);
    let path = path.ok_or("there is no home directory. Use --config")?;
    let error = |error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
    let content = std::fs::read_to_string(&path).map_err(|e| error(&e))?;
    let config: Config = toml::from_str(&content).map_err(|e| error(&e))?;
    config.check(network).map_err(|e| error(&e))
}

fn usual_path() -> Option<PathBuf> {
    let directory = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        // The specification says to ignore a relative path.
        .filter(|path| path.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")))?;
    Some(directory.join("dlna-ctl/web.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(content: &str) -> Result<Settings, String> {
        let config: Config = toml::from_str(content).map_err(|error| error.to_string())?;
        config.check(Network::Lan)
    }

    #[test]
    fn a_config_needs_only_an_address() {
        let settings = check("address = \"192.168.1.10\"").unwrap();
        assert_eq!(settings.socket_address().to_string(), "192.168.1.10:8203");
        assert_eq!(settings.names, Vec::<String>::new());
        let all = "address = \"10.0.0.2\"\nport = 9000\nnames = [\"Music.local\", \"nas\"]";
        let settings = check(all).unwrap();
        assert_eq!(settings.port, 9000);
        assert_eq!(settings.names, ["music.local", "nas"]);
    }

    #[test]
    fn it_listens_only_in_a_private_network() {
        for address in [
            "0.0.0.0",
            "127.0.0.1",
            "8.8.8.8",
            "169.254.1.1",
            "100.64.0.1",
            "172.32.0.1",
            "::",
            "fd00::1",
            "music.local",
            "192.168.1.10:8203",
            "",
        ] {
            let error = check(&format!("address = \"{address}\"")).unwrap_err();
            assert!(error.contains("private"), "{address}: {error}");
        }
        assert!(check("").unwrap_err().contains("missing"));
    }

    #[test]
    fn a_wrong_setting_is_an_error() {
        for line in [
            "port = 80",
            "port = 70000",
            "names = [\"\"]",
            "names = [\"music.local:8203\"]",
            "names = [\"http://music.local\"]",
            "names = [\"a b\"]",
            "names = [\"192.168.1.11\"]",
            "password = \"x\"",
        ] {
            let content = format!("address = \"192.168.1.10\"\n{line}");
            assert!(check(&content).is_err(), "{line}");
        }
    }
}
