//! The commands that a script or an agent sends to a program that runs, and
//! the replies. This part has no I/O. See `socket.rs`.
//!
//! A reply is plain text: one record on each line, and a tab between two
//! fields. No title contains one of them, because [`DisplayText`] removes both.
//!
//! [`DisplayText`]: dlna_ctl_core::protocol::DisplayText

use std::fmt::{Display, Write};
use std::time::{Duration, Instant};

use dlna_ctl_core::controller::{AddError, AddMode, Added};
use dlna_ctl_core::library::LibraryError;
use dlna_ctl_core::player::Command;
use dlna_ctl_core::protocol::{
    BrowseError, DisplayText, Fault, Listing, Object, ObjectId, SoapError,
};
use dlna_ctl_core::queue::{Entry, EntryId};
use dlna_ctl_core::snapshot::{Playback, Snapshot};

use crate::text;

pub const HELP: &str = "\
Commands for a dlna-ctl that already runs:
  list [ID]           Print what is in a container: kind, ID, title, artist,
                      album, and the time or the number of objects
  search WORD...      Find albums and tracks in the whole library, and print
                      them like list. Each word must be in the title, the
                      artist or the album
  add ID...           Add tracks and containers to the queue, in this order
  next ID...          Add them directly after the current track
  replace ID...       Replace the queue with them, and play
  status              Print what plays, the position and the volume
  queue               Print the queue: number, mark, title, artist, album, time
  play, pause, toggle, stop, skip, previous
  seek TIME           Go to a time such as 1:15. +30 and -10 go on from here
  volume N            Go down to N at once, or up towards it by at most 5
  volume +, volume -  One step
  jump N              Play the entry of the queue with this number
  remove N            Remove it
  up N, down N        Move it by one place
  clear               Clear the queue, and stop
";

/// The most IDs in one request.
const MAX_IDS: usize = 1000;
/// The most words and bytes of a search. A media server also has a limit.
const MAX_WORDS: usize = 10;
const MAX_WORDS_LEN: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Status,
    Queue,
    List(ObjectId),
    Search(Vec<String>),
    Add(Vec<ObjectId>, AddMode),
    Player(Action),
}

/// Something for the player. A number is that of an entry of the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// A command that needs no entry.
    Send(Command),
    Jump(u64),
    Remove(u64),
    Up(u64),
    Down(u64),
}

/// Reads the words of the command line.
pub fn parse(words: &[String]) -> Result<Request, String> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let action = match words.as_slice() {
        ["status"] => return Ok(Request::Status),
        ["queue"] => return Ok(Request::Queue),
        ["list"] => return Ok(Request::List(ObjectId::root())),
        ["list", id] => return Ok(Request::List(read_id(id)?)),
        ["list", ..] => return Err("list takes only one ID".to_string()),
        ["search", words @ ..] => return search(words),
        ["add", ids @ ..] => return add(ids, AddMode::Append),
        ["next", ids @ ..] => return add(ids, AddMode::Next),
        ["replace", ids @ ..] => return add(ids, AddMode::Replace),
        ["play"] => Action::Send(Command::Play),
        ["pause"] => Action::Send(Command::Pause),
        ["toggle"] => Action::Send(Command::TogglePause),
        ["stop"] => Action::Send(Command::Stop),
        ["skip"] => Action::Send(Command::Next),
        ["previous"] => Action::Send(Command::Previous),
        ["clear"] => Action::Send(Command::Clear),
        ["seek", place] => Action::Send(seek(place)?),
        ["volume", level] => Action::Send(volume(level)?),
        ["jump", number] => Action::Jump(entry_number(number)?),
        ["remove", number] => Action::Remove(entry_number(number)?),
        ["up", number] => Action::Up(entry_number(number)?),
        ["down", number] => Action::Down(entry_number(number)?),
        ["seek" | "volume" | "jump" | "remove" | "up" | "down", ..] => {
            return Err(format!("{} needs exactly one value", words[0]));
        }
        [
            "status" | "queue" | "play" | "pause" | "toggle" | "stop" | "skip" | "previous"
            | "clear",
            ..,
        ] => return Err(format!("{} takes no value", words[0])),
        [word, ..] => return Err(format!("{word:?} is not a command")),
        [] => return Err("there is no command".to_string()),
    };
    Ok(Request::Player(action))
}

