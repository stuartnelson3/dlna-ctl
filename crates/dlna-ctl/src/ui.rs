//! The loop of the terminal: keys, pages of the library, and the screen.
//!
//! It uses the player only through a [`Handle`]. Another frontend, such as the
//! media controls of a desktop, can use its own clone of it at the same time.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dlna_ctl_core::controller::Handle;
use dlna_ctl_core::library::LibraryError;
use dlna_ctl_core::protocol::Page;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event};
use tokio::sync::oneshot::Receiver;
use tokio::sync::oneshot::error::TryRecvError;

use crate::app::{Action, App};
use crate::view;

/// How often to look for news of the player. A key press does not wait.
const LOOK_AGAIN: Duration = Duration::from_millis(100);
/// The same, while a page is on its way.
const LOOK_AGAIN_SOON: Duration = Duration::from_millis(15);

/// A page that the program asked for, and the number of its level.
type Request = (u64, Receiver<Result<Page, LibraryError>>);

/// Runs until the user quits, or until `must_quit` is set.
pub fn run(
    terminal: &mut DefaultTerminal,
    handle: &Handle,
    must_quit: &AtomicBool,
) -> io::Result<()> {
    let mut app = App::new();
    let mut requests: Vec<Request> = Vec::new();
    while !must_quit.load(Ordering::Relaxed) {
        receive(&mut requests, &mut app);
        if let Some(action) = app.wanted_page() {
            act(action, handle, &mut requests);
        }
        let now = handle.snapshot();
        terminal.draw(|frame| view::draw(frame, &app, &now, Instant::now()))?;

        let wait = if requests.is_empty() {
            LOOK_AGAIN
        } else {
            LOOK_AGAIN_SOON
        };
        if !event::poll(wait)? {
            continue;
        }
        if let Event::Key(key) = event::read()? {
            match app.key(key, &handle.snapshot()) {
                Some(Action::Quit) => return Ok(()),
                Some(action) => act(action, handle, &mut requests),
                None => {}
            }
        }
    }
    Ok(())
}

fn act(action: Action, handle: &Handle, requests: &mut Vec<Request>) {
    match action {
        Action::Send(command) => handle.send(command),
        Action::AddContainer(container, mode) => handle.add_container(container, mode),
        Action::Browse {
            level,
            container,
            start,
        } => requests.push((level, handle.browse(container, start))),
        // The loop does this.
        Action::Quit => {}
    }
}

/// Gives the pages that arrived to the app.
fn receive(requests: &mut Vec<Request>, app: &mut App) {
    requests.retain_mut(|(level, page)| {
        let page = match page.try_recv() {
            Ok(page) => page,
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Closed) => Err(LibraryError::Closed),
        };
        app.page(*level, page);
        false
    });
}
