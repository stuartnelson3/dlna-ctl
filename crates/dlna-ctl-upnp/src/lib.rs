//! The UPnP/DLNA protocol: discovery, device descriptions, SOAP, DIDL-Lite
//! and typed clients for the services that dlna-ctl uses.
//!
//! Every byte from the network is untrusted. See `docs/THREAT_MODEL.md`.

#![forbid(unsafe_code)]
// Network data must never cause a panic. `clippy.toml` allows these in tests.
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

pub mod address;
pub mod av_transport;
pub mod connection_manager;
pub mod content_directory;
pub mod description;
pub mod didl;
pub mod discovery;
pub mod flac;
pub mod flac_joiner;
pub mod flac_track;
#[cfg(fuzzing)]
pub mod fuzz_support;
pub mod http;
pub mod metadata;
pub mod pinned;
pub mod rendering_control;
pub mod service;
pub mod soap;
pub mod source_format;
pub mod stream_server;
#[cfg(any(test, fuzzing))]
#[cfg_attr(fuzzing, allow(dead_code))]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod test_flac;
#[cfg(test)]
mod test_support;
pub mod text;
mod time;
pub mod track_reader;
pub mod xml;
