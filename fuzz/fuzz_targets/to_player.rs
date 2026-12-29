//! A line from a client to the player.

#![no_main]

use dlna_ctl_protocol::{ToPlayer, decode, encode, read_hello};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|line: &[u8]| {
    let _ = read_hello::<ToPlayer>(line);
    let Ok(message) = decode::<ToPlayer>(line) else {
        return;
    };
    if let ToPlayer::Request(request) = &message {
        let _ = request.ask.check();
    }
    let line = encode(&message).unwrap();
    assert_eq!(decode::<ToPlayer>(&line).unwrap(), message);
});
