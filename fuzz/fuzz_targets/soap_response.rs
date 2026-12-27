//! The reply to a command. The first byte chooses the HTTP status.

#![no_main]

use dlna_ctl_upnp::fuzz_support::read_soap_reply;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Some((first, body)) = data.split_first() {
        let status = if first % 2 == 0 { 200 } else { 500 };
        let _ = read_soap_reply("Browse", status, body);
    }
});
