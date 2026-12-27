//! What the fuzz targets in `fuzz/` need from the private parts of this crate.
//! No other build has this module.

use crate::player::checker::{Event, check};

/// Reads each group of four bytes as an event, and runs them all.
pub fn run_events(bytes: &[u8]) {
    let (groups, _) = bytes.as_chunks::<4>();
    check(groups.iter().map(|&[which, kind, high, low]| {
        let value = u16::from_be_bytes([high, low]);
        match which % 31 {
            0 => Event::Shutdown,
            1..=6 => Event::Press(kind),
            7..=12 => Event::Wait(value % 4000),
            13..=24 => Event::Answer(kind, value % 300),
            _ => Event::Feed(kind, value % 300),
        }
    }));
}
