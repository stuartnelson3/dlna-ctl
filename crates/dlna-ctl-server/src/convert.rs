//! From the values of the player to the messages of the protocol, and back.
//! This part has no I/O.

use std::time::{Duration, Instant};

use dlna_ctl_core::controller::{self, AddError};
use dlna_ctl_core::player;
use dlna_ctl_core::protocol::{self as upnp, DisplayText};
use dlna_ctl_core::queue::{self, EntryId};
use dlna_ctl_core::snapshot::{self, CurrentTrack, Snapshot};
use dlna_ctl_core::stream::Place;
use dlna_ctl_protocol::{
    AddMode, Added, Coming, Command, Current, Entry, EntryRef, Failure, GapReason, Listing,
    MAX_TO_CLIENT, NextTrack, Object, ObjectId, Page, Playback, Position, SourceFormat, State,
    Text, Unplayable, encode,
};

use crate::text;

/// The rest of the message around the objects of a listing.
const AROUND_A_LISTING: usize = 1024;

/// `revision` is the number of the queue in `now`.
pub fn state(now: &Snapshot, revision: u64, time: Instant) -> State {
    State {
        queue: revision,
        playback: match now.playback {
            snapshot::Playback::Idle => Playback::Idle,
            snapshot::Playback::Starting => Playback::Starting,
            snapshot::Playback::Waiting => Playback::Waiting,
            snapshot::Playback::Playing => Playback::Playing,
            snapshot::Playback::Paused => Playback::Paused,
            snapshot::Playback::Stopped => Playback::Stopped,
            snapshot::Playback::OtherApp => Playback::OtherApp,
        },
        is_offline: now.is_offline,
        current: now.current.as_ref().map(|track| current(track, time)),
        queue_index: now.queue_index,
        coming: now
            .coming
            .as_ref()
            .map(|place| coming(place, now.seek_from)),
        next: match now.next {
            snapshot::NextTrack::Nothing => NextTrack::Nothing,
            snapshot::NextTrack::NoGap => NextTrack::NoGap,
            snapshot::NextTrack::Gap(reason) => NextTrack::Gap(match reason {
                snapshot::GapReason::OtherFormat => GapReason::OtherFormat,
                snapshot::GapReason::NotFlac => GapReason::NotFlac,
                snapshot::GapReason::ChangedTooLate => GapReason::ChangedTooLate,
            }),
        },
        volume: now.volume,
        amp_max_volume: now.amp_max_volume,
        error: now
            .error
            .as_ref()
            .map(|error| Text::new(&text::player_error(error))),
        adding: now.adding,
    }
}

fn current(track: &CurrentTrack, time: Instant) -> Current {
    let queue::Track { item, resource } = &*track.entry.track;
    let format = &resource.source_format;
    Current {
        entry: entry(&track.entry),
        position: track.position.map(|position| Position {
            time: position.estimate(time).into(),
            is_moving: position.is_moving,
        }),
        duration: track.duration.map(Into::into),
        source: SourceFormat {
            file_type: format.file_type.map(|file| Text::new(file.name())),
            bits_per_second: format.bits_per_second,
            sample_frequency_hz: format.sample_frequency_hz,
            bits_per_sample: format.bits_per_sample,
        },
        cover: item.cover.as_ref().map(|url| url.as_str().to_string()),
    }
}

fn coming(place: &Place, seek_from: Option<Duration>) -> Coming {
    Coming {
        entry: entry(&place.entry),
        position: place.position.into(),
        seek_from: seek_from.map(Into::into),
    }
}

pub fn entry(entry: &queue::Entry) -> Entry {
    let queue::Track { item, resource } = &*entry.track;
    Entry {
        number: entry.id.number(),
        title: title(&item.title),
        artist: item.artist.as_ref().map(title),
        album: item.album.as_ref().map(title),
        duration: resource.duration.map(Into::into),
    }
}

fn title(text: &DisplayText) -> Text {
    Text::title(text.as_str())
}

fn object(object: &upnp::Object) -> Object {
    match object {
        upnp::Object::Container(container) => Object::Container {
            id: ObjectId::new(container.id.as_str()),
            title: title(&container.title),
            artist: container.artist.as_ref().map(title),
            child_count: container.child_count,
        },
        upnp::Object::Item(item) => {
            let resource = item.resource.as_ref();
            Object::Track {
                id: ObjectId::new(item.id.as_str()),
                title: title(&item.title),
                artist: item.artist.as_ref().map(title),
                album: item.album.as_ref().map(title),
                duration: resource
                    .ok()
                    .and_then(|resource| resource.duration.map(Into::into)),
                unplayable: resource.err().map(|reason| match reason {
                    upnp::Unplayable::NoHttpResource => Unplayable::NoFile,
                    upnp::Unplayable::Url(_) => Unplayable::UnsafeAddress,
                }),
            }
        }
    }
}

