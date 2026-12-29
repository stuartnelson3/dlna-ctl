//! Each message survives the way out and back, and the largest one fits.

use std::net::Ipv4Addr;

use dlna_ctl_protocol::{
    AddMode, Added, Answer, Ask, ClientHello, Coming, Command, Current, Entry, EntryRef, Failure,
    GapReason, Listing, MAX_TITLE, MAX_TO_CLIENT, Millis, NextTrack, Object, ObjectId, PROTOCOL,
    Page, Playback, PlayerHello, Position, Queue, Reply, Request, SourceFormat, State, Text,
    ToClient, ToPlayer, Unplayable, decode, encode,
};
use proptest::collection::vec;
use proptest::option;
use proptest::prelude::*;
use proptest::sample::select;

/// The most entries of a queue, in `dlna-ctl-core`.
const FULL_QUEUE: u64 = 10_000;

fn text() -> impl Strategy<Value = Text> {
    any::<String>().prop_map(|text| Text::new(&text))
}

fn id() -> impl Strategy<Value = ObjectId> {
    any::<String>().prop_map(ObjectId::new)
}

fn millis() -> impl Strategy<Value = Millis> {
    any::<u64>().prop_map(Millis)
}

fn command() -> impl Strategy<Value = Command> {
    let entry = || (any::<String>(), any::<u64>()).prop_map(|(run, entry)| EntryRef { run, entry });
    prop_oneof![
        select(vec![
            Command::Play,
            Command::Pause,
            Command::Toggle,
            Command::Stop,
            Command::Next,
            Command::Previous,
            Command::Clear,
            Command::VolumeUp,
            Command::VolumeDown,
        ]),
        any::<u16>().prop_map(Command::VolumeTowards),
        millis().prop_map(Command::SeekTo),
        millis().prop_map(Command::SeekForward),
        millis().prop_map(Command::SeekBack),
        entry().prop_map(Command::Jump),
        entry().prop_map(Command::Remove),
        entry().prop_map(Command::MoveUp),
        entry().prop_map(Command::MoveDown),
    ]
}

fn ask() -> impl Strategy<Value = Ask> {
    let mode = select(vec![AddMode::Append, AddMode::Next, AddMode::Replace]);
    prop_oneof![
        command().prop_map(Ask::Command),
        (vec(id(), 0..5), mode).prop_map(|(ids, mode)| Ask::Add { ids, mode }),
        (id(), any::<u32>()).prop_map(|(container, start)| Ask::Browse { container, start }),
        id().prop_map(|container| Ask::List { container }),
        vec(any::<String>(), 0..5).prop_map(|words| Ask::Search { words }),
        Just(Ask::State),
        Just(Ask::Watch),
    ]
}

fn to_player() -> impl Strategy<Value = ToPlayer> {
    let hello = (any::<u32>(), text())
        .prop_map(|(protocol, version)| ToPlayer::Hello(ClientHello { protocol, version }));
    let request =
        (any::<u64>(), ask()).prop_map(|(number, ask)| ToPlayer::Request(Request { number, ask }));
    prop_oneof![hello, request]
}

fn entry() -> impl Strategy<Value = Entry> {
    let texts = (text(), option::of(text()), option::of(text()));
    (any::<u64>(), texts, option::of(millis())).prop_map(
        |(number, (title, artist, album), duration)| Entry {
            number,
            title,
            artist,
            album,
            duration,
        },
    )
}

fn current() -> impl Strategy<Value = Current> {
    let position =
        (millis(), any::<bool>()).prop_map(|(time, is_moving)| Position { time, is_moving });
    let number = || option::of(any::<u32>());
    let source = (
        option::of(text()),
        option::of(any::<u64>()),
        number(),
        number(),
    )
        .prop_map(
            |(file_type, bits_per_second, sample_frequency_hz, bits_per_sample)| SourceFormat {
                file_type,
                bits_per_second,
                sample_frequency_hz,
                bits_per_sample,
            },
        );
    let cover = option::of(any::<String>());
    let times = (option::of(position), option::of(millis()));
    (entry(), times, source, cover).prop_map(|(entry, (position, duration), source, cover)| {
        Current {
            entry,
            position,
            duration,
            source,
            cover,
        }
    })
}

fn state() -> impl Strategy<Value = State> {
    let playback = select(vec![
        Playback::Idle,
        Playback::Starting,
        Playback::Waiting,
        Playback::Playing,
        Playback::Paused,
        Playback::Stopped,
        Playback::OtherApp,
    ]);
    let next = select(vec![
        NextTrack::Nothing,
        NextTrack::NoGap,
        NextTrack::Gap(GapReason::OtherFormat),
        NextTrack::Gap(GapReason::NotFlac),
        NextTrack::Gap(GapReason::ChangedTooLate),
    ]);
    let coming =
        (entry(), millis(), option::of(millis())).prop_map(|(entry, position, seek_from)| Coming {
            entry,
            position,
            seek_from,
        });
    let numbers = (any::<u64>(), option::of(any::<usize>()), any::<usize>());
    let volumes = (option::of(any::<u16>()), option::of(any::<u16>()));
    let tracks = (option::of(current()), option::of(coming), next);
    let rest = (playback, any::<bool>(), option::of(text()));
    (numbers, volumes, tracks, rest).prop_map(
        |(
            (queue, queue_index, adding),
            (volume, amp_max_volume),
            (current, coming, next),
            (playback, is_offline, error),
        )| State {
            queue,
            playback,
            is_offline,
            current,
            queue_index,
            coming,
            next,
            volume,
            amp_max_volume,
            error,
            adding,
        },
    )
}

