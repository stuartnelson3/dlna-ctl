//! An audio file. The first byte chooses between a file that is only the
//! input, and one with right checksums around the input. Without the second
//! form, almost no input would get past the checksums.

#![no_main]

use dlna_ctl_upnp::flac::FrameReader;
use dlna_ctl_upnp::flac_joiner::Joiner;
use dlna_ctl_upnp::fuzz_support::{crc16, find_frame, flac_file};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&first, rest)) = data.split_first() else {
        return;
    };
    let file = if first % 2 == 0 {
        rest.to_vec()
    } else {
        flac_file(rest)
    };
    let mut reader = FrameReader::new();
    let mut joiner = None;
    for piece in file.chunks(usize::from(first).max(1) * 7) {
        reader.push(piece);
        if !join(&mut reader, &mut joiner) {
            return;
        }
    }
    reader.end();
    join(&mut reader, &mut joiner);
    find_frame(&reader, &file);
});

/// Joins each frame that is complete. False after an error.
fn join(reader: &mut FrameReader, joiner: &mut Option<Joiner>) -> bool {
    loop {
        let frame = match reader.next_frame() {
            Ok(Some(frame)) => frame,
            Ok(None) => return true,
            Err(_) => return false,
        };
        let joiner = joiner.get_or_insert_with(|| Joiner::new(frame.format()));
        let before = joiner.samples();
        let Ok(joined) = joiner.add(&frame) else {
            continue;
        };
        assert_eq!(joiner.samples(), before + u64::from(frame.samples()));
        assert_eq!(crc16(&joined), 0, "the checksum of the new frame");
        // Both end with a checksum of two bytes.
        let audio =
            |bytes: &[u8], length: usize| bytes[bytes.len() - 2 - length..bytes.len() - 2].to_vec();
        // The largest header of a frame has 16 bytes.
        let length = (frame.bytes().len() - 2).saturating_sub(16);
        assert_eq!(audio(&joined, length), audio(frame.bytes(), length));
    }
}
