//! Finds and reads the config file. The program never writes it.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use dlna_ctl_core::config::{Config, Settings};
use dlna_ctl_core::protocol::AddressPolicy;

use crate::text;

/// Reads the file that the user names, or the usual one. The usual one does
/// not have to exist.
pub fn load(named: Option<&Path>) -> Result<Settings, String> {
    let usual = usual_path("XDG_CONFIG_HOME", ".config", "config.toml");
    let config = match (named, usual) {
        (Some(path), _) => read(path)?.ok_or(format!("{}: no such file", path.display()))?,
        (None, Some(path)) => read(&path)?.unwrap_or_default(),
        (None, None) => Config::default(),
    };
    config
        .check(AddressPolicy::PrivateLan)
        .map_err(|error| format!("config file: {}", text::config_error(&error)))
}

/// Where to keep the queue. `None` if the user does not want that.
#[cfg(unix)]
pub fn queue_file(named: Option<&Path>, settings: &Settings) -> Option<PathBuf> {
    // The option names a file for this one start, so it always counts.
    if let Some(path) = named {
        return Some(path.to_path_buf());
    }
    let usual = || usual_path("XDG_STATE_HOME", ".local/state", "queue");
    settings
        .remember_queue
        .then(|| settings.queue_file.clone().or_else(usual))
        .flatten()
}

/// A file of this program in one of the directories that XDG defines.
/// `variable` can name another directory than `usual`.
fn usual_path(variable: &str, usual: &str, name: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME");
    Some(directory(std::env::var_os(variable), home, usual)?.join(name))
}

fn directory(named: Option<OsString>, home: Option<OsString>, usual: &str) -> Option<PathBuf> {
    let directory = named
        .map(PathBuf::from)
        // The specification says to ignore a relative path.
        .filter(|path| path.is_absolute())
        .or_else(|| Some(PathBuf::from(home?).join(usual)))?;
    Some(directory.join("dlna-ctl"))
}

/// `None` if there is no such file.
fn read(path: &Path) -> Result<Option<Config>, String> {
    let error = |error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
    match std::fs::read_to_string(path) {
        Ok(content) => toml::from_str(&content).map(Some).map_err(|e| error(&e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(error(&e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn load_text(content: &str) -> Result<Settings, String> {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        std::fs::write(&path, content).unwrap();
        load(Some(&path))
    }

    #[test]
    fn the_usual_path_follows_xdg() {
        let path = |config_home: Option<&str>, home: Option<&str>| {
            let path = directory(config_home.map(Into::into), home.map(Into::into), ".config");
            path.map(|path| path.display().to_string())
        };
        let home = Some("/home/me/.config/dlna-ctl".to_string());
        assert_eq!(path(None, Some("/home/me")), home);
        assert_eq!(path(Some("relative"), Some("/home/me")), home);
        assert_eq!(path(Some(""), Some("/home/me")), home);
        let other = Some("/c/dlna-ctl".to_string());
        assert_eq!(path(Some("/c"), Some("/home/me")), other);
        assert_eq!(path(None, None), None);
    }

    #[test]
    fn every_key_is_read() {
        let settings = load_text(
            r#"
            [server]
            location = "http://192.168.1.10:8200/description.xml"
            [renderer]
            location = "http://192.168.1.20:49152/description.xml"
            [discovery]
            interface = "eth0"
            timeout = "5s"
            [player]
            max_volume = 60
            start_volume = 10
            remember_queue = false
            queue_file = "/tmp/queue"
            [stream]
            port = 8202
            "#,
        )
        .unwrap();
        assert_eq!(settings.server.unwrap().port(), 8200);
        assert_eq!(settings.renderer.unwrap().port(), 49152);
        assert_eq!(settings.finder.interface.as_deref(), Some("eth0"));
        assert_eq!(settings.finder.duration, Duration::from_secs(5));
        assert_eq!(settings.volume.max, Some(60));
        assert_eq!(settings.volume.start, Some(10));
        assert_eq!(settings.stream_port, Some(8202));
        assert!(!settings.remember_queue);
        assert_eq!(settings.queue_file, Some("/tmp/queue".into()));
    }

    #[test]
    fn every_key_is_optional() {
        let settings = load_text("").unwrap();
        assert_eq!((settings.server, settings.volume.max), (None, None));
    }

    #[cfg(unix)]
    #[test]
    fn the_user_chooses_where_the_queue_is_kept() {
        let of = |content: &str, named: Option<&str>| {
            queue_file(named.map(Path::new), &load_text(content).unwrap())
        };
        let file = "[player]\nqueue_file = \"/a\"";
        assert_eq!(of(file, None), Some("/a".into()));
        assert_eq!(of(file, Some("b")), Some("b".into()));
        let off = "[player]\nremember_queue = false\nqueue_file = \"/a\"";
        assert_eq!(of(off, None), None);
        assert_eq!(of(off, Some("b")), Some("b".into()));
        assert!(of("", None).is_none_or(|path| path.ends_with("dlna-ctl/queue")));
    }

    #[test]
    fn mistakes_are_errors() {
        for (content, reason) in [
            ("[player]\nvolume = 5", "volume"),
            ("[renderers]", "renderers"),
            ("[player]\nmax_volume = -1", "max_volume"),
            ("[player]\nqueue_file = \"a\"", "queue_file"),
            ("[player", "TOML"),
            (
                "[server]\nlocation = \"http://1.1.1.1/\"",
                "[server] location",
            ),
        ] {
            let error = load_text(content).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn a_named_file_must_exist() {
        let error = load(Some(Path::new("/nowhere/config.toml"))).unwrap_err();
        assert_eq!(error, "/nowhere/config.toml: no such file");
    }
}
