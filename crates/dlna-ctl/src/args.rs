//! The arguments of the command line.

use std::ffi::OsString;
use std::path::PathBuf;

pub const HELP: &str = "\
A controller for UPnP/DLNA media servers and amplifiers.

Usage: dlna-ctl [options]

Options:
  --config PATH    Read this file, not ~/.config/dlna-ctl/config.toml
  --log-file PATH  Write a log to this file. RUST_LOG=debug writes more, and
                   that includes titles and addresses
  --discover       Print the devices on the network, and end
  --version        Print the version, and end
  --help           Print this text, and end
";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Arguments {
    pub task: Task,
    pub config: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    #[default]
    Play,
    Discover,
    Version,
    Help,
}

/// Reads the arguments, without the name of the program.
pub fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Arguments, lexopt::Error> {
    use lexopt::prelude::*;

    let mut result = Arguments::default();
    let mut parser = lexopt::Parser::from_args(arguments);
    while let Some(argument) = parser.next()? {
        match argument {
            Long("config") => result.config = Some(parser.value()?.into()),
            Long("log-file") => result.log_file = Some(parser.value()?.into()),
            Long("discover") => result.task = Task::Discover,
            Short('V') | Long("version") => result.task = Task::Version,
            Short('h') | Long("help") => result.task = Task::Help,
            other => return Err(other.unexpected()),
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(arguments: &[&str]) -> Result<Arguments, String> {
        parse(arguments.iter().map(OsString::from)).map_err(|error| error.to_string())
    }

    #[test]
    fn no_arguments_start_the_player() {
        assert_eq!(read(&[]), Ok(Arguments::default()));
    }

    #[test]
    fn paths_and_tasks_are_read() {
        let expected = Arguments {
            task: Task::Discover,
            config: Some("a b.toml".into()),
            log_file: Some("log".into()),
        };
        let arguments = ["--discover", "--config", "a b.toml", "--log-file=log"];
        assert_eq!(read(&arguments), Ok(expected));
        assert_eq!(read(&["--help"]).unwrap().task, Task::Help);
        assert_eq!(read(&["--version"]).unwrap().task, Task::Version);
    }

    #[test]
    fn a_wrong_argument_is_an_error() {
        for arguments in [["--volume"], ["file"], ["--config"], ["-x"]] {
            assert!(read(&arguments).is_err(), "{arguments:?}");
        }
    }
}
