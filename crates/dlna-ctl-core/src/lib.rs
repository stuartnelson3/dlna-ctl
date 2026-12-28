//! The queue, the playback decisions and the controller that a frontend uses.
//!
//! This crate contains no terminal code and no text for display. See
//! `docs/DESIGN.md`.

#![forbid(unsafe_code)]

mod amp;
pub mod config;
pub mod controller;
pub mod devices;
mod driver;
mod feeder;
#[cfg(fuzzing)]
pub mod fuzz_support;
pub mod library;
pub mod pacing;
pub mod player;
pub mod queue;
pub mod saved;
pub mod snapshot;
pub mod stream;
#[cfg(any(test, fuzzing))]
mod test_support;

/// The types of the protocol crate that this API shows. A frontend needs no
/// other crate.
pub mod protocol {
    pub use dlna_ctl_upnp::address::{AddressPolicy, HttpUrl, UrlError};
    pub use dlna_ctl_upnp::content_directory::{BrowseError, Listing, Page};
    pub use dlna_ctl_upnp::description::DescriptionError;
    pub use dlna_ctl_upnp::didl::{Container, Item, Object, ObjectId, Resource, Unplayable};
    pub use dlna_ctl_upnp::flac::FlacError;
    pub use dlna_ctl_upnp::flac_track::FlacTrackError;
    pub use dlna_ctl_upnp::http::HttpError;
    pub use dlna_ctl_upnp::pinned::{NotUsable, PinnedError};
    pub use dlna_ctl_upnp::service::ServiceError;
    pub use dlna_ctl_upnp::soap::{Fault, SoapError};
    pub use dlna_ctl_upnp::source_format::{FileType, SourceFormat};
    pub use dlna_ctl_upnp::stream_server::OpenError;
    pub use dlna_ctl_upnp::text::DisplayText;
    pub use dlna_ctl_upnp::track_reader::TrackError;
}
