//! Where a client finds the player of this user.

use std::path::PathBuf;

/// The socket of the player, in [`runtime_directory`].
pub const SOCKET_NAME: &str = "dlna-ctl.sock";

/// The directory that belongs only to this user, from the environment.
pub fn runtime_directory() -> Option<PathBuf> {
    let directory = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    // The specification says to ignore a relative path.
    directory.is_absolute().then_some(directory)
}
