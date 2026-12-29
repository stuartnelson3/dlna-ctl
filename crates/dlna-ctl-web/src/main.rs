//! `dlna-ctl-web`, for the browsers of the local network. It is a client of
//! the player, and has no state of its own.
//!
//! Everyone in the network can use it. See "Web program" in
//! `docs/THREAT_MODEL.md` for what it refuses.

#![forbid(unsafe_code)]
// A request must never cause a panic. `clippy.toml` allows these in tests.
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod config;
mod files;
mod patient;
mod rules;
mod server;

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use crate::config::{Network, Settings};
use crate::server::Server;

const HELP: &str = "\
A web page for the player of dlna-ctl, for everyone in the local network. It
has no password. Never make it available from the internet.

Usage: dlna-ctl-web [options]

Options:
  --config PATH  Read this file, not ~/.config/dlna-ctl/web.toml. It must have
                 the address of this computer
  --version      Print the version, and end
  --help         Print this text, and end

The log goes to stderr. RUST_LOG=debug writes more, and that includes
addresses.
";

/// `EX_CONFIG` of `sysexits.h`. A new start does not help until the user
/// changes something, so a service manager must not try one.
const WRONG_CONFIG: u8 = 78;

#[derive(Debug, Default, PartialEq, Eq)]
struct Arguments {
    task: Task,
    config: Option<PathBuf>,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum Task {
    #[default]
    Serve,
    Version,
    Help,
}

enum Failure {
    Config(String),
    Other(String),
}

fn main() -> ExitCode {
    let result = parse(std::env::args_os().skip(1))
        .map_err(|error| Failure::Config(format!("{error}\nTry dlna-ctl-web --help.")))
        .and_then(|arguments| match arguments.task {
            Task::Serve => serve(&arguments),
            Task::Version => {
                println!("dlna-ctl-web {}", env!("CARGO_PKG_VERSION"));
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
    eprintln!("dlna-ctl-web: {message}");
    code
}

fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Arguments, lexopt::Error> {
    use lexopt::prelude::*;

    let mut result = Arguments::default();
    let mut parser = lexopt::Parser::from_args(arguments);
    while let Some(argument) = parser.next()? {
        match argument {
            Long("config") => result.config = Some(parser.value()?.into()),
            Short('V') | Long("version") => result.task = Task::Version,
            Short('h') | Long("help") => result.task = Task::Help,
            other => return Err(other.unexpected()),
        }
    }
    Ok(result)
}

/// Runs until a signal ends the program. It has nothing to save, so it does
/// not catch one.
fn serve(arguments: &Arguments) -> Result<(), Failure> {
    log_to_stderr();
    let settings: Settings =
        config::load(arguments.config.as_deref(), Network::Lan).map_err(Failure::Config)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Failure::Other(error.to_string()))?;
    runtime.block_on(async {
        // After a start of the computer, the address can be missing at first.
        // The service manager then tries again.
        let server = Server::open(&settings)
            .map_err(|error| Failure::Other(format!("{}: {error}", settings.socket_address())))?;
        log::info!("dlna-ctl-web {} runs", env!("CARGO_PKG_VERSION"));
        server.run().await;
        Ok(())
    })
}

fn log_to_stderr() {
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Info)
        .parse_default_env()
        .format(|output, record| {
            let text = record
                .args()
                .to_string()
                .replace(|c: char| c.is_control(), " ");
            writeln!(output, "{} {text}", record.level())
        })
        .init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_read() {
        let read = |arguments: &[&str]| parse(arguments.iter().map(OsString::from));
        let arguments = read(&["--config", "a"]).unwrap();
        assert_eq!(arguments.task, Task::Serve);
        assert_eq!(arguments.config, Some("a".into()));
        assert_eq!(read(&["--help"]).unwrap().task, Task::Help);
        assert_eq!(read(&["--version"]).unwrap().task, Task::Version);
        assert!(read(&["status"]).is_err());
    }
}
