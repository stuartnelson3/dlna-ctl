//! The description of a device, and the one of its volume.

#![no_main]

use dlna_ctl_upnp::fuzz_support::{SENDER, parse_description, parse_volume_range};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(description) = parse_description(data) {
        for service in description.services {
            for url in [service.control_url, service.scpd_url]
                .into_iter()
                .flatten()
            {
                assert_eq!(url.host(), SENDER);
            }
        }
    }
    if let Ok(range) = parse_volume_range(data) {
        assert!(range.min <= range.max);
    }
});
