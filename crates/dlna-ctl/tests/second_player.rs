//! `dlna-ctl` never becomes a second player. Two would fight over the amp.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use dlna_ctl_server::socket::Seat;

/// A directory for the socket, with a config file that has both devices.
fn directory() -> tempfile::TempDir {
    let mode = std::fs::Permissions::from_mode(0o700);
    let directory = tempfile::Builder::new()
        .permissions(mode)
        .tempdir()
        .unwrap();
    // Nothing at these addresses gets a request.
    let location = "location = \"http://10.0.0.1:9/description.xml\"";
    let content = format!("[server]\n{location}\n[renderer]\n{location}\n");
    std::fs::write(directory.path().join("config.toml"), content).unwrap();
    directory
}

/// The error of the program. It must end by itself.
fn error(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_dlna-ctl"))
        .arg("--config")
        .arg(directory.join("config.toml"))
        .args(arguments)
        .env("XDG_RUNTIME_DIR", directory)
        .env("XDG_STATE_HOME", directory)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn a_player_that_does_not_answer_is_still_a_player() {
    let directory = directory();
    let _seat = Seat::take(directory.path()).unwrap();
    let error = error(directory.path(), &[]);
    assert!(error.contains("another player runs"), "{error}");
}

#[test]
fn nobody_at_a_named_socket_is_an_error() {
    let directory = directory();
    for arguments in [&["--socket", "nobody"][..], &["--socket", "nobody", "stop"]] {
        let error = error(directory.path(), arguments);
        assert_eq!(error, "dlna-ctl: no player answers at nobody\n");
    }
    // No player took the lock, or left a queue.
    let files = std::fs::read_dir(directory.path()).unwrap();
    assert_eq!(files.count(), 1);
}
