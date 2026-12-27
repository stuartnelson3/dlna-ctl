//! Random commands, answers of the amp and news of the feeder.

#![no_main]

use dlna_ctl_core::fuzz_support::run_events;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| run_events(data));
