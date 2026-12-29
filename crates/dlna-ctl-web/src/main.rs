//! `dlna-ctl-web`, for the browsers of the local network. It is a client of
//! the player, and has no state of its own.
//!
//! Everyone in the network can use it. See "Web program" in
//! `docs/THREAT_MODEL.md` for what it refuses.

#![forbid(unsafe_code)]
// A request must never cause a panic. `clippy.toml` allows these in tests.
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
#[cfg(unix)]
mod config;
#[cfg(unix)]
mod events;
#[cfg(unix)]
mod files;
#[cfg(unix)]
mod patient;
#[cfg(unix)]
mod player;
#[cfg(unix)]
mod rules;
#[cfg(unix)]
mod server;
#[cfg(test)]
#[cfg(unix)]
mod test_support;
#[cfg(unix)]
mod web;

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    web::main()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("dlna-ctl-web: this does not work on this system");
    std::process::ExitCode::FAILURE
}
