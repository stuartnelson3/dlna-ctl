//! The terminal program. Its screen, its media controls and its commands are
//! clients of a player. See `link.rs`.

#![forbid(unsafe_code)]

mod app;
mod args;
mod choice;
#[cfg(unix)]
mod control;
mod link;
#[cfg(target_os = "linux")]
mod mpris;
#[cfg(unix)]
mod remote;
mod standalone;
#[cfg(test)]
mod test_support;
mod text;
mod ui;
mod view;

use std::io::{self, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

#[cfg(unix)]
use dlna_ctl_protocol::runtime_directory;

use crate::args::{Arguments, Task};
use crate::link::Link;
#[cfg(unix)]
use crate::link::Player;
use crate::standalone::{Found, Running, Standalone, logging, signals};

fn main() -> ExitCode {
    let result = args::parse(std::env::args_os().skip(1))
        .map_err(|error| format!("{error}\nTry dlna-ctl --help."))
        .and_then(|arguments| run(&arguments));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            // The terminal can be gone, and then nobody reads this.
            let _ = writeln!(io::stderr(), "dlna-ctl: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &Arguments) -> Result<(), String> {
    match &arguments.task {
        Task::Help => {
            print!("{}", args::HELP);
            #[cfg(unix)]
            print!("\n{}", control::HELP);
            return Ok(());
        }
        Task::Version => {
            println!("dlna-ctl {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Task::Control(words) => return control(arguments, words),
        Task::Play | Task::Discover => {}
    }
    if let Some(path) = &arguments.log_file {
        logging::to_file(path).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    if arguments.task == Task::Discover {
        return standalone::print_devices(arguments);
    }
    let source = Source::find(arguments)?;
    // The player in another program has its own file.
    let note = match &source {
        Source::Other(_) if arguments.queue_file.is_some() => Some(text::NO_QUEUE_FILE),
        _ => None,
    };

    // From here on, the program must stop the music before it ends.
    let (ends, first_end) = mpsc::channel();
    let must_quit = Arc::new(AtomicBool::new(false));
    let (signal, flag) = (ends.clone(), Arc::clone(&must_quit));
    signals::watch(move || {
        flag.store(true, Ordering::Relaxed);
        let _ = signal.send(End::Signal);
    })
    .map_err(|error| format!("signals: {error}"))?;

    let mut terminal = ratatui::try_init().map_err(|error| format!("terminal: {error}"))?;
    let started = source.start().and_then(|(link, running)| {
        #[cfg(target_os = "linux")]
        if let Err(error) = mpris::start(link.clone()) {
            log::warn!("no media controls for the desktop: {error}");
        }
        // The screen has its own thread, because it can hang. See `wait`.
        std::thread::Builder::new()
            .name("screen".to_string())
            .spawn(move || {
                // `try_init` set a hook that restores the terminal at a panic.
                // The music must stop then too.
                let result = catch_unwind(AssertUnwindSafe(|| {
                    ui::run(&mut terminal, &link, note, &must_quit)
                }));
                let _ = ends.send(End::Screen(result));
            })?;
        Ok(running)
    });
    let result = started.map(|running| (wait(&first_end), running));
    // After a hangup there is no terminal to restore.
    let _ = ratatui::try_restore();
    let (screen, running) = result.map_err(|error| format!("player: {error}"))?;
    // A player in another program goes on.
    if let Some(warning) = running.and_then(standalone::stop) {
        let _ = writeln!(io::stderr(), "{warning}");
    }
    match screen {
        Some(Ok(result)) => result.map_err(|error| format!("terminal: {error}")),
        Some(Err(_)) => Err("this is a fault in the program".to_string()),
        None => Ok(()),
    }
}

/// Where the player for the terminal comes from.
enum Source {
    /// This program starts it, and stops it at the end.
    Own(Box<Standalone>),
    #[cfg_attr(not(unix), allow(dead_code))]
    Other(Link),
}

impl Source {
    /// Connects to the other player at once, so that an error comes before the
    /// screen changes.
    fn find(arguments: &Arguments) -> Result<Self, String> {
        #[cfg(unix)]
        let found = standalone::find(arguments, runtime_directory().as_deref())?;
        #[cfg(not(unix))]
        let found = standalone::find(arguments)?;
        match found {
            Found::Own(player) => Ok(Self::Own(player)),
            #[cfg(unix)]
            Found::Other(address) => Link::start(Player::Other(address)).map(Self::Other),
        }
    }

    fn start(self) -> io::Result<(Link, Option<Running>)> {
        match self {
            Self::Own(player) => {
                let running = player.start()?;
                let link = Link::start(standalone::connection(&running));
                Ok((link.map_err(io::Error::other)?, Some(running)))
            }
            Self::Other(link) => Ok((link, None)),
        }
    }
}

/// Sends a command to the program that runs, and prints the reply.
#[cfg(unix)]
fn control(arguments: &Arguments, words: &[String]) -> Result<(), String> {
    // A mistake is one also without a program that runs.
    let request =
        control::parse(words).map_err(|error| format!("{error}\nTry dlna-ctl --help."))?;
    let address = standalone::address(arguments, runtime_directory().as_deref())?;
    let reply = remote::ask(&address, request)?;
    match io::stdout().write_all(reply.as_bytes()) {
        // The reader has enough, for example `head`.
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(error.to_string()),
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
fn control(_arguments: &Arguments, _words: &[String]) -> Result<(), String> {
    Err("commands do not work on this system".to_string())
}

/// Why the program ends.
enum End {
    Signal,
    Screen(ScreenResult),
}

/// The outer error is a panic.
type ScreenResult = std::thread::Result<io::Result<()>>;

/// How long the screen can take to end after a signal.
const SCREEN_LIMIT: Duration = Duration::from_millis(300);

/// Waits for the end of the screen, or for a signal. After a signal, the
/// screen gets a moment to end by itself. It does not always: when the
/// terminal closes, `crossterm` waits for a key press without end.
fn wait(ends: &mpsc::Receiver<End>) -> Option<ScreenResult> {
    let first = match ends.recv() {
        Ok(End::Signal) => ends.recv_timeout(SCREEN_LIMIT).ok(),
        first => first.ok(),
    };
    match first {
        Some(End::Screen(result)) => Some(result),
        Some(End::Signal) | None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_signal_ends_the_program_also_when_the_screen_hangs() {
        let (ends, first_end) = mpsc::channel();
        ends.send(End::Signal).unwrap();
        let start = Instant::now();
        assert!(wait(&first_end).is_none());
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_screen_that_ends_gives_its_result() {
        let (ends, first_end) = mpsc::channel();
        ends.send(End::Signal).unwrap();
        ends.send(End::Screen(Ok(Ok(())))).unwrap();
        assert!(matches!(wait(&first_end), Some(Ok(Ok(())))));
        ends.send(End::Screen(Err(Box::new("a panic")))).unwrap();
        assert!(matches!(wait(&first_end), Some(Err(_))));
    }
}
