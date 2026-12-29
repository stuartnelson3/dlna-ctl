//! `dlna-ctl` next to another player.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

use dlna_ctl_server::socket::Seat;

/// Two players would fight over the amp.
#[test]
fn the_program_does_not_start_next_to_another_player() {
    let mode = std::fs::Permissions::from_mode(0o700);
    let directory = tempfile::Builder::new()
        .permissions(mode)
        .tempdir()
        .unwrap();
    let _seat = Seat::take(directory.path()).unwrap();
    // Nothing at these addresses gets a request.
    let config = directory.path().join("config.toml");
    let location = "location = \"http://10.0.0.1:9/description.xml\"";
    let content = format!("[server]\n{location}\n[renderer]\n{location}\n");
    std::fs::write(&config, content).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_dlna-ctl"))
        .arg("--config")
        .arg(&config)
        .env("XDG_RUNTIME_DIR", directory.path())
        .env("XDG_STATE_HOME", directory.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("another player runs already"), "{error}");
}
