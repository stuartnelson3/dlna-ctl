//! What the player of `dlna-ctl` and its clients say to each other.
//!
//! Each message is one JSON object on one line. The connection stays open, and
//! both sides start with a hello:
//!
//! ```text
//! client  {"hello":{"protocol":1,"version":"0.5.0"}}
//! player  {"hello":{"protocol":1,"version":"0.5.0","run":"9f2c","media_server":"192.168.1.10"}}
//! client  {"request":{"number":1,"ask":{"command":"play"}}}
//! player  {"reply":{"number":1,"answer":{"state":{"queue":3,"playback":"starting",...}}}}
//! ```
//!
//! This crate knows nothing about UPnP or playback. Each text that it reads is
//! safe to print, see [`Text`].

// A message must never cause a panic. `clippy.toml` allows these in tests.
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

mod client;
mod line;
mod message;
mod percent;
mod place;
mod reader;
mod text;
mod writer;

use std::time::Duration;

pub use client::{AskError, Client, ConnectError, Lost, View};
pub use line::{HelloError, decode, encode, read_hello};
pub use message::{
    AddMode, Added, Answer, Ask, ClientHello, Coming, Command, Current, Entry, EntryRef, Failure,
    GapReason, Listing, Millis, NextTrack, Object, ObjectId, Page, Playback, PlayerHello, Position,
    Queue, Reply, Request, SourceFormat, State, ToClient, ToPlayer, Unplayable,
};
pub use percent::{read_id, write_id};
pub use place::{SOCKET_NAME, runtime_directory};
pub use reader::LineReader;
pub use text::Text;
pub use writer::write_line;

/// Raise this for every change that an old program would misread. There is no
/// support for two protocols at once.
pub const PROTOCOL: u32 = 1;

/// The most bytes of a message to the player.
pub const MAX_TO_PLAYER: usize = 64 * 1024;
/// The most bytes of a message to a client. A full queue with the longest
/// texts fits.
pub const MAX_TO_CLIENT: usize = 32 * 1024 * 1024;
/// The most IDs in one request.
pub const MAX_IDS: usize = 1000;
/// The most words and bytes of a search. A media server also has a limit.
pub const MAX_WORDS: usize = 10;
pub const MAX_WORDS_LEN: usize = 300;
/// The most bytes of a title, an artist or an album.
pub const MAX_TITLE: usize = 500;

/// How long each side can take for its hello.
pub const HELLO_LIMIT: Duration = Duration::from_secs(5);
/// How long the other side can take nothing of a message.
pub const WRITE_LIMIT: Duration = Duration::from_secs(10);
/// A client that watches gets a state at least this often.
pub const SIGN_OF_LIFE: Duration = Duration::from_secs(10);
/// A client that watches and gets nothing for this time lost its player.
pub const SILENCE_LIMIT: Duration = Duration::from_secs(30);
