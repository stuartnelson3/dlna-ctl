//! The messages. Plain values, with no rules about playback.

use std::net::Ipv4Addr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{MAX_IDS, MAX_WORDS, MAX_WORDS_LEN, PROTOCOL, Text};

/// Everything that a client sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToPlayer {
    /// The first message.
    Hello(ClientHello),
    Request(Request),
}

/// Everything that a player sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToClient {
    /// The first message.
    Hello(PlayerHello),
    /// The player ends the connection, and this is why.
    Refused(Text),
    Reply(Reply),
    /// This comes before the first state that belongs to it.
    Queue(Queue),
    /// Only a client that watches gets this.
    State(Box<State>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientHello {
    pub protocol: u32,
    pub version: Text,
}

impl ClientHello {
    pub fn new(version: &str) -> Self {
        Self {
            protocol: PROTOCOL,
            version: Text::new(version),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerHello {
    pub protocol: u32,
    pub version: Text,
    /// A random name for this start of the player.
    pub run: String,
    /// The covers come from there.
    pub media_server: Ipv4Addr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The reply has the same number. The client chooses it.
    pub number: u64,
    pub ask: Ask,
}

/// What a client wants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    /// The answer is a [`State`], after the player handled the command.
    Command(Command),
    /// Adds tracks and containers, in this order and as one change. The answer
    /// is [`Added`].
    Add { ids: Vec<ObjectId>, mode: AddMode },
    /// The answer is one [`Page`]. `start` is how many objects to pass over.
    Browse { container: ObjectId, start: u32 },
    /// The answer is a [`Listing`].
    List { container: ObjectId },
    /// The answer is a [`Listing`]. Each word must be in the title, the artist
    /// or the album.
    Search { words: Vec<String> },
    /// The answer is a [`State`], and its queue comes before it.
    State,
    /// As `State`, and then each change. The client then ignores the state in
    /// other replies, because it already has a newer one.
    Watch,
}

impl Ask {
    /// Whether the request keeps to the limits.
    pub fn check(&self) -> Result<(), &'static str> {
        let ids = match self {
            Self::Add { ids, .. } if ids.is_empty() => return Err("there is no ID"),
            Self::Add { ids, .. } if ids.len() > MAX_IDS => return Err("there are too many IDs"),
            Self::Add { ids, .. } => ids.as_slice(),
            Self::Browse { container, .. } | Self::List { container } => {
                std::slice::from_ref(container)
            }
            Self::Search { words } => return check_words(words),
            Self::Command(_) | Self::State | Self::Watch => &[],
        };
        if ids.iter().any(|id| id.as_str().is_empty()) {
            return Err("an ID is empty");
        }
        Ok(())
    }
}

fn check_words(words: &[String]) -> Result<(), &'static str> {
    let length: usize = words.iter().map(String::len).sum();
    if words.iter().all(|word| word.trim().is_empty()) {
        return Err("there is no word to search for");
    }
    if words.len() > MAX_WORDS || length > MAX_WORDS_LEN {
        return Err("the search is too long");
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Play,
    Pause,
    /// Pause if it plays, or else play.
    Toggle,
    Stop,
    Next,
    Previous,
    /// Clears the queue, and stops.
    Clear,
    /// To a position in the current track.
    SeekTo(Millis),
    SeekForward(Millis),
    SeekBack(Millis),
    VolumeUp,
    VolumeDown,
    /// Goes towards this volume. Down at once, and up by one small step.
    VolumeTowards(u16),
    Jump(EntryRef),
    Remove(EntryRef),
    MoveUp(EntryRef),
    MoveDown(EntryRef),
}

/// An entry of the queue. The numbers start again with each run, so the same
/// number can be another track after a restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryRef {
    /// From [`PlayerHello::run`].
    pub run: String,
    pub entry: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddMode {
    /// At the end of the queue. This does not start the music.
    Append,
    /// Directly after the current track. This does not start the music.
    Next,
    /// In the place of the queue. This starts the music.
    Replace,
}

/// The name of an object on the media server. Send it back as it is, and do
/// not show it: this type has no `Display`, and nothing cleans the text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ObjectId(String);

impl ObjectId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// The container that holds everything. UPnP gives it this ID.
    pub fn root() -> Self {
        Self::new("0")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A time in thousandths of a second.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Millis(pub u64);

impl From<Duration> for Millis {
    fn from(time: Duration) -> Self {
        Self(time.as_millis().try_into().unwrap_or(u64::MAX))
    }
}

impl From<Millis> for Duration {
    fn from(time: Millis) -> Self {
        Self::from_millis(time.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    /// The number of the request.
    pub number: u64,
    pub answer: Answer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    State(Box<State>),
    Added(Added),
    Page(Page),
    Listing(Listing),
    Failed(Failure),
}

/// Why a request had no effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// For a person to read.
    pub text: Text,
    /// The object that caused it, if there were several.
    pub object: Option<ObjectId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Added {
    /// How many tracks are now in the queue because of this.
    pub tracks: usize,
    /// How many objects were left out, because the amp cannot play them, or
    /// because they are containers inside a container.
    pub left_out: usize,
    /// The queue had no room for the rest.
    pub is_full: bool,
}

/// A part of a container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    /// In the order of the media server. Do not sort them.
    pub objects: Vec<Object>,
    /// How many objects the container has, if the media server knows.
    pub total: Option<u32>,
}

/// Everything in a container, or everything that a search found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    /// In the order of the media server. Do not sort them.
    pub objects: Vec<Object>,
    /// False if a limit left out some of the objects.
    pub is_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Object {
    Container {
        id: ObjectId,
        title: Text,
        /// The artist of an album.
        artist: Option<Text>,
        child_count: Option<u32>,
    },
    Track {
        id: ObjectId,
        title: Text,
        artist: Option<Text>,
        album: Option<Text>,
        duration: Option<Millis>,
        /// Why the amp cannot play it.
        unplayable: Option<Unplayable>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unplayable {
    /// There is no file that the amp can get.
    NoFile,
    /// The address of the file is not on the media server.
    UnsafeAddress,
}

/// All entries of the queue. It can have 10,000 of them, so a client gets it
/// only when it changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    /// The number of this queue. A [`State`] names the one that it belongs to.
    pub revision: u64,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Names the entry during this run, also after the queue changed.
    pub number: u64,
    pub title: Text,
    pub artist: Option<Text>,
    pub album: Option<Text>,
    pub duration: Option<Millis>,
}

/// Everything about the player at one moment, apart from the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// [`Queue::revision`]
    pub queue: u64,
    pub playback: Playback,
    /// The amp does not answer. The rest is what the player last knew.
    pub is_offline: bool,
    /// The track that plays, or that `Play` would continue.
    pub current: Option<Current>,
    /// The place of the current track in the queue. The track can play also
    /// when it is no longer there.
    pub queue_index: Option<usize>,
    /// Where the music goes on in some seconds, after a skip or a seek. Until
    /// then, `current` plays on.
    pub coming: Option<Coming>,
    pub next: NextTrack,
    pub volume: Option<u16>,
    /// The loudest that the amp can be.
    pub amp_max_volume: Option<u16>,
    /// The last problem, for a person to read. The next command removes it.
    pub error: Option<Text>,
    /// How many containers and tracks are on their way into the queue.
    pub adding: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Playback {
    /// Nothing from this player is on the amp.
    Idle,
    /// The amp needs some seconds before the first sound.
    Starting,
    /// The media server is away. The music goes on when it is back.
    Waiting,
    Playing,
    Paused,
    Stopped,
    /// Another app uses the amp.
    OtherApp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Current {
    pub entry: Entry,
    /// Missing if the amp did not report one.
    pub position: Option<Position>,
    /// Missing if nobody knows it. It can be better than the one in `entry`.
    pub duration: Option<Millis>,
    pub source: SourceFormat,
    /// The URL of a picture of the album, on the media server.
    pub cover: Option<String>,
}

impl Current {
    /// An estimate for this time after the message. It does not go past the
    /// end of the track.
    pub fn position_after(&self, elapsed: Duration) -> Option<Duration> {
        let position = self.position?;
        let mut time = Duration::from(position.time);
        if position.is_moving {
            time = time.saturating_add(elapsed);
        }
        // Zero means that the media server does not know the length.
        let end = self.duration.filter(|end| *end != Millis(0));
        Some(end.map_or(time, |end| time.min(end.into())))
    }
}

/// A position at the time of the message. A client notes when the message
/// arrived, and goes on from there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub time: Millis,
    pub is_moving: bool,
}

/// The format of the file on the media server. The amp can convert it, so this
/// is not the format of the sound.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFormat {
    /// Such as `FLAC`.
    pub file_type: Option<Text>,
    pub bits_per_second: Option<u64>,
    pub sample_frequency_hz: Option<u32>,
    pub bits_per_sample: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coming {
    pub entry: Entry,
    pub position: Millis,
    /// The position at the first of the seeks that lead there. Missing if it
    /// is in another track than the one that plays.
    pub seek_from: Option<Millis>,
}

/// How the next track follows the current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NextTrack {
    /// There is no next track.
    Nothing,
    NoGap,
    Gap(GapReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapReason {
    OtherFormat,
    /// One of the two files is not FLAC.
    NotFlac,
    /// The change of the queue came too late for a track without a gap.
    ChangedTooLate,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_length_of_zero_does_not_hold_the_position() {
        let mut current = Current {
            entry: Entry {
                number: 0,
                title: Text::new("track"),
                artist: None,
                album: None,
                duration: Some(Millis(0)),
            },
            position: Some(Position {
                time: Millis(60_000),
                is_moving: true,
            }),
            duration: Some(Millis(0)),
            source: SourceFormat::default(),
            cover: None,
        };
        let after = |current: &Current| current.position_after(Duration::from_secs(5));
        // Some media servers give zero for a length that they do not know.
        assert_eq!(after(&current), Some(Duration::from_secs(65)));
        current.duration = Some(Millis(62_000));
        assert_eq!(after(&current), Some(Duration::from_secs(62)));
    }

    fn ids(count: usize) -> Vec<ObjectId> {
        vec![ObjectId::root(); count]
    }

    fn words(words: &[&str]) -> Vec<String> {
        words.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_request_has_limits() {
        let add = |ids| {
            let mode = AddMode::Append;
            Ask::Add { ids, mode }.check().is_ok()
        };
        assert!(add(ids(1)));
        assert!(add(ids(MAX_IDS)));
        assert!(!add(ids(0)));
        assert!(!add(ids(MAX_IDS + 1)));
        assert!(!add(vec![ObjectId::root(), ObjectId::new("")]));

        let container = ObjectId::new("");
        assert!(Ask::List { container }.check().is_err());

        let search = |list: &[&str]| Ask::Search { words: words(list) }.check().is_ok();
        assert!(search(&["one", "two"]));
        assert!(!search(&[]));
        assert!(!search(&["", " "]));
        assert!(!search(&["a"; MAX_WORDS + 1]));
        assert!(!search(&["a".repeat(MAX_WORDS_LEN + 1).as_str()]));
    }

    #[test]
    fn a_position_moves_on_until_the_end() {
        let mut current = Current {
            entry: Entry {
                number: 0,
                title: Text::new("A Song"),
                artist: None,
                album: None,
                duration: None,
            },
            position: Some(Position {
                time: Millis(1500),
                is_moving: true,
            }),
            duration: Some(Millis(4000)),
            source: SourceFormat::default(),
            cover: None,
        };
        let after = |current: &Current, seconds| {
            let position = current.position_after(Duration::from_secs(seconds));
            position.map(|position| position.as_millis())
        };
        assert_eq!(after(&current, 2), Some(3500));
        assert_eq!(after(&current, 9), Some(4000));
        current.duration = None;
        assert_eq!(after(&current, 9), Some(10_500));
        current.position = current.position.map(|position| Position {
            is_moving: false,
            ..position
        });
        assert_eq!(after(&current, 9), Some(1500));
        current.position = None;
        assert_eq!(after(&current, 9), None);
    }

    #[test]
    fn a_time_survives_in_thousandths() {
        let time = Duration::from_micros(1_234_567);
        assert_eq!(Millis::from(time), Millis(1234));
        assert_eq!(Duration::from(Millis(1234)), Duration::from_millis(1234));
        assert_eq!(Millis::from(Duration::MAX), Millis(u64::MAX));
    }
}
