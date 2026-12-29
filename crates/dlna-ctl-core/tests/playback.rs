//! The whole player with a fake media server and a fake renderer.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use dlna_ctl_core::config::Config;
use dlna_ctl_core::controller::{AddError, AddMode, Added, Controller, Handle};
use dlna_ctl_core::library::LibraryError;
use dlna_ctl_core::player::{Command, PlayerError, StopResult};
use dlna_ctl_core::queue::{Cursor, Track};
use dlna_ctl_core::saved::{RestoreError, Restored, SavedQueue};
use dlna_ctl_core::snapshot::{GapReason, NextTrack, Playback, Snapshot};
use dlna_ctl_upnp::address::{AddressPolicy, HttpUrl};
use dlna_ctl_upnp::didl::{Object, ObjectId};
use support::flac::{BLOCK, file, file_at, loud, numbers, other};
use support::{Fakes, File, Files, Mode};

struct Player {
    fakes: Fakes,
    controller: Option<Controller>,
    handle: Handle,
}

impl Player {
    fn new(files: Vec<File>, mode: Mode) -> Self {
        Self::on(Fakes::start(files, mode))
    }

    fn on(fakes: Fakes) -> Self {
        let settings = Config::default()
            .check(AddressPolicy::PrivateLanAndLoopback)
            .unwrap();
        let controller =
            Controller::spawn(fakes.server.clone(), fakes.renderer.clone(), &settings).unwrap();
        Self {
            fakes,
            handle: controller.handle(),
            controller: Some(controller),
        }
    }

    /// Plays all files, and waits for the first sound.
    fn playing(files: Vec<File>, mode: Mode) -> Self {
        let player = Self::new(files, mode);
        player.play_album();
        player.wait("the music", |now| now.playback == Playback::Playing);
        player
    }

    fn play_album(&self) {
        let album = ObjectId::new("album");
        self.handle.add_container(album, AddMode::Replace);
    }

