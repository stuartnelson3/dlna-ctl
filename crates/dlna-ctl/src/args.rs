//! The arguments of the command line.

use std::ffi::OsString;
use std::path::PathBuf;

pub const HELP: &str = "\
A controller for UPnP/DLNA media servers and amplifiers.

Usage: dlna-ctl [options]
       dlna-ctl COMMAND [values]

Options:
  --config PATH    Read this file, not ~/.config/dlna-ctl/config.toml
  --log-file PATH  Write a log to this file. RUST_LOG=debug writes more, and
                   that includes titles and addresses
  --queue-file PATH
                   Keep the queue in this file until the next start, not in
                   ~/.local/state/dlna-ctl/queue
  --socket PATH    Use the player that has this socket, for example the end of
                   an SSH tunnel. Never start a player here. It comes before
                   the command
  --discover       Print the devices on the network, and end
  --version        Print the version, and end
  --help           Print this text, and end
";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Arguments {
    pub task: Task,
    pub config: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
    pub queue_file: Option<PathBuf>,
    pub socket: Option<PathBuf>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum Task {
    #[default]
    Play,
    Discover,
    Version,
    Help,
    /// A command for a program that already runs, with its values.
    Control(Vec<String>),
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
            Long("queue-file") => result.queue_file = Some(parser.value()?.into()),
            Long("socket") => result.socket = Some(parser.value()?.into()),
            Long("discover") => result.task = Task::Discover,
            Short('V') | Long("version") => result.task = Task::Version,
            Short('h') | Long("help") => result.task = Task::Help,
            Value(command) => {
                // A value such as `-10` is not an option.
                let words = std::iter::once(command).chain(parser.raw_args()?);
                let words = words.map(ValueExt::string).collect::<Result<_, _>>()?;
                result.task = Task::Control(words);
                return Ok(result);
            }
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
            queue_file: Some("queue".into()),
            socket: Some("socket".into()),
        };
        let arguments = [
            "--discover",
            "--config",
            "a b.toml",
            "--log-file=log",
            "--queue-file=queue",
            "--socket=socket",
        ];
        assert_eq!(read(&arguments), Ok(expected));
        assert_eq!(read(&["--help"]).unwrap().task, Task::Help);
        assert_eq!(read(&["--version"]).unwrap().task, Task::Version);
    }

    #[test]
    fn everything_after_a_command_belongs_to_it() {
        for arguments in [&["status"][..], &["seek", "-10"], &["add", "--help", "-x"]] {
            let words = arguments.iter().map(ToString::to_string).collect();
            assert_eq!(read(arguments).unwrap().task, Task::Control(words));
        }
        let arguments = read(&["--log-file", "log", "volume", "-"]).unwrap();
        assert_eq!(arguments.log_file, Some("log".into()));
        let words = vec!["volume".to_string(), "-".to_string()];
        assert_eq!(arguments.task, Task::Control(words));
    }

    #[test]
    fn a_wrong_argument_is_an_error() {
        for arguments in [["--volume"], ["--config"], ["-x"]] {
            assert!(read(&arguments).is_err(), "{arguments:?}");
        }
    }
}