pub fn page(page: &upnp::Page) -> Page {
    Page {
        objects: page.objects.iter().map(object).collect(),
        total: page.total,
    }
}

/// The objects that fit into one message.
pub fn listing(listing: &upnp::Listing) -> Listing {
    fitting(listing, MAX_TO_CLIENT - AROUND_A_LISTING)
}

fn fitting(listing: &upnp::Listing, limit: usize) -> Listing {
    let mut size = 0;
    let fits = |object: &Object| {
        // The line break counts for the comma.
        size += encode(object).map_or(limit, |line| line.len());
        size <= limit
    };
    let objects: Vec<Object> = listing
        .objects
        .iter()
        .map(object)
        .take_while(fits)
        .collect();
    let is_complete = listing.is_complete && objects.len() == listing.objects.len();
    Listing {
        objects,
        is_complete,
    }
}

pub fn added(added: controller::Added) -> Added {
    Added {
        tracks: added.tracks,
        left_out: added.left_out,
        is_full: added.is_full,
    }
}

pub fn add_mode(mode: AddMode) -> controller::AddMode {
    match mode {
        AddMode::Append => controller::AddMode::Append,
        AddMode::Next => controller::AddMode::Next,
        AddMode::Replace => controller::AddMode::Replace,
    }
}

pub fn failure(text: &str) -> Failure {
    Failure {
        text: Text::new(text),
        object: None,
    }
}

pub fn add_failure(error: &AddError) -> Failure {
    match error {
        AddError::Object(id, error) => Failure {
            text: Text::new(&text::library_error(error)),
            object: Some(ObjectId::new(id.as_str())),
        },
        AddError::NothingToAdd => {
            failure("there is no track to add. A container inside a container does not count")
        }
        AddError::Player(error) => failure(&text::player_error(error)),
    }
}

/// The command for the player, if its entry is still in the queue. `run` is
/// the name of this run.
pub fn command(command: &Command, run: &str, now: &Snapshot) -> Result<player::Command, Failure> {
    let entry = |wanted: &EntryRef| find(wanted, run, now);
    Ok(match command {
        Command::Play => player::Command::Play,
        Command::Pause => player::Command::Pause,
        Command::Toggle => player::Command::TogglePause,
        Command::Stop => player::Command::Stop,
        Command::Next => player::Command::Next,
        Command::Previous => player::Command::Previous,
        Command::Clear => player::Command::Clear,
        Command::SeekTo(time) => player::Command::SeekTo((*time).into()),
        Command::SeekForward(time) => player::Command::SeekForward((*time).into()),
        Command::SeekBack(time) => player::Command::SeekBack((*time).into()),
        Command::VolumeUp => player::Command::VolumeUp,
        Command::VolumeDown => player::Command::VolumeDown,
        Command::VolumeTowards(volume) => player::Command::VolumeTowards(*volume),
        Command::Jump(wanted) => player::Command::Jump(entry(wanted)?),
        Command::Remove(wanted) => player::Command::Remove(entry(wanted)?),
        Command::MoveUp(wanted) => player::Command::MoveUp(entry(wanted)?),
        Command::MoveDown(wanted) => player::Command::MoveDown(entry(wanted)?),
    })
}