fn object() -> impl Strategy<Value = Object> {
    let container = (id(), text(), option::of(text()), option::of(any::<u32>())).prop_map(
        |(id, title, artist, child_count)| Object::Container {
            id,
            title,
            artist,
            child_count,
        },
    );
    let reason = option::of(select(vec![Unplayable::NoFile, Unplayable::UnsafeAddress]));
    let track = (id(), entry(), reason).prop_map(|(id, entry, unplayable)| Object::Track {
        id,
        title: entry.title,
        artist: entry.artist,
        album: entry.album,
        duration: entry.duration,
        unplayable,
    });
    prop_oneof![container, track]
}

fn answer() -> impl Strategy<Value = Answer> {
    let added = (any::<usize>(), any::<usize>(), any::<bool>());
    prop_oneof![
        state().prop_map(|state| Answer::State(Box::new(state))),
        added.prop_map(|(tracks, left_out, is_full)| Answer::Added(Added {
            tracks,
            left_out,
            is_full
        })),
        (vec(object(), 0..5), option::of(any::<u32>()))
            .prop_map(|(objects, total)| Answer::Page(Page { objects, total })),
        (vec(object(), 0..5), any::<bool>()).prop_map(|(objects, is_complete)| {
            Answer::Listing(Listing {
                objects,
                is_complete,
            })
        }),
        (text(), option::of(id()))
            .prop_map(|(text, object)| Answer::Failed(Failure { text, object })),
    ]
}

fn to_client() -> impl Strategy<Value = ToClient> {
    let hello = (any::<u32>(), text(), any::<String>(), any::<[u8; 4]>()).prop_map(
        |(protocol, version, run, address)| {
            ToClient::Hello(PlayerHello {
                protocol,
                version,
                run,
                media_server: Ipv4Addr::from(address),
            })
        },
    );
    prop_oneof![
        hello,
        text().prop_map(ToClient::Refused),
        (any::<u64>(), answer())
            .prop_map(|(number, answer)| ToClient::Reply(Reply { number, answer })),
        (any::<u64>(), vec(entry(), 0..5))
            .prop_map(|(revision, entries)| ToClient::Queue(Queue { revision, entries })),
        state().prop_map(|state| ToClient::State(Box::new(state))),
    ]
}

/// One line, with one line break at its end.
fn is_one_line(line: &[u8]) -> bool {
    line.iter().position(|byte| *byte == b'\n') == Some(line.len() - 1)
}

proptest! {
    #[test]
    fn a_message_to_the_player_survives(message in to_player()) {
        let line = encode(&message).unwrap();
        prop_assert!(is_one_line(&line));
        prop_assert_eq!(decode::<ToPlayer>(&line).unwrap(), message);
    }

    #[test]
    fn a_message_to_a_client_survives(message in to_client()) {
        let line = encode(&message).unwrap();
        prop_assert!(is_one_line(&line));
        prop_assert_eq!(decode::<ToClient>(&line).unwrap(), message);
    }
}

#[test]
fn the_messages_look_like_the_documents() {
    let request = |ask| {
        let line = encode(&ToPlayer::Request(Request { number: 1, ask })).unwrap();
        String::from_utf8(line).unwrap()
    };
    assert_eq!(
        request(Ask::Command(Command::Play)),
        "{\"request\":{\"number\":1,\"ask\":{\"command\":\"play\"}}}\n"
    );
    assert_eq!(
        request(Ask::Command(Command::SeekForward(Millis(30_000)))),
        "{\"request\":{\"number\":1,\"ask\":{\"command\":{\"seek_forward\":30000}}}}\n"
    );
    let ids = vec![ObjectId::new("albums$1")];
    let mode = AddMode::Next;
    assert_eq!(
        request(Ask::Add { ids, mode }),
        "{\"request\":{\"number\":1,\"ask\":{\"add\":{\"ids\":[\"albums$1\"],\"mode\":\"next\"}}}}\n"
    );
    let hello = ToClient::Hello(PlayerHello {
        protocol: PROTOCOL,
        version: Text::new("0.5.0"),
        run: "9f2c".to_string(),
        media_server: Ipv4Addr::new(192, 168, 1, 10),
    });
    assert_eq!(
        String::from_utf8(encode(&hello).unwrap()).unwrap(),
        "{\"hello\":{\"protocol\":1,\"version\":\"0.5.0\",\"run\":\"9f2c\",\
         \"media_server\":\"192.168.1.10\"}}\n"
    );
}

#[test]
fn a_full_queue_with_the_longest_texts_fits() {
    // JSON writes a backslash as two bytes. No other character that is left in
    // a text grows more.
    let longest = Text::title(&"\\".repeat(2 * MAX_TITLE));
    let entry = |number| Entry {
        number,
        title: longest.clone(),
        artist: Some(longest.clone()),
        album: Some(longest.clone()),
        duration: Some(Millis(u64::MAX)),
    };
    let first = u64::MAX - FULL_QUEUE;
    let queue = ToClient::Queue(Queue {
        revision: u64::MAX,
        entries: (first..u64::MAX).map(entry).collect(),
    });
    let line = encode(&queue).unwrap();
    assert!(line.len() <= MAX_TO_CLIENT, "{}", line.len());
}