fn search(words: &[&str]) -> Result<Request, String> {
    let length: usize = words.iter().map(|word| word.len()).sum();
    if words.iter().all(|word| word.trim().is_empty()) {
        return Err("there is no word to search for".to_string());
    }
    if words.len() > MAX_WORDS || length > MAX_WORDS_LEN {
        return Err(format!("a search has at most {MAX_WORDS} short words"));
    }
    let words = words.iter().map(ToString::to_string).collect();
    Ok(Request::Search(words))
}

fn add(ids: &[&str], mode: AddMode) -> Result<Request, String> {
    match ids.len() {
        0 => Err("there is no ID. The command list prints them".to_string()),
        1..=MAX_IDS => {
            let ids = ids.iter().map(|id| read_id(id)).collect::<Result<_, _>>()?;
            Ok(Request::Add(ids, mode))
        }
        _ => Err(format!("one command can add at most {MAX_IDS} IDs")),
    }
}

/// An ID with `%XX` for each byte that is not a letter, a digit, `.`, `_` or
/// `-`. The IDs of a real server contain `$`, and a shell would replace that
/// and the text after it.
pub fn write_id(id: &ObjectId) -> String {
    let mut text = String::new();
    for byte in id.as_str().bytes() {
        if byte.is_ascii_alphanumeric() || b"._-".contains(&byte) {
            text.push(char::from(byte));
        } else {
            // Writing to a `String` does not fail.
            let _ = write!(text, "%{byte:02X}");
        }
    }
    text
}

/// Any other character stands for itself.
pub fn read_id(text: &str) -> Result<ObjectId, String> {
    let wrong = || format!("{text:?} is not an ID from the command list");
    let mut parts = text.split('%');
    let mut bytes = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        let (code, rest) = part.split_at_checked(2).ok_or_else(wrong)?;
        // `from_str_radix` alone would also accept a plus sign.
        let is_code = code.bytes().all(|byte| byte.is_ascii_hexdigit());
        let byte = u8::from_str_radix(code, 16).ok().filter(|_| is_code);
        bytes.push(byte.ok_or_else(wrong)?);
        bytes.extend_from_slice(rest.as_bytes());
    }
    let id = String::from_utf8(bytes).map_err(|_| wrong())?;
    if id.is_empty() {
        return Err(wrong());
    }
    Ok(ObjectId::new(id))
}

fn seek(place: &str) -> Result<Command, String> {
    let time = |text| read_time(text).ok_or(format!("{place:?} is not a time such as 1:15"));
    if let Some(step) = place.strip_prefix('+') {
        time(step).map(Command::SeekForward)
    } else if let Some(step) = place.strip_prefix('-') {
        time(step).map(Command::SeekBack)
    } else {
        time(place).map(Command::SeekTo)
    }
}

/// `75`, `1:15` or `1:01:15`.
fn read_time(text: &str) -> Option<Duration> {
    let mut seconds = 0_u64;
    let parts: Vec<&str> = text.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    for (index, part) in parts.iter().enumerate() {
        let number: u64 = number(part)?;
        if index > 0 && number >= 60 {
            return None;
        }
        seconds = seconds.checked_mul(60)?.checked_add(number)?;
    }
    Some(Duration::from_secs(seconds))
}

/// Only digits. `parse` alone would also accept a plus sign.
fn number<T: std::str::FromStr>(text: &str) -> Option<T> {
    let is_number = text.bytes().all(|byte| byte.is_ascii_digit());
    is_number.then(|| text.parse().ok()).flatten()
}

fn volume(level: &str) -> Result<Command, String> {
    match level {
        "+" => Ok(Command::VolumeUp),
        "-" => Ok(Command::VolumeDown),
        // The player goes up only by a small step for each request.
        _ => number(level)
            .map(Command::VolumeTowards)
            .ok_or(format!("{level:?} is not a volume")),
    }
}

