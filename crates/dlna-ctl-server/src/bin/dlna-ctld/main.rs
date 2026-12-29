//! `dlna-ctld`, the player as a service. It has no screen. Clients use its
//! socket.

#![forbid(unsafe_code)]

#[cfg(unix)]
mod daemon;

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    daemon::main()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("dlna-ctld: this does not work on this system");
    std::process::ExitCode::FAILURE
}
