//! The queue, the playback decisions and the controller that a frontend uses.
//!
//! This crate contains no terminal code and no text for display. See
//! `docs/DESIGN.md`.

#![forbid(unsafe_code)]

#[cfg(fuzzing)]
pub mod fuzz_support;
pub mod pacing;
pub mod player;
pub mod queue;
pub mod stream;
#[cfg(any(test, fuzzing))]
mod test_support;