fn entry_number(text: &str) -> Result<u64, String> {
    number(text).ok_or(format!("{text:?} is not the number of an entry"))
}

/// The command for the player, if its entry is still in the queue.
pub fn command(action: Action, now: &Snapshot) -> Result<Command, String> {
    let entry = |number: u64| -> Result<EntryId, String> {
        let mut entries = now.queue.iter();
        let entry = entries.find(|entry| entry.id.number() == number);
        entry
            .map(|entry| entry.id)
            .ok_or(format!("the queue has no entry with the number {number}"))
    };
    Ok(match action {
        Action::Send(command) => command,
        Action::Jump(number) => Command::Jump(entry(number)?),
        Action::Remove(number) => Command::Remove(entry(number)?),
        Action::Up(number) => Command::MoveUp(entry(number)?),
        Action::Down(number) => Command::MoveDown(entry(number)?),
    })
}

/// One name and one value on each line. A value that nobody knows is left out.
pub fn status(now: &Snapshot, time: Instant) -> String {
    let mut lines = String::new();
    let mut line = |name: &str, value: Option<&dyn Display>| {
        if let Some(value) = value {
            lines += &format!("{name}\t{value}\n");
        }
    };
    line("state", Some(&playback(now.playback)));
    if now.is_offline {
        line("offline", Some(&"yes"));
    }
    if let Some(current) = &now.current {
        let position = current.position.map(|position| {
            let position = position.estimate(time);
            text::time(current.duration.map_or(position, |end| position.min(end)))
        });
        let duration = current.duration.map(text::time);
        let item = &current.entry.track.item;
        line("entry", Some(&current.entry.id.number()));
        line("title", Some(&item.title));
        line("artist", item.artist.as_ref().map(|text| text as _));
        line("album", item.album.as_ref().map(|text| text as _));
        line("position", position.as_ref().map(|text| text as _));
        line("duration", duration.as_ref().map(|text| text as _));
        let source = text::source_format(&current.entry.track.resource.source_format);
        line("source", source.as_ref().map(|text| text as _));
    }
    if let Some(place) = &now.coming {
        line("soon-entry", Some(&place.entry.id.number()));
        line("soon-title", Some(&place.entry.track.item.title));
        line("soon-position", Some(&text::time(place.position)));
    }
    line(
        "next",
        text::follows(now.next).as_ref().map(|text| text as _),
    );
    line("volume", now.volume.as_ref().map(|volume| volume as _));
    if now.adding > 0 {
        line("adding", Some(&now.adding));
    }
    let error = now.error.as_ref().map(text::player_error);
    line("error", error.as_ref().map(|text| text as _));
    lines
}

fn playback(playback: Playback) -> &'static str {
    match playback {
        Playback::Idle => "idle",
        Playback::OtherApp => "other-app",
        Playback::Starting => "starting",
        Playback::Waiting => "waiting",
        Playback::Playing => "playing",
        Playback::Paused => "paused",
        Playback::Stopped => "stopped",
    }
}

/// Kind, ID, title, artist, album, and the time or the number of objects. The
/// kind is `container`, `track`, or `unplayable` for a track that the amp
/// cannot get.
pub fn listing(listing: &Listing) -> String {
    let mut lines: String = listing.objects.iter().map(object_line).collect();
    if !listing.is_complete {
        lines += "incomplete\t\tThere is more, but the list has a limit.\t\t\t\n";
    }
    lines
}

fn object_line(object: &Object) -> String {
    let (kind, id, title, artist, album, size) = match object {
        Object::Container(container) => (
            "container",
            &container.id,
            &container.title,
            &container.artist,
            &None,
            container.child_count.map(|count| count.to_string()),
        ),
        Object::Item(item) => {
            let resource = item.resource.as_ref().ok();
            let time = resource.and_then(|resource| resource.duration);
            (
                resource.map_or("unplayable", |_| "track"),
                &item.id,
                &item.title,
                &item.artist,
                &item.album,
                time.map(text::time),
            )
        }
    };
    format!(
        "{kind}\t{}\t{title}\t{}\t{}\t{}\n",
        write_id(id),
        field(artist),
        field(album),
        size.unwrap_or_default()
    )
}