    fn wait(&self, what: &str, is_true: impl Fn(&Snapshot) -> bool) -> Arc<Snapshot> {
        let start = Instant::now();
        loop {
            let snapshot = self.handle.snapshot();
            if is_true(&snapshot) {
                return snapshot;
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "{what}: {:?} {:?} {:?}, the amp got {:?}",
                snapshot.playback,
                Self::title(&snapshot),
                snapshot.error,
                self.commands()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn title(snapshot: &Snapshot) -> &str {
        let current = snapshot.current.as_ref();
        current.map_or("", |current| current.entry.track.item.title.as_str())
    }

    fn frames(&self) -> Vec<u16> {
        self.fakes.amp.lock().frames.clone()
    }

    fn commands(&self) -> Vec<String> {
        self.fakes.amp.lock().commands.clone()
    }

    fn quit(&mut self) -> StopResult {
        self.controller.take().unwrap().shutdown()
    }
}

/// Three seconds of music in two short tracks.
fn two_tracks() -> Vec<File> {
    vec![file("one", 1, 20), file("two", 2, 15)]
}

fn plays_an_album(mode: Mode) {
    let mut player = Player::playing(two_tracks(), mode);
    if mode != Mode::NoPosition {
        let now = player.wait("the second track", |now| Player::title(now) == "two");
        assert_eq!(now.queue_index, Some(1));
    }
    player.wait("the end", |now| now.playback == Playback::Idle);
    let expected: Vec<u16> = numbers(1, 20).chain(numbers(2, 15)).collect();
    assert_eq!(player.frames(), expected);
    assert!(!player.fakes.amp.lock().has_waited);
    // Nothing goes to the amp at the change of the track.
    let mut commands = player.commands();
    commands.retain(|command| command != "Stop");
    assert_eq!(commands, ["SetAVTransportURI", "Play"]);
    // The `Stop` after a stream that never says `STOPPED` can still be on its
    // way.
    assert_ne!(player.quit(), StopResult::NotConfirmed);
}

#[test]
fn an_album_plays_as_one_stream() {
    plays_an_album(Mode::Normal);
}

#[test]
fn an_album_plays_on_an_amp_like_the_sa2() {
    plays_an_album(Mode::LikeSa2);
}

#[test]
fn an_album_plays_on_an_amp_without_a_position() {
    plays_an_album(Mode::NoPosition);
}

#[test]
fn the_amp_gets_only_some_seconds_of_loud_music() {
    let mut player = Player::playing(vec![loud("one", 1, 200)], Mode::LikeSa2);
    std::thread::sleep(Duration::from_secs(4));
    {
        let amp = player.fakes.amp.lock();
        assert!(!amp.has_waited);
        assert!(
            amp.most_ahead < Duration::from_secs(7),
            "{amp:?}",
            amp = amp.most_ahead
        );
    }
    assert_eq!(player.quit(), StopResult::Stopped);
}

#[test]
fn tracks_that_do_not_match_play_one_after_the_other() {
    let files = vec![
        file("one", 1, 20),
        file_at("two", 2, 30, 96_000),
        other("three"),
        file("four", 4, 15),
    ];
    let mut player = Player::playing(files, Mode::LikeSa2);
    player.wait("the reason of the gap", |now| {
        now.next == NextTrack::Gap(GapReason::OtherFormat)
    });
    let now = player.wait("two", |now| Player::title(now) == "two");
    assert_eq!(now.next, NextTrack::Gap(GapReason::NotFlac));
    player.wait("three", |now| Player::title(now) == "three");
    player.wait("four", |now| Player::title(now) == "four");
    player.wait("the end", |now| now.playback == Playback::Idle);
    assert_eq!(player.frames(), numbers(4, 15).collect::<Vec<_>>());
    player.quit();
}

#[test]
fn a_joined_stream_goes_on_after_a_pause() {
    let mut player = Player::playing(vec![file("one", 1, 60)], Mode::LikeSa2);
    player.wait("two seconds", |now| {
        let position = now.current.as_ref().and_then(|track| track.position);
        position.is_some_and(|position| position.reported >= Duration::from_secs(2))
    });
    player.handle.send(Command::TogglePause);
    let now = player.wait("the pause", |now| now.playback == Playback::Paused);
    let position = now.current.as_ref().unwrap().position.unwrap().reported;
    std::thread::sleep(Duration::from_millis(500));
    player.handle.send(Command::TogglePause);
    player.wait("the music", |now| now.playback == Playback::Playing);
    std::thread::sleep(Duration::from_millis(500));
    // The stream starts with the next whole frame.
    let first_frame = (position.as_millis() * 44_100).div_ceil(1000 * u128::from(BLOCK));
    let first_frame = 0x0100 + u16::try_from(first_frame).unwrap();
    assert_eq!(player.frames().first(), Some(&first_frame));
    assert_eq!(player.quit(), StopResult::Stopped);
}

#[test]
fn a_direct_track_uses_the_commands_of_the_amp() {
    let mut player = Player::playing(vec![other("one")], Mode::Normal);
    player.handle.send(Command::Pause);
    player.wait("the pause", |now| now.playback == Playback::Paused);
    player.handle.send(Command::SeekTo(Duration::from_secs(1)));
    std::thread::sleep(Duration::from_millis(300));
    player.handle.send(Command::Play);
    player.wait("the music", |now| now.playback == Playback::Playing);
    // The screen shows the wish at once, and the amp gets it a little later.
    let is_sent = || player.commands().last().is_some_and(|last| last == "Play");
    player.wait("the last command", |_| is_sent());
    let commands = player.commands();
    assert_eq!(
        commands,
        [
            "SetAVTransportURI",
            "Play",
            "Pause",
            "Seek 00:00:01",
            "Play"
        ]
    );
    assert_eq!(player.quit(), StopResult::Stopped);
}

#[test]
fn a_skip_and_a_seek_stay_in_the_stream() {
    let files = vec![loud("one", 1, 250), loud("two", 2, 250)];
    let mut player = Player::playing(files, Mode::LikeSa2);
    player.handle.send(Command::Next);
    let now = player.wait("the change", |now| now.coming.is_some());
    assert_eq!(Player::title(&now), "one");
    let now = player.wait("two", |now| Player::title(now) == "two");
    assert_eq!((now.coming.clone(), now.queue_index), (None, Some(1)));

    let ten = Duration::from_secs(10);
    player.handle.send(Command::SeekTo(ten));
    player.wait("the new position", |now| {
        let position = now.current.as_ref().and_then(|track| track.position);
        now.coming.is_none() && position.is_some_and(|position| position.reported >= ten)
    });
    // One request for the music, and no silence.
    assert_eq!(player.commands(), ["SetAVTransportURI", "Play"]);
    assert!(!player.fakes.amp.lock().has_waited);
    // Every part begins at the right frame, and no frame is missing in it.
    let frames = player.frames();
    let jumps = frames.windows(2).filter(|pair| pair[0] + 1 != pair[1]);
    let starts: Vec<u16> = jumps.map(|pair| pair[1]).collect();
    let after_ten = u16::try_from((10 * 44_100_u32).div_ceil(BLOCK)).unwrap();
    assert_eq!(starts, [0x0200, 0x0200 + after_ten]);
    assert_eq!(player.quit(), StopResult::Stopped);
}

#[test]
fn a_skip_to_another_format_starts_a_new_stream() {
    let files = vec![loud("one", 1, 250), file_at("two", 2, 100, 96_000)];
    let mut player = Player::playing(files, Mode::LikeSa2);
    player.handle.send(Command::Next);
    player.wait("two", |now| {
        Player::title(now) == "two" && now.playback == Playback::Playing
    });
    assert_eq!(player.frames().first(), Some(&0x0200));
    let mut commands = player.commands();
    commands.retain(|command| command == "Play");
    assert_eq!(commands.len(), 2);
    assert_eq!(player.quit(), StopResult::Stopped);
}

#[test]
fn a_skip_in_quiet_music_starts_a_new_stream() {
    let files = vec![file("one", 1, 100), file("two", 2, 100)];
    let mut player = Player::playing(files, Mode::LikeSa2);
    player.handle.send(Command::Next);
    player.wait("two", |now| {
        Player::title(now) == "two" && now.playback == Playback::Playing
    });
    assert_eq!(player.frames().first(), Some(&0x0200));
    assert_eq!(player.quit(), StopResult::Stopped);
}

#[test]
fn an_amp_that_never_opens_the_stream_is_reported() {
    let mut player = Player::new(two_tracks(), Mode::NeverOpens);
    player.play_album();
    let now = player.wait("the error", |now| now.error.is_some());
    assert_eq!(now.error, Some(PlayerError::NeverOpened));
    assert_eq!(now.playback, Playback::Stopped);
    player.quit();
}

/// The media server goes away after 2 s of the first track. Waits until the
/// player notes that.
fn waiting_for_the_server(state: Files) -> Player {
    let mut broken = file("one", 1, 30);
    broken.breaks_at = broken.bytes.len() * 2 / 3;
    let player = Player::new(vec![broken, file("two", 2, 15)], Mode::LikeSa2);
    player.fakes.set_files(state);
    player.play_album();
    let now = player.wait("the wait", |now| now.playback == Playback::Waiting);
    assert_eq!(Player::title(&now), "one");
    assert_eq!(now.queue.len(), 2);
    player
}

#[test]
fn the_music_goes_on_when_the_media_server_is_back() {
    for state in [Files::Gone, Files::NotReady] {
        let mut player = waiting_for_the_server(state);
        // The amp gets nothing until there is music again.
        std::thread::sleep(Duration::from_secs(4));
        assert_eq!(player.commands(), ["SetAVTransportURI", "Play", "Stop"]);
        let before = player.frames();
        assert_eq!(
            before,
            numbers(1, 30).take(before.len()).collect::<Vec<_>>()
        );

        player.fakes.set_files(Files::Ready);
        player.wait("the music", |now| now.playback == Playback::Playing);
        player.wait("the end", |now| now.playback == Playback::Idle);
        // Not a frame is missing, and none plays twice.
        let all = [before, player.frames()].concat();
        let expected: Vec<u16> = numbers(1, 30).chain(numbers(2, 15)).collect();
        assert_eq!(all, expected);
        assert_eq!(player.handle.snapshot().error, None);
        player.quit();
    }
}

#[test]
fn a_stop_ends_the_wait_for_the_media_server() {
    let mut player = waiting_for_the_server(Files::Gone);
    player.handle.send(Command::Stop);
    player.wait("the stop", |now| now.playback == Playback::Stopped);
    player.fakes.set_files(Files::Ready);
    std::thread::sleep(Duration::from_secs(3));
    let now = player.handle.snapshot();
    assert_eq!(now.playback, Playback::Stopped);
    assert_eq!((now.queue.len(), &now.error), (2, &None));
    assert_eq!(player.commands(), ["SetAVTransportURI", "Play", "Stop"]);
    player.quit();
}

#[test]
fn a_file_without_audio_stops_the_queue() {
    let files = vec![
        file("one", 1, 20),
        file("empty", 2, 0),
        file("three", 3, 15),
    ];
    let mut player = Player::playing(files, Mode::LikeSa2);
    let now = player.wait("the stop", |now| now.playback == Playback::Stopped);
    assert!(matches!(now.error, Some(PlayerError::TrackFailed(..))));
    assert_eq!(player.frames(), numbers(1, 20).collect::<Vec<_>>());
    player.quit();
}

#[test]
fn nothing_reaches_the_music_of_another_app() {
    let mut player = Player::playing(vec![file("one", 1, 100)], Mode::Normal);
    player.fakes.amp.take_over();
    player.wait("the other app", |now| now.playback == Playback::OtherApp);
    player.handle.send(Command::Pause);
    player.handle.send(Command::Stop);
    assert_eq!(player.quit(), StopResult::NothingToStop);
    assert_eq!(player.commands(), ["SetAVTransportURI", "Play"]);
}

#[test]
fn a_quit_does_not_wait_for_an_amp_that_is_silent() {
    let mut player = Player::playing(vec![file("one", 1, 100)], Mode::IgnoresStop);
    let start = Instant::now();
    assert_eq!(player.quit(), StopResult::NotConfirmed);
    assert!(start.elapsed() <= Duration::from_millis(2100));
}

#[test]
fn a_quit_just_after_the_start_makes_no_sound() {
    let mut player = Player::new(vec![other("one")], Mode::LikeSa2);
    player.play_album();
    let start = Instant::now();
    while !player.commands().contains(&"Play".to_string()) {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(player.quit(), StopResult::Stopped);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!player.fakes.amp.lock().is_playing());
}

#[test]
fn a_dropped_controller_ends_the_stream_and_sends_nothing() {
    let mut player = Player::playing(vec![file("one", 1, 100)], Mode::Normal);
    drop(player.controller.take());
    std::thread::sleep(Duration::from_millis(500));
    // The amp has what was sent, and no more comes.
    assert!(player.fakes.amp.lock().is_complete());
    assert_eq!(player.commands(), ["SetAVTransportURI", "Play"]);
}

#[test]
fn a_key_press_changes_the_volume_by_one_step() {
    let mut player = Player::new(vec![], Mode::Normal);
    player.wait("the volume", |now| now.volume == Some(20));
    player.handle.send(Command::VolumeUp);
    player.wait("the change", |now| now.volume == Some(22));
    assert_eq!(player.commands(), ["SetVolume 22"]);
    player.quit();
}

#[test]
fn a_lost_range_does_not_turn_off_the_volume_check() {
    let fakes = Fakes::start(two_tracks(), Mode::Normal);
    fakes.amp.lock().volume = 40;
    fakes.amp.lock().broken_ranges = 1;
    let mut player = Player::on(fakes);
    // Before the first sound, the amp keeps its own.
    player.wait("the amp", |now| now.volume == Some(40));
    player.play_album();
    player.wait("the music", |now| now.playback == Playback::Playing);
    assert_eq!(
        player.commands(),
        ["SetVolume 20", "SetAVTransportURI", "Play"]
    );
    player.quit();
}

#[test]
fn tracks_arrive_in_the_order_of_the_key_presses() {
    let mut player = Player::new(two_tracks(), Mode::Normal);
    let album = || ObjectId::new("album");
    let page = player.handle.browse(album(), 0).blocking_recv().unwrap();
    let Some(Object::Item(first)) = page.unwrap().objects.into_iter().next() else {
        panic!("no track");
    };
    let track = Track::new(first).unwrap();
    // The album takes a moment, and the track does not.
    for mode in [AddMode::Append, AddMode::Replace] {
        player.handle.add_container(album(), mode);
        player.handle.send(Command::Add(vec![track.clone()]));
        let now = player.wait("all tracks", |now| now.adding == 0 && now.queue.len() == 3);
        let titles = now
            .queue
            .iter()
            .map(|entry| entry.track.item.title.as_str());
        assert_eq!(titles.collect::<Vec<_>>(), ["one", "two", "one"]);
        player.handle.send(Command::Clear);
        player.wait("the clear", |now| now.queue.is_empty());
    }
    // Each one goes to the first place, so the last key press plays first.
    player.handle.add_container(album(), AddMode::Next);
    player.handle.send(Command::AddNext(vec![track.clone()]));
    let now = player.wait("all tracks", |now| now.adding == 0 && now.queue.len() == 3);
    let titles = now
        .queue
        .iter()
        .map(|entry| entry.track.item.title.as_str());
    assert_eq!(titles.collect::<Vec<_>>(), ["one", "one", "two"]);
    player.handle.send(Command::Clear);
    player.wait("the clear", |now| now.queue.is_empty());
    // A clear counts also for what is still on its way.
    player.handle.add_container(album(), AddMode::Append);
    player.handle.send(Command::Clear);
    std::thread::sleep(Duration::from_millis(500));
    let now = player.handle.snapshot();
    assert_eq!((now.queue.len(), now.adding), (0, 0));
    player.quit();
}

/// Adds objects, and gives the result and the titles in the queue.
fn add(player: &Player, ids: &[&str], mode: AddMode) -> (Result<Added, AddError>, Vec<String>) {
    let ids = ids.iter().map(|id| ObjectId::new(*id)).collect();
    let result = player.handle.add_objects(ids, mode).blocking_recv();
    let now = player.handle.settled().blocking_recv().unwrap();
    assert_eq!(now.adding, 0);
    let titles = now
        .queue
        .iter()
        .map(|entry| entry.track.item.title.to_string());
    (result.unwrap(), titles.collect())
}

fn added(tracks: usize) -> Result<Added, AddError> {
    Ok(Added {
        tracks,
        left_out: 0,
        is_full: false,
    })
}

#[test]
fn tracks_and_containers_are_added_in_order() {
    let mut player = Player::new(two_tracks(), Mode::Normal);
    let (result, titles) = add(&player, &["two", "album", "one"], AddMode::Append);
    assert_eq!(
        (result, titles),
        (added(4), strings(&["two", "one", "two", "one"]))
    );
    // One change, so the order stays.
    let (result, titles) = add(&player, &["one", "two"], AddMode::Next);
    let expected = strings(&["one", "two", "two", "one", "two", "one"]);
    assert_eq!((result, titles), (added(2), expected));
    // Nothing of that starts the music.
    assert_eq!(player.handle.snapshot().playback, Playback::Idle);
    let (result, titles) = add(&player, &["two"], AddMode::Replace);
    assert_eq!((result, titles), (added(1), strings(&["two"])));
    player.wait("the music", |now| now.playback == Playback::Playing);
    player.quit();
}

fn strings(titles: &[&str]) -> Vec<String> {
    titles.iter().map(ToString::to_string).collect()
}

#[test]
fn an_object_that_is_not_there_adds_nothing() {
    let mut player = Player::new(two_tracks(), Mode::Normal);
    assert_eq!(add(&player, &["one"], AddMode::Append).0, added(1));
    for mode in [AddMode::Append, AddMode::Next, AddMode::Replace] {
        let (result, titles) = add(&player, &["two", "nothing", "one"], mode);
        let Err(AddError::Object(id, LibraryError::Browse(_))) = result else {
            panic!("{result:?}");
        };
        assert_eq!((id.as_str(), titles), ("nothing", strings(&["one"])));
    }
    // The problem belongs to the one who asked, and not to the screen.
    assert_eq!(player.handle.snapshot().error, None);
    let (result, _) = add(&player, &[], AddMode::Append);
    assert_eq!(result, Err(AddError::NothingToAdd));
    player.quit();
}

#[test]
fn a_clear_ends_the_wait_for_objects() {
    let mut player = Player::new(two_tracks(), Mode::Normal);
    let added = player
        .handle
        .add_objects(vec![ObjectId::new("album")], AddMode::Append);
    player.handle.send(Command::Clear);
    assert!(added.blocking_recv().is_err());
    let now = player.handle.settled().blocking_recv().unwrap();
    assert_eq!((now.queue.len(), now.adding), (0, 0));
    player.quit();
}

#[test]
fn a_command_is_done_when_the_player_settles() {
    let mut player = Player::new(two_tracks(), Mode::Normal);
    assert_eq!(add(&player, &["one", "two"], AddMode::Append).0, added(2));
    let first = player.handle.snapshot().queue[0].id;
    player.handle.send(Command::MoveDown(first));
    let now = player.handle.settled().blocking_recv().unwrap();
    assert_eq!(now.queue[1].id, first);
    player.quit();
}

#[test]
fn the_library_can_be_browsed() {
    let mut player = Player::new(two_tracks(), Mode::Normal);
    let browse = |id: &str| {
        let page = player.handle.browse(ObjectId::new(id), 0);
        page.blocking_recv().unwrap().unwrap().objects
    };
    assert!(matches!(browse("0").as_slice(), [Object::Container(_)]));
    assert_eq!(browse("album").len(), 2);
    let list = player.handle.list(ObjectId::new("album"));
    let list = list.blocking_recv().unwrap().unwrap();
    assert_eq!((list.objects, list.is_complete), (browse("album"), true));

    let search = |words: &[&str]| {
        let found = player.handle.search(strings(words)).blocking_recv();
        found.unwrap().unwrap().objects
    };
    assert_eq!(search(&["ONE"]).as_slice(), &browse("album")[..1]);
    assert_eq!(search(&["artist", "album"]).len(), 3);
    assert!(search(&["one", "two"]).is_empty());

    let empty = ObjectId::new("empty");
    player.handle.add_container(empty, AddMode::Append);
    assert_eq!(player.handle.snapshot().queue.len(), 0);
    let now = player.wait("the error", |now| now.error.is_some());
    assert_eq!(
        (&now.error, now.adding),
        (&Some(PlayerError::NothingToAdd), 0)
    );
    // This does not start the music.
    let album = ObjectId::new("album");
    player.handle.add_container(album, AddMode::Append);
    let now = player.wait("the album", |now| now.queue.len() == 2);
    assert_eq!(now.playback, Playback::Idle);
    player.quit();
}

/// The queue of a player that is on pause in the second track of the album.
fn saved_queue() -> SavedQueue {
    let mut player = Player::playing(vec![file("one", 1, 20), file("two", 2, 90)], Mode::Normal);
    player.wait("the second track", |now| {
        let position = now.current.as_ref().and_then(|current| current.position);
        Player::title(now) == "two" && position.is_some_and(|at| at.reported.as_secs() >= 1)
    });
    player.handle.send(Command::Pause);
    let now = player.wait("the pause", |now| now.playback == Playback::Paused);
    let server = player.handle.server().blocking_recv().unwrap().unwrap();
    assert_eq!(server.location, player.fakes.server.as_str());
    let saved = SavedQueue::new(server, &now);
    assert_eq!((saved.tracks.len(), saved.cursor), (2, Cursor::At(1)));
    player.quit();
    saved
}

fn restored(player: &Player, saved: SavedQueue) -> Result<Restored, RestoreError> {
    player.handle.restore(saved).blocking_recv().unwrap()
}

#[test]
fn a_queue_comes_back_and_goes_on_only_after_play() {
    let saved = saved_queue();
    let position = saved.position;
    // The same server with a new port, and with a new first track.
    let files = vec![file("one", 1, 20), file("two", 2, 90)];
    let mut player = Player::new(files, Mode::Normal);
    let result = restored(&player, saved);
    let expected = Restored {
        tracks: 2,
        missing: 0,
    };
    assert_eq!(result, Ok(expected));
    let now = player.handle.settled().blocking_recv().unwrap();
    assert_eq!(
        (now.playback, Player::title(&now)),
        (Playback::Paused, "two")
    );
    let current = now.current.as_ref().unwrap();
    assert_eq!(current.position.unwrap().reported, position);
    assert_eq!(player.commands(), [""; 0]);

    player.handle.send(Command::Play);
    player.wait("the music", |now| now.playback == Playback::Playing);
    let first = player.frames()[0];
    let earliest = numbers(2, 90).nth(5).unwrap();
    assert!(first >= earliest, "{first} {earliest}");
    player.quit();
}

#[test]
fn only_tracks_that_are_still_there_come_back() {
    let saved = saved_queue();
    let mut player = Player::new(vec![file("two", 2, 90)], Mode::Normal);
    let expected = Restored {
        tracks: 1,
        missing: 1,
    };
    assert_eq!(restored(&player, saved.clone()), Ok(expected));
    let now = player.handle.settled().blocking_recv().unwrap();
    assert_eq!((now.queue_index, Player::title(&now)), (Some(0), "two"));
    assert_eq!(now.error, Some(PlayerError::SavedTracksMissing(1)));
    // It never takes the place of what the user has now.
    assert_eq!(restored(&player, saved), Err(RestoreError::NotEmpty));
    player.quit();
}

#[test]
fn a_queue_of_another_server_does_not_come_back() {
    let saved = saved_queue();
    let mut player = Player::new(two_tracks(), Mode::Normal);
    let mut other = saved.clone();
    other.server.udn = Some("uuid:another".to_string());
    assert_eq!(restored(&player, other), Err(RestoreError::OtherServer));
    assert_eq!(player.handle.snapshot().queue.len(), 0);
    assert_eq!(player.handle.snapshot().error, None);
    player.quit();

    // The right one, but its first scan did not end.
    let mut player = Player::new(vec![], Mode::Normal);
    assert_eq!(restored(&player, saved), Err(RestoreError::NotReady));
    let now = player.handle.settled().blocking_recv().unwrap();
    assert_eq!(now.error, Some(PlayerError::SavedQueueWaits));
    player.quit();
}

/// The file with the last queue goes only when this number changes.
#[test]
fn a_refused_play_now_does_not_count_as_a_new_queue() {
    let mut fakes = Fakes::start(two_tracks(), Mode::Normal);
    // Nobody is there.
    let policy = AddressPolicy::PrivateLanAndLoopback;
    fakes.renderer = HttpUrl::parse("http://127.0.0.1:9/", policy).unwrap();
    let mut player = Player::on(fakes);
    player.wait("the end of the first try", |now| now.is_offline);
    let (result, titles) = add(&player, &["one"], AddMode::Replace);
    assert_eq!(result, Err(AddError::Player(PlayerError::Offline)));
    assert_eq!(titles, [""; 0]);
    assert_eq!(player.handle.snapshot().clears, 0);
    // A clear works also without an amp.
    player.handle.send(Command::Clear);
    let now = player.handle.settled().blocking_recv().unwrap();
    assert_eq!(now.clears, 1);
    player.quit();
}

#[test]
fn new_tracks_come_after_the_restored_ones() {
    let saved = saved_queue();
    let files = vec![file("one", 1, 20), file("two", 2, 90), file("three", 3, 15)];
    let mut player = Player::new(files, Mode::Normal);
    let result = player.handle.restore(saved.clone());
    let (_, titles) = add(&player, &["three"], AddMode::Append);
    assert!(result.blocking_recv().unwrap().is_ok());
    assert_eq!(titles, strings(&["one", "two", "three"]));
    // A clear also counts for what is on its way.
    player.handle.send(Command::Clear);
    let result = player.handle.restore(saved.clone());
    player.handle.send(Command::Clear);
    assert!(result.blocking_recv().is_err());
    let now = player.handle.settled().blocking_recv().unwrap();
    assert_eq!((now.queue.len(), now.adding), (0, 0));
    // A frontend that waits with an old queue sees this.
    assert_eq!(now.clears, 2);
    // "Play now" ends the wait too, but it counts only when it has a track.
    // Otherwise a wrong ID would lose the old queue.
    let result = player.handle.restore(saved);
    let (wrong, _) = add(&player, &["nothing"], AddMode::Replace);
    assert!(wrong.is_err());
    assert!(result.blocking_recv().is_err());
    assert_eq!(player.handle.snapshot().clears, 2);
    assert_eq!(add(&player, &["three"], AddMode::Replace).0, added(1));
    assert_eq!(player.handle.snapshot().clears, 3);
    player.quit();
}
