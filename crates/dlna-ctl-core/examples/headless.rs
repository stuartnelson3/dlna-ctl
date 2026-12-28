//! Plays a container without a user interface, and prints what changes.
//!
//! It uses only the public API, like any other frontend. This drives the
//! speakers. Ctrl-C stops the music.
//!
//! ```text
//! headless <server URL> <renderer URL> <container ID> [action@seconds]...
//! ```
//!
//! An action is `toggle`, `next`, `previous`, `forward`, `back` or `quit`. The
//! time counts from the first sound. The program also ends with the queue.

use std::time::{Duration, Instant};

use dlna_ctl_core::config::{Config, DeviceConfig};
use dlna_ctl_core::controller::{AddMode, Controller};
use dlna_ctl_core::player::Command;
use dlna_ctl_core::protocol::{AddressPolicy, ObjectId};
use dlna_ctl_core::snapshot::{Playback, Snapshot};

const STEP: Duration = Duration::from_secs(10);

type Error = Box<dyn std::error::Error>;

fn main() -> Result<(), Error> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [server, renderer, container, actions @ ..] = arguments.as_slice() else {
        return Err("usage: headless <server> <renderer> <container> [action@seconds]...".into());
    };
    let mut actions = actions
        .iter()
        .map(|action| parse(action).ok_or(format!("{action} is not an action")))
        .collect::<Result<Vec<_>, _>>()?;
    actions.sort_by_key(|(at, _)| *at);

    let device = |location: &String| DeviceConfig {
        location: Some(location.clone()),
    };
    let config = Config {
        server: device(server),
        renderer: device(renderer),
        ..Config::default()
    };
    let settings = config
        .check(AddressPolicy::PrivateLan)
        .map_err(|error| format!("{error:?}"))?;
    let (Some(server), Some(renderer)) = (settings.server.clone(), settings.renderer.clone())
    else {
        return Err("both devices are necessary".into());
    };

    let controller = Controller::spawn(server, renderer, &settings)?;
    let handle = controller.handle();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    handle.add_container(ObjectId::new(container), AddMode::Replace);

    runtime.block_on(async {
        let start = Instant::now();
        let mut first_sound = None;
        let mut last = String::new();
        let mut actions = actions.into_iter().peekable();
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => return,
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
            let now = handle.snapshot();
            let line = describe(&now);
            if line != last {
                println!("{:7.1} s  {line}", start.elapsed().as_secs_f32());
                last = line;
            }
            if now.playback == Playback::Playing && first_sound.is_none() {
                first_sound = Some(Instant::now());
            }
            let Some(first_sound) = first_sound else {
                if now.error.is_some() {
                    return;
                }
                continue;
            };
            if now.playback == Playback::Idle {
                return;
            }
            while let Some((_, action)) = actions.next_if(|(at, _)| first_sound.elapsed() >= *at) {
                println!("{:7.1} s  > {action:?}", start.elapsed().as_secs_f32());
                match action {
                    Some(command) => handle.send(command),
                    None => return,
                }
            }
        }
    });
    let start = Instant::now();
    let result = controller.shutdown();
    println!("quit: {result:?} after {} ms", start.elapsed().as_millis());
    Ok(())
}

/// `None` as the command is `quit`.
fn parse(text: &str) -> Option<(Duration, Option<Command>)> {
    let (action, seconds) = text.split_once('@')?;
    let command = match action {
        "toggle" => Some(Command::TogglePause),
        "next" => Some(Command::Next),
        "previous" => Some(Command::Previous),
        "forward" => Some(Command::SeekForward(STEP)),
        "back" => Some(Command::SeekBack(STEP)),
        "quit" => None,
        _ => return None,
    };
    Some((Duration::from_secs(seconds.parse().ok()?), command))
}

/// Everything but the position, which changes each second.
fn describe(now: &Snapshot) -> String {
    let mut line = format!("{:?}", now.playback);
    if let Some(current) = &now.current {
        line += &format!(" \"{}\"", current.entry.track.item.title);
        if now.playback != Playback::Playing
            && let Some(position) = current.position
        {
            line += &format!(" at {} s", position.reported.as_secs());
        }
    }
    if let Some(place) = &now.coming {
        let title = &place.entry.track.item.title;
        line += &format!(", soon: \"{title}\" at {} s", place.position.as_secs());
    }
    line += &format!(", next: {:?}, volume {:?}", now.next, now.volume);
    if now.is_offline {
        line += ", offline";
    }
    if let Some(error) = &now.error {
        line += &format!(", error: {error:?}");
    }
    line
}