fn field(text: &Option<DisplayText>) -> &str {
    text.as_ref().map_or("", DisplayText::as_str)
}

pub fn search_error(error: &LibraryError) -> String {
    match error {
        // "Invalid action", or "optional action not implemented".
        LibraryError::Browse(BrowseError::Soap(SoapError::Fault(Fault {
            code: Some(401 | 602),
            ..
        }))) => "This media server cannot search.".to_string(),
        error => text::library_error(error),
    }
}

pub fn added(added: &Added) -> String {
    let mut lines = format!("added\t{}\n", added.tracks);
    if added.left_out > 0 {
        lines += &format!("left-out\t{}\n", added.left_out);
    }
    if added.is_full {
        lines += "queue-full\tyes\n";
    }
    lines
}

pub fn add_error(error: &AddError) -> String {
    match error {
        AddError::Object(id, error) => {
            format!("{}: {}", write_id(id), text::library_error(error))
        }
        AddError::NothingToAdd => {
            "there is no track to add. A container inside a container does not count".to_string()
        }
        AddError::Player(error) => text::player_error(error),
    }
}

/// Number, mark, title, artist, album and time. The mark is `now`, `soon` or
/// nothing.
pub fn queue(now: &Snapshot) -> String {
    let coming = now.coming.as_ref().map(|place| place.entry.id);
    let rows = now.queue.iter().enumerate().map(|(index, entry)| {
        let mark = if now.queue_index == Some(index) {
            "now"
        } else if coming == Some(entry.id) {
            "soon"
        } else {
            ""
        };
        entry_line(entry, mark)
    });
    rows.collect()
}

