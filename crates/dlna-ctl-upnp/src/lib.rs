//! The UPnP/DLNA protocol: discovery, device descriptions, SOAP, DIDL-Lite
//! and typed clients for the services that dlna-ctl uses.
//!
//! Every byte from the network is untrusted. See `docs/THREAT_MODEL.md`.

#![forbid(unsafe_code)]
// Network data must never cause a panic. `clippy.toml` allows these in tests.
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

pub mod address;
pub mod description;
pub mod discovery;
pub mod http;
pub mod soap;
pub mod text;
pub mod xml;
