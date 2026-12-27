//! A reply to a search. Any device on the LAN can send one.

#![no_main]

use dlna_ctl_upnp::fuzz_support::{SENDER, read_search_reply};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Some(location) = read_search_reply(data) {
        assert_eq!(location.host(), SENDER);
    }
});