fn entry_line(entry: &Entry, mark: &str) -> String {
    let item = &entry.track.item;
    let time = entry.track.resource.duration.map(text::time);
    format!(
        "{}\t{mark}\t{}\t{}\t{}\t{}\n",
        entry.id.number(),
        item.title,
        field(&item.artist),
        field(&item.album),
        time.unwrap_or_default()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{album, container, item, snapshot, unplayable_item};
    use dlna_ctl_core::player::PlayerError;
    use dlna_ctl_core::queue::{Queue, Track};
    use dlna_ctl_core::snapshot::{CurrentTrack, NextTrack, Position};
    use dlna_ctl_core::stream::Place;
    use proptest::prelude::*;
    use std::sync::Arc;

    const fn seconds(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn read(line: &str) -> Result<Request, String> {
        let words: Vec<String> = line.split(' ').map(str::to_string).collect();
        parse(&words)
    }

    #[test]
    fn every_command_is_read() {
        assert_eq!(read("status"), Ok(Request::Status));
        assert_eq!(read("queue"), Ok(Request::Queue));
        for (line, command) in [
            ("play", Command::Play),
            ("pause", Command::Pause),
            ("toggle", Command::TogglePause),
            ("stop", Command::Stop),
            ("skip", Command::Next),
            ("previous", Command::Previous),
            ("clear", Command::Clear),
            ("seek +30", Command::SeekForward(seconds(30))),
            ("seek -1:10", Command::SeekBack(seconds(70))),
            ("seek 75", Command::SeekTo(seconds(75))),
            ("seek 1:15", Command::SeekTo(seconds(75))),
            ("seek 1:01:15", Command::SeekTo(seconds(3675))),
            ("volume +", Command::VolumeUp),
            ("volume -", Command::VolumeDown),
            ("volume 30", Command::VolumeTowards(30)),
        ] {
            let expected = Request::Player(Action::Send(command));
            assert_eq!(read(line), Ok(expected), "{line}");
        }
        for (line, action) in [
            ("jump 3", Action::Jump(3)),
            ("remove 0", Action::Remove(0)),
            ("up 12", Action::Up(12)),
            ("down 12", Action::Down(12)),
        ] {
            assert_eq!(read(line), Ok(Request::Player(action)), "{line}");
        }
    }

    #[test]
    fn a_wrong_command_is_refused() {
        for line in [
            "",
            "quit",
            "Status",
            "status now",
            "play 3",
            "clear all",
            "seek",
            "seek ",
            "seek +",
            "seek ++3",
            "seek 1:60",
            "seek 1:",
            "seek 1:2:3:4",
            "seek 99999999999999999999",
            "seek 9999999999999999999:00",
            "seek 1 2",
            "volume",
            "volume +5",
            "volume -5",
            "volume 70000",
            "volume loud",
            "jump",
            "jump +1",
            "jump -1",
            "jump one",
            "remove 1 2",
        ] {
            assert!(read(line).is_err(), "{line:?}");
        }
        assert!(parse(&[]).is_err());
    }

    #[test]
    fn tracks_and_containers_are_added_by_their_ids() {
        let ids = |ids: &[&str]| ids.iter().map(|id| ObjectId::new(*id)).collect();
        for (line, expected) in [
            ("list", Request::List(ObjectId::root())),
            (
                "list albums%24a%201",
                Request::List(ObjectId::new("albums$a 1")),
            ),
            // A user can also type an ID as it is.
            ("list albums$a", Request::List(ObjectId::new("albums$a"))),
            ("add a", Request::Add(ids(&["a"]), AddMode::Append)),
            ("next b a", Request::Add(ids(&["b", "a"]), AddMode::Next)),
            ("replace -x", Request::Add(ids(&["-x"]), AddMode::Replace)),
        ] {
            assert_eq!(read(line), Ok(expected), "{line}");
        }
        for line in [
            "list a b", "list ", "add", "next", "replace", "add a  b", "add %", "add %2",
            "add %+1", "add %zz", "add %é", "add %FF", "add a %",
        ] {
            assert!(read(line).is_err(), "{line}");
        }
        assert!(read(&format!("add{}", " a".repeat(MAX_IDS))).is_ok());
        assert!(read(&format!("add{}", " a".repeat(MAX_IDS + 1))).is_err());
    }

    proptest! {
        #[test]
        fn every_id_survives_the_way_out_and_back(id in ".{1,40}") {
            let id = ObjectId::new(id);
            let text = write_id(&id);
            prop_assert!(text.bytes().all(|b| b.is_ascii_alphanumeric() || b"%._-".contains(&b)));
            prop_assert_eq!(read_id(&text), Ok(id));
        }

        #[test]
        fn no_text_stops_the_reader(words in proptest::collection::vec(".*", 0..4)) {
            let _ = parse(&words);
        }
    }

    #[test]
    fn a_list_has_one_line_for_each_object() {
        let mut list = Listing {
            objects: vec![
                container("Albums $1"),
                album("Blue", "Ann"),
                Object::Item(item("One")),
                Object::Item(unplayable_item("Two")),
            ],
            is_complete: true,
        };
        let expected = "\
container\tAlbums%20%241\tAlbums $1\t\t\t12
container\tBlue\tBlue\tAnn\t\t12
track\tOne\tOne\tThe Artist\tThe Album\t3:20
unplayable\tTwo\tTwo\tThe Artist\tThe Album\t
";
        assert_eq!(listing(&list), expected);
        list.is_complete = false;
        let last = listing(&list).lines().last().unwrap().to_string();
        assert!(last.starts_with("incomplete\t"));
        assert_eq!(last.matches('\t').count(), 5);
    }

    #[test]
    fn a_search_has_some_short_words() {
        let words = |words: &[&str]| words.iter().map(ToString::to_string).collect();
        let expected = Request::Search(words(&["low", "tide"]));
        assert_eq!(read("search low tide"), Ok(expected));
        let phrase = parse(&words(&["search", "low tide"]));
        assert_eq!(phrase, Ok(Request::Search(words(&["low tide"]))));
        for line in ["search", "search ", &format!("search {}", "a".repeat(301))] {
            assert!(read(line).is_err(), "{line}");
        }
        assert!(read(&format!("search{}", " a".repeat(MAX_WORDS + 1))).is_err());
    }

    #[test]
    fn a_server_without_a_search_says_so() {
        let fault = |code| {
            let description = DisplayText::new("No");
            let fault = SoapError::Fault(Fault { code, description });
            search_error(&LibraryError::Browse(BrowseError::Soap(fault)))
        };
        assert_eq!(fault(Some(401)), "This media server cannot search.");
        assert_eq!(fault(Some(602)), "This media server cannot search.");
        assert_eq!(fault(Some(708)), "The media server says: No");
    }

    #[test]
    fn the_result_of_an_add_is_described() {
        let mut result = Added {
            tracks: 12,
            left_out: 0,
            is_full: false,
        };
        assert_eq!(added(&result), "added\t12\n");
        result.left_out = 1;
        result.is_full = true;
        assert_eq!(added(&result), "added\t12\nleft-out\t1\nqueue-full\tyes\n");
        let error = AddError::Object(ObjectId::new("a$b"), LibraryError::Closed);
        assert_eq!(add_error(&error), "a%24b: The player ended.");
    }

    #[test]
    fn a_number_names_an_entry_of_the_queue() {
        let now = snapshot(3);
        let id = now.queue[1].id;
        for (action, expected) in [
            (Action::Jump(1), Command::Jump(id)),
            (Action::Remove(1), Command::Remove(id)),
            (Action::Up(1), Command::MoveUp(id)),
            (Action::Down(1), Command::MoveDown(id)),
        ] {
            assert_eq!(command(action, &now), Ok(expected));
        }
        assert!(command(Action::Remove(3), &now).is_err());
        assert!(command(Action::Send(Command::Clear), &now).is_ok());
    }

    #[test]
    fn the_status_says_what_plays_and_what_comes() {
        let time = Instant::now();
        let mut now = snapshot(3);
        now.volume = None;
        assert_eq!(status(&now, time), "state\tidle\n");

        now.playback = Playback::Playing;
        now.volume = Some(20);
        now.current = Some(CurrentTrack {
            entry: now.queue[0].clone(),
            position: Some(Position {
                reported: seconds(60),
                at: time,
                is_moving: true,
            }),
            duration: Some(seconds(200)),
        });
        now.coming = Some(Place {
            entry: now.queue[1].clone(),
            position: seconds(5),
        });
        now.next = NextTrack::NoGap;
        now.adding = 1;
        now.is_offline = true;
        now.error = Some(PlayerError::QueueFull);
        let expected = "\
state\tplaying
offline\tyes
entry\t0
title\ttrack 1
artist\tThe Artist
album\tThe Album
position\t1:15
duration\t3:20
source\tFLAC 24-bit / 192 kHz, 5204 kbps
soon-entry\t1
soon-title\ttrack 2
soon-position\t0:05
next\tno gap
volume\t20
adding\t1
error\tThe queue is full. Some tracks were left out.
";
        assert_eq!(status(&now, time + seconds(15)), expected);
        // An estimate does not go past the end.
        let late = status(&now, time + seconds(900));
        assert!(late.contains("position\t3:20\n"));
    }

    #[test]
    fn the_queue_has_one_line_for_each_entry() {
        let mut now = snapshot(3);
        now.queue_index = Some(1);
        now.coming = Some(Place {
            entry: now.queue[2].clone(),
            position: Duration::ZERO,
        });
        let expected = "\
0\t\ttrack 1\tThe Artist\tThe Album\t3:20
1\tnow\ttrack 2\tThe Artist\tThe Album\t3:20
2\tsoon\ttrack 3\tThe Artist\tThe Album\t3:20
";
        assert_eq!(queue(&now), expected);
        assert_eq!(queue(&snapshot(0)), "");
    }

    #[test]
    fn a_title_cannot_add_a_field_or_a_line() {
        let mut item = item("x");
        item.title = DisplayText::new("a\tb\nvolume\t99\r\u{2028}c");
        item.artist = None;
        let mut queue_of_one = Queue::default();
        queue_of_one.add(vec![Track::new(item).unwrap()]);
        let mut now = snapshot(0);
        now.queue = Arc::clone(queue_of_one.entries());
        let text = queue(&now);
        assert_eq!(text.lines().count(), 1);
        assert_eq!(text.matches('\t').count(), 5);
        assert!(text.contains("\t\tThe Album\t"), "{text:?}");
    }
}
