//! What a device can send to the open port.

#![no_main]

use std::time::Duration;

use dlna_ctl_upnp::fuzz_support::{STREAM_PATH, answer_request};
use libfuzzer_sys::fuzz_target;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

fuzz_target!(|data: &[u8]| {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let mut reply = Vec::new();
    runtime.block_on(async {
        let (mut amp, server) = duplex(64 * 1024);
        let send = async {
            // The server may close first.
            let _ = amp.write_all(data).await;
            let _ = amp.shutdown().await;
            let _ = amp.read_to_end(&mut reply).await;
        };
        let both = async { tokio::join!(answer_request(server), send) };
        tokio::time::timeout(Duration::from_secs(5), both)
            .await
            .expect("each request ends");
    });
    if reply.starts_with(b"HTTP/1.0 200") {
        let request = String::from_utf8_lossy(data);
        assert!(request.contains("GET") && request.contains(STREAM_PATH));
    }
});
