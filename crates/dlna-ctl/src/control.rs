//! The commands that a script or an agent sends to a program that runs, and
//! the replies. This part has no I/O. See `socket.rs`.
//!
//! A reply is plain text: one record on each line, and a tab between two
//! fields. No title contains one of them, because [`DisplayText`] removes both.
//!
//! [`DisplayText`]: dlna_ctl_core::protocol::DisplayText

use std::fmt::Display;
use std::time::{Duration, Instant};

use dlna_ctl_core::player::Command;
use dlna_ctl_core::queue::{Entry, EntryId};
use dlna_ctl_core::snapshot::{Playback, Snapshot};

use crate::text;

pub const HELP: &str = "\
Commands for a dlna-ctl that already runs:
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Status,
    Queue,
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
        Playback::Playing => "playing",
        Playback::Paused => "paused",
        Playback::Stopped => "stopped",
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
    let field = |text: &Option<_>| text.as_ref().map(ToString::to_string).unwrap_or_default();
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
    use crate::test_support::snapshot;
    use dlna_ctl_core::player::PlayerError;
    use dlna_ctl_core::protocol::DisplayText;
    use dlna_ctl_core::queue::{Queue, Track};
    use dlna_ctl_core::snapshot::{CurrentTrack, NextTrack, Position};
    use dlna_ctl_core::stream::Place;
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
        let mut item = crate::test_support::item("x");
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
