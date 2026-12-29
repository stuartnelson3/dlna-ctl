//! What a browser hears about the player, as server-sent events.
//!
//! - `player`: the name of its run, its version, and the media server.
//! - `queue`: always before the first state that belongs to it.
//! - `state`: at least every 10 seconds.
//! - `away`: there is no player, and why.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use dlna_ctl_protocol::{State, View, encode};
use hyper::body::{Body, Frame};
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, mpsc, watch};
use tokio::time::sleep;

use crate::player::{Here, Player};

/// After this time without an event, the browser gets a comment. So both
/// sides notice a dead connection.
const SILENCE: Duration = Duration::from_secs(15);
const COMMENT: Bytes = Bytes::from_static(b":\n\n");

/// The text of one event. JSON on one line has no line break inside.
pub fn event(name: &str, content: &impl Serialize) -> Bytes {
    // These types can always be written.
    let content = encode(content).unwrap_or_default();
    let mut event = format!("event: {name}\ndata: ").into_bytes();
    event.extend_from_slice(&content);
    event.push(b'\n');
    event.into()
}

/// The queue that a browser has, and the run that it belongs to.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    run: String,
    revision: u64,
}

/// What a browser must hear now. `seen` is what it has.
fn news(player: &Player, seen: &mut Option<Seen>, time: Instant) -> Vec<Bytes> {
    #[derive(Serialize)]
    struct Away<'a> {
        text: &'a str,
    }
    let here = match player {
        Player::Away(text) => {
            *seen = None;
            return vec![event("away", &Away { text })];
        }
        Player::Here(here) => here,
    };
    let now = Seen {
        run: here.client().hello().run.clone(),
        revision: here.view().queue.revision,
    };
    let mut news = Vec::new();
    if seen.as_ref().is_none_or(|seen| seen.run != now.run) {
        news.push(event("player", here.client().hello()));
        *seen = None;
    }
    if seen.as_ref() != Some(&now) {
        news.push(Here::queue(here).clone());
        *seen = Some(now);
    }
    news.push(event("state", &fresh(here.view(), time)));
    news
}

/// The state with the position at this moment. The state can be some seconds
/// old when a browser connects.
fn fresh(view: &View, time: Instant) -> State {
    let mut state = view.state.clone();
    if let Some(current) = &mut state.current {
        let elapsed = time.saturating_duration_since(view.at);
        let now = current.position_after(elapsed);
        if let (Some(position), Some(now)) = (&mut current.position, now) {
            position.time = now.into();
        }
    }
    state
}

/// The events of one browser. It gives its place back when it ends.
#[derive(Debug)]
pub struct Events(mpsc::Receiver<Bytes>);

impl Body for Events {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let event = self.0.poll_recv(context);
        event.map(|event| event.map(|event| Ok(Frame::data(event))))
    }
}

pub fn start(mut player: watch::Receiver<Arc<Player>>, place: OwnedSemaphorePermit) -> Events {
    // A slow browser gets the newest state, and misses those in between.
    let (output, events) = mpsc::channel(1);
    tokio::spawn(async move {
        let _place = place;
        let mut seen = None;
        loop {
            let now = Arc::clone(&player.borrow_and_update());
            for event in news(&now, &mut seen, Instant::now()) {
                if output.send(event).await.is_err() {
                    return;
                }
            }
            drop(now);
            loop {
                tokio::select! {
                    change = player.changed() => match change {
                        Ok(()) => break,
                        Err(_) => return,
                    },
                    () = output.closed() => return,
                    () = sleep(SILENCE) => if output.send(COMMENT).await.is_err() {
                        return;
                    },
                }
            }
        }
    });
    Events(events)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player;
    use crate::test_support::Home;
    use dlna_ctl_protocol::{Current, Entry, Millis, Position, SourceFormat, Text};

    #[test]
    fn an_event_is_a_name_and_one_line() {
        let text = event("queue", &"a\nb");
        assert_eq!(&*text, b"event: queue\ndata: \"a\\nb\"\n\n");
    }

    #[tokio::test]
    async fn a_browser_hears_only_what_is_new() {
        let home = Home::new();
        let _player = home.start();
        let mut player = player::follow(home.socket());
        let is_here = |player: &Arc<Player>| matches!(&**player, Player::Here(_));
        let here = Arc::clone(&*player.wait_for(is_here).await.unwrap());
        let now = Instant::now();
        let names = |player: &Player, seen: &mut Option<Seen>| {
            let news = news(player, seen, now).into_iter();
            let text = |event: Bytes| String::from_utf8(event.to_vec()).unwrap();
            let name = |event| text(event).lines().next().unwrap()[7..].to_string();
            news.map(name).collect::<Vec<_>>()
        };
        let mut seen = None;
        assert_eq!(names(&here, &mut seen), ["player", "queue", "state"]);
        assert_eq!(names(&here, &mut seen), ["state"]);
        seen.as_mut().unwrap().revision += 1;
        assert_eq!(names(&here, &mut seen), ["queue", "state"]);
        // The numbers of another run mean nothing.
        seen.as_mut().unwrap().run = "another".to_string();
        assert_eq!(names(&here, &mut seen), ["player", "queue", "state"]);
        let away = Player::Away("gone".to_string());
        assert_eq!(names(&away, &mut seen), ["away"]);
        assert_eq!(names(&here, &mut seen), ["player", "queue", "state"]);

        // The position goes on while a state waits.
        let Player::Here(here) = &*here else {
            panic!();
        };
        let mut view = here.view().clone();
        view.state.current = Some(Current {
            entry: Entry {
                number: 0,
                title: Text::new("track"),
                artist: None,
                album: None,
                duration: None,
            },
            position: Some(Position {
                time: Millis(60_000),
                is_moving: true,
            }),
            duration: None,
            source: SourceFormat::default(),
            cover: None,
        });
        let state = fresh(&view, view.at + Duration::from_secs(7));
        let position = state.current.unwrap().position.unwrap();
        assert_eq!(position.time, Millis(67_000));
    }
}
