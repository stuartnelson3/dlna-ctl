use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;

use dlna_ctl_core::config::Settings;
use dlna_ctl_core::player::StopResult;
use dlna_ctl_core::protocol::HttpUrl;
use dlna_ctl_protocol::runtime_directory;
use dlna_ctl_server::running::{Claims, NoSeat, Running, queue_store, take_seat};
use dlna_ctl_server::{config, logging, signals, text};

const HELP: &str = "\
The player of dlna-ctl as a service. Control it with dlna-ctl commands, such
as dlna-ctl status.

Usage: dlna-ctld [options]

Options:
  --config PATH      Read this file, not ~/.config/dlna-ctl/config.toml. It must
                     have both devices and max_volume
  --queue-file PATH  Keep the queue in this file until the next start, not in
                     ~/.local/state/dlna-ctl/queue
  --version          Print the version, and end
  --help             Print this text, and end

The log goes to stderr. RUST_LOG=debug writes more, and that includes titles
and addresses.
";

/// `EX_CONFIG` of `sysexits.h`. A new start does not help until the user
/// changes something, so a service manager must not try one.
const WRONG_CONFIG: u8 = 78;

#[derive(Debug, Default, PartialEq, Eq)]
struct Arguments {
    task: Task,
    config: Option<PathBuf>,
    queue_file: Option<PathBuf>,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Task {
    #[default]
    Play,
    Version,
    Help,
}

enum Failure {
    Config(String),
    Other(String),
}

enum End {
    Signal,
    Player,
}

pub fn main() -> ExitCode {
    let result = parse(std::env::args_os().skip(1))
        .map_err(|error| Failure::Config(format!("{error}\nTry dlna-ctld --help.")))
        .and_then(|arguments| match arguments.task {
            Task::Play => play(&arguments),
            Task::Version => {
                println!("dlna-ctld {}", env!("CARGO_PKG_VERSION"));
                Ok(())
            }
            Task::Help => {
                print!("{HELP}");
                Ok(())
            }
        });
    let (message, code) = match result {
        Ok(()) => return ExitCode::SUCCESS,
        Err(Failure::Config(message)) => (message, ExitCode::from(WRONG_CONFIG)),
        Err(Failure::Other(message)) => (message, ExitCode::FAILURE),
    };
    eprintln!("dlna-ctld: {message}");
    code
}

fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Arguments, lexopt::Error> {
    use lexopt::prelude::*;

    let mut result = Arguments::default();
    let mut parser = lexopt::Parser::from_args(arguments);
    while let Some(argument) = parser.next()? {
        match argument {
            Long("config") => result.config = Some(parser.value()?.into()),
            Long("queue-file") => result.queue_file = Some(parser.value()?.into()),
            Short('V') | Long("version") => result.task = Task::Version,
            Short('h') | Long("help") => result.task = Task::Help,
            other => return Err(other.unexpected()),
        }
    }
    Ok(result)
}

fn play(arguments: &Arguments) -> Result<(), Failure> {
    logging::to_stderr();
    let settings = config::load(arguments.config.as_deref()).map_err(Failure::Config)?;
    let (server, renderer) = devices(&settings).map_err(Failure::Config)?;
    let seat = take_seat(runtime_directory().as_deref())
        .map_err(|error| Failure::Other(no_seat(&error)))?;
    let store = queue_store(arguments.queue_file.as_deref(), &settings).map_err(Failure::Config)?;

    // From here on, the program must stop the music before it ends.
    let (ends, first_end) = mpsc::channel();
    let signal = ends.clone();
    signals::watch(move || {
        let _ = signal.send(End::Signal);
    })
    .map_err(|error| Failure::Other(format!("signals: {error}")))?;

    let player = |error| Failure::Other(format!("player: {error}"));
    let claims = Claims {
        seat: Some(seat),
        store,
    };
    let running = Running::start(server, renderer, &settings, claims).map_err(player)?;
    if !running.has_socket() {
        return Err(Failure::Other(
            "nobody could control the player".to_string(),
        ));
    }
    running
        .watch_end(move || {
            let _ = ends.send(End::Player);
        })
        .map_err(player)?;
    log::info!("dlna-ctld {} runs", env!("CARGO_PKG_VERSION"));

    let end = first_end.recv();
    if running.stop() == StopResult::NotConfirmed {
        log::warn!("{}", text::NOT_STOPPED);
    }
    match end {
        Ok(End::Signal) => Ok(()),
        // The service manager can start it again.
        Ok(End::Player) | Err(_) => Err(Failure::Other("the player ended by itself".to_string())),
    }
}

/// The media server and the amplifier. A service cannot ask for them. The
/// limit of the volume must be there because every guest can press `+`.
fn devices(settings: &Settings) -> Result<(HttpUrl, HttpUrl), String> {
    let (server, renderer) = (settings.server.clone(), settings.renderer.clone());
    if let (Some(server), Some(renderer), Some(_)) = (&server, &renderer, settings.volume.max) {
        return Ok((server.clone(), renderer.clone()));
    }
    let mut error = "the config file needs more for a service:".to_string();
    for (is_missing, line) in [
        (
            server.is_none(),
            "location in [server], from dlna-ctl --discover",
        ),
        (
            renderer.is_none(),
            "location in [renderer], from dlna-ctl --discover",
        ),
        (
            settings.volume.max.is_none(),
            "max_volume in [player], because every client can turn the volume up",
        ),
    ] {
        if is_missing {
            error += "\n  ";
            error += line;
        }
    }
    Err(error)
}

fn no_seat(error: &NoSeat) -> String {
    match error {
        NoSeat::NoDirectory => {
            "XDG_RUNTIME_DIR is not set, so no client could find the player".to_string()
        }
        NoSeat::Taken => "another player runs already, perhaps dlna-ctl in a terminal".to_string(),
        NoSeat::Io(error) => format!("socket: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dlna_ctl_core::config::Config;
    use dlna_ctl_core::protocol::AddressPolicy;

    #[test]
    fn the_message_names_all_that_is_missing() {
        let mut config = Config::default();
        let check = |config: &Config| devices(&config.check(AddressPolicy::PrivateLan).unwrap());
        let error = check(&config).unwrap_err();
        for word in [
            "[server]",
            "[renderer]",
            "max_volume",
            "dlna-ctl --discover",
        ] {
            assert!(error.contains(word), "{error}");
        }
        config.server.location = Some("http://192.168.1.10:8200/a".to_string());
        config.renderer.location = Some("http://192.168.1.20:8200/b".to_string());
        let error = check(&config).unwrap_err();
        assert!(error.contains("max_volume"), "{error}");
        assert!(!error.contains("location"), "{error}");
        config.player.max_volume = Some(40);
        let (server, renderer) = check(&config).unwrap();
        assert_eq!(
            (server.as_str(), renderer.as_str()),
            ("http://192.168.1.10:8200/a", "http://192.168.1.20:8200/b",)
        );
    }

    #[test]
    fn arguments_are_read() {
        let read = |arguments: &[&str]| parse(arguments.iter().map(OsString::from));
        let arguments = read(&["--config", "a", "--queue-file=b"]).unwrap();
        assert_eq!(arguments.task, Task::Play);
        assert_eq!(arguments.config, Some("a".into()));
        assert_eq!(arguments.queue_file, Some("b".into()));
        assert_eq!(read(&["--help"]).unwrap().task, Task::Help);
        // A command belongs to dlna-ctl.
        assert!(read(&["status"]).is_err());
    }
}
