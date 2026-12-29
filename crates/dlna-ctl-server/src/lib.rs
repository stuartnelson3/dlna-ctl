//! What each program that plays with `dlna-ctl-core` needs around the player:
//! the config file, the socket, the saved queue, the signals, the log, and the
//! texts of errors.

#[cfg(unix)]
pub mod lock;
#[cfg(unix)]
pub mod memory;
#[cfg(unix)]
pub mod socket;

pub mod config;
mod convert;
pub mod logging;
pub mod running;
pub mod service;
pub mod signals;
#[cfg(test)]
mod test_support;
pub mod text;
