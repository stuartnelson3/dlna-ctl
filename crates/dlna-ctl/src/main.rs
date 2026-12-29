//! The terminal frontend for `dlna-ctl-core`.

#![forbid(unsafe_code)]

mod app;
mod args;
mod choice;
#[cfg(unix)]
mod control;
#[cfg(target_os = "linux")]
mod mpris;
#[cfg(unix)]
mod remote;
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

use dlna_ctl_core::player::StopResult;
#[cfg(unix)]
use dlna_ctl_protocol::{SOCKET_NAME, runtime_directory};
use dlna_ctl_server::running::{Claims, Running};
#[cfg(unix)]
use dlna_ctl_server::running::{NoSeat, queue_store, take_seat};
use dlna_ctl_server::{config, logging, signals};

use crate::args::{Arguments, Task};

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
        Task::Control(words) => return control(words),
        Task::Play | Task::Discover => {}
    }
    if let Some(path) = &arguments.log_file {
        logging::to_file(path).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    let settings = config::load(arguments.config.as_deref())?;
    if arguments.task == Task::Discover {
        return choice::print_devices(&settings.finder, &mut io::stdout());
    }
    // This comes before the question for the devices, which nobody likes to
    // answer for nothing.
    #[cfg(unix)]
    let seat = seat()?;
    let (server, renderer) = choice::devices(
        settings.server.clone(),
        settings.renderer.clone(),
        &settings.finder,
    )?;

    let claims = Claims {
        #[cfg(unix)]
        seat,
        #[cfg(unix)]
        store: queue_store(arguments.queue_file.as_deref(), &settings)?,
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
    let started = Running::start(server, renderer, &settings, claims).and_then(|running| {
        #[cfg(target_os = "linux")]
        if let Err(error) = mpris::start(running.handle()) {
            log::warn!("no media controls for the desktop: {error}");
        }
        let handle = running.handle();
        // The screen has its own thread, because it can hang. See `wait`.
        std::thread::Builder::new()
            .name("screen".to_string())
            .spawn(move || {
                // `try_init` set a hook that restores the terminal at a panic.
                // The music must stop then too.
                let result = catch_unwind(AssertUnwindSafe(|| {
                    ui::run(&mut terminal, &handle, &must_quit)
                }));
                let _ = ends.send(End::Screen(result));
            })?;
        Ok(running)
    });
    let result = started.map(|running| (wait(&first_end), running));
    // After a hangup there is no terminal to restore.
    let _ = ratatui::try_restore();
    let (screen, running) = result.map_err(|error| format!("player: {error}"))?;
    if running.stop() == StopResult::NotConfirmed {
        let _ = writeln!(io::stderr(), "{}", dlna_ctl_server::text::NOT_STOPPED);
    }
    match screen {
        Some(Ok(result)) => result.map_err(|error| format!("terminal: {error}")),
        Some(Err(_)) => Err("this is a fault in the program".to_string()),
        None => Ok(()),
    }
}

/// The right to be the player of this user. The program works also without it
/// if there is no place for a socket, but then no command reaches it.
#[cfg(unix)]
fn seat() -> Result<Option<dlna_ctl_server::socket::Seat>, String> {
    match take_seat() {
        Ok(seat) => return Ok(Some(seat)),
        Err(NoSeat::Taken) => {
            return Err(
                "another player runs already, dlna-ctld or a second dlna-ctl. Control it with \
                 commands such as dlna-ctl status, or stop it first"
                    .to_string(),
            );
        }
        Err(NoSeat::NoDirectory) => {
            log::info!("no socket for commands: XDG_RUNTIME_DIR is not set");
        }
        Err(NoSeat::Io(error)) => log::warn!("no socket for commands: {error}"),
    }
    Ok(None)
}

/// Sends a command to the program that runs, and prints the reply.
#[cfg(unix)]
fn control(words: &[String]) -> Result<(), String> {
    // A mistake is one also without a program that runs.
    let request =
        control::parse(words).map_err(|error| format!("{error}\nTry dlna-ctl --help."))?;
    let directory = runtime_directory().ok_or("XDG_RUNTIME_DIR is not set")?;
    let reply = remote::ask(&directory.join(SOCKET_NAME), request)?;
    match io::stdout().write_all(reply.as_bytes()) {
        // The reader has enough, for example `head`.
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => Err(error.to_string()),
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
fn control(_words: &[String]) -> Result<(), String> {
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