fn find(wanted: &EntryRef, run: &str, now: &Snapshot) -> Result<EntryId, Failure> {
    if wanted.run != run {
        return Err(failure(
            "the player started again, and its queue has new numbers",
        ));
    }
    let number = wanted.entry;
    let mut ids = now.queue.iter().map(|entry| entry.id);
    ids.find(|id| id.number() == number)
        .ok_or_else(|| failure(&format!("the queue has no entry with the number {number}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{container, item, snapshot, unplayable_item};
    use dlna_ctl_core::library::LibraryError;
    use dlna_ctl_core::player::PlayerError;
    use dlna_ctl_protocol::{MAX_TITLE, Millis};

    const RUN: &str = "run";

    #[test]
    fn a_state_has_everything_that_a_client_shows() {
        let start = Instant::now();
        let mut now = snapshot(3);
        now.playback = snapshot::Playback::Playing;
        now.queue_index = Some(1);
        now.next = snapshot::NextTrack::Gap(snapshot::GapReason::NotFlac);
        now.error = Some(PlayerError::Offline);
        now.seek_from = Some(Duration::from_secs(9));
        now.current = Some(CurrentTrack {
            entry: now.queue[1].clone(),
            position: Some(snapshot::Position {
                reported: Duration::from_secs(5),
                at: start,
                is_moving: true,
            }),
            duration: Some(Duration::from_secs(200)),
        });
        now.coming = Some(Place {
            entry: now.queue[1].clone(),
            position: Duration::from_secs(39),
        });
        let state = state(&now, 7, start + Duration::from_millis(1500));
        assert_eq!(state.queue, 7);
        assert_eq!(state.playback, Playback::Playing);
        assert_eq!(state.next, NextTrack::Gap(GapReason::NotFlac));
        assert_eq!(
            state.error,
            Some(Text::new("The amplifier does not answer."))
        );
        assert_eq!((state.volume, state.amp_max_volume), (Some(24), Some(100)));
        let coming = state.coming.unwrap();
        assert_eq!(coming.position, Millis(39_000));
        assert_eq!(coming.seek_from, Some(Millis(9_000)));
        let current = state.current.unwrap();
        assert_eq!(current.entry, entry(&now.queue[1]));
        assert_eq!(current.entry.title.as_str(), "track 2");
        // The position is from the time of the message.
        let position = current.position.unwrap();
        assert_eq!((position.time, position.is_moving), (Millis(6500), true));
        assert_eq!(current.source.file_type, Some(Text::new("FLAC")));
        assert_eq!(current.cover.as_deref(), Some("http://10.0.0.1/cover"));
    }

    fn objects(count: usize) -> upnp::Listing {
        upnp::Listing {
            objects: (0..count).map(|_| container("An Album")).collect(),
            is_complete: true,
        }
    }

    #[test]
    fn each_object_keeps_its_id_and_its_reason() {
        let long = "long ".repeat(MAX_TITLE);
        let list = page(&upnp::Page {
            objects: vec![
                container("albums$1"),
                upnp::Object::Item(item(&long)),
                upnp::Object::Item(unplayable_item("broken")),
            ],
            total: Some(3),
        });
        assert_eq!(list.total, Some(3));
        let [
            Object::Container { id, .. },
            Object::Track {
                id: long_id,
                title,
                unplayable: None,
                ..
            },
            Object::Track { unplayable, .. },
        ] = list.objects.as_slice()
        else {
            panic!("{list:?}");
        };
        assert_eq!(id.as_str(), "albums$1");
        // Only the title gets shorter.
        assert_eq!(long_id.as_str(), long);
        assert_eq!(title.as_str().len(), MAX_TITLE);
        assert_eq!(*unplayable, Some(Unplayable::NoFile));
    }

    #[test]
    fn a_listing_that_does_not_fit_says_so() {
        let all = listing(&objects(100));
        assert_eq!((all.objects.len(), all.is_complete), (100, true));
        let one = encode(&all.objects[0]).unwrap().len();
        let some = fitting(&objects(100), one * 10 + 5);
        assert_eq!((some.objects.len(), some.is_complete), (10, false));
        let exact = fitting(&objects(10), one * 10);
        assert_eq!((exact.objects.len(), exact.is_complete), (10, true));
        // The limit of the core also counts.
        let mut cut = objects(1);
        cut.is_complete = false;
        assert!(!listing(&cut).is_complete);
    }

    #[test]
    fn a_command_finds_its_entry_only_in_this_run() {
        let now = snapshot(3);
        let of = |run: &str, entry| {
            let run = run.to_string();
            command(&Command::Remove(EntryRef { run, entry }), RUN, &now)
        };
        assert_eq!(of(RUN, 1), Ok(player::Command::Remove(now.queue[1].id)));
        let error = of(RUN, 9).unwrap_err();
        assert_eq!(
            error.text.as_str(),
            "the queue has no entry with the number 9"
        );
        let error = of("before", 1).unwrap_err();
        assert!(error.text.as_str().contains("started again"), "{error:?}");
    }

    #[test]
    fn a_failed_add_names_the_object() {
        let id = upnp::ObjectId::new("t$1");
        let error = add_failure(&AddError::Object(id, LibraryError::Closed));
        assert_eq!(error.object, Some(ObjectId::new("t$1")));
        assert_eq!(error.text.as_str(), "The player ended.");
    }
}
