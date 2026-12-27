//! What the user sees and does, without any I/O. A key press changes this
//! state, and gives the actions that must follow.

use dlna_ctl_core::controller::AddMode;
use dlna_ctl_core::library::LibraryError;
use dlna_ctl_core::player::Command;
use dlna_ctl_core::protocol::{Item, Object, ObjectId, Page};
use dlna_ctl_core::queue::Track;
use dlna_ctl_core::snapshot::Snapshot;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::time::Duration;

use crate::text;

const SEEK_STEP: Duration = Duration::from_secs(10);
/// How many rows Page Up, Page Down and the control keys move.
const PAGE_STEP: usize = 10;
/// Get the next page when the selection is this close to the end.
const LOAD_AHEAD: usize = 60;
/// A hostile server could send pages without end.
const MAX_OBJECTS: usize = 10_000;

/// What the program must do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Send(Command),
    AddContainer(ObjectId, AddMode),
    /// Get a page of a container, and give it to [`App::page`] with the number
    /// of the level.
    Browse {
        level: u64,
        container: ObjectId,
        start: u32,
    },
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Library,
    Queue,
}

#[derive(Debug)]
pub struct App {
    pub focus: Pane,
    pub shows_help: bool,
    /// Something that the last key press should tell.
    pub note: Option<&'static str>,
    /// The containers above the one on the screen, from the top.
    pub parents: Vec<Level>,
    pub level: Level,
    /// Can be past the end, because the queue changes by itself. See
    /// [`App::queue_row`].
    queue_selected: usize,
    next_level: u64,
}

/// One container of the library.
#[derive(Debug)]
pub struct Level {
    number: u64,
    id: ObjectId,
    pub title: String,
    pub objects: Vec<Object>,
    pub selected: usize,
    pub load: Load,
    /// How many objects the server says there are.
    pub total: Option<u32>,
    /// The user pressed End, and more pages are on their way.
    goes_to_end: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load {
    /// There is more, and nobody asked for it yet.
    Partial,
    Loading,
    Complete,
    Failed(LibraryError),
}

impl Level {
    fn new(number: u64, id: ObjectId, title: String) -> Self {
        Self {
            number,
            id,
            title,
            objects: Vec::new(),
            selected: 0,
            load: Load::Partial,
            total: None,
            goes_to_end: false,
        }
    }

    fn selected(&self) -> Option<&Object> {
        self.objects.get(self.selected)
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            focus: Pane::Library,
            shows_help: false,
            note: None,
            parents: Vec::new(),
            level: Level::new(0, ObjectId::root(), "Library".to_string()),
            queue_selected: 0,
            next_level: 1,
        }
    }

    /// The selected row of a queue with `length` rows.
    pub fn queue_row(&self, length: usize) -> usize {
        self.queue_selected.min(length.saturating_sub(1))
    }

    /// The page that the library needs now, if any. Call this after each
    /// change.
    pub fn wanted_page(&mut self) -> Option<Action> {
        let level = &mut self.level;
        let is_near_end = level.selected + LOAD_AHEAD >= level.objects.len();
        if level.load != Load::Partial || !is_near_end {
            return None;
        }
        level.load = Load::Loading;
        Some(Action::Browse {
            level: level.number,
            container: level.id.clone(),
            start: u32::try_from(level.objects.len()).unwrap_or(u32::MAX),
        })
    }

    /// A page arrived. The user can be somewhere else by now.
    pub fn page(&mut self, number: u64, page: Result<Page, LibraryError>) {
        let mut levels = self.parents.iter_mut().chain([&mut self.level]);
        let Some(level) = levels.find(|level| level.number == number) else {
            return;
        };
        level.load = match page {
            Err(error) => Load::Failed(error),
            Ok(page) => {
                let is_empty = page.objects.is_empty();
                level.objects.extend(page.objects);
                level.total = page.total;
                let count = level.objects.len();
                if level.goes_to_end {
                    level.selected = count.saturating_sub(1);
                }
                let has_all = page.total.is_some_and(|total| count >= total as usize);
                if is_empty || has_all || count >= MAX_OBJECTS {
                    Load::Complete
                } else {
                    Load::Partial
                }
            }
        };
    }

    pub fn key(&mut self, key: KeyEvent, now: &Snapshot) -> Option<Action> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        self.note = None;
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            let code = match key.code {
                // The terminal sends no signal for this in raw mode.
                KeyCode::Char('c') => return Some(Action::Quit),
                KeyCode::Char('d') => KeyCode::PageDown,
                KeyCode::Char('u') => KeyCode::PageUp,
                _ => return None,
            };
            return self.key(KeyEvent::from(code), now);
        }
        if self.shows_help && key.code != KeyCode::Char('q') {
            self.shows_help = false;
            return None;
        }
        let command = match key.code {
            KeyCode::Char('q') => return Some(Action::Quit),
            KeyCode::Char('?') => {
                self.shows_help = true;
                return None;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Pane::Library => Pane::Queue,
                    Pane::Queue => Pane::Library,
                };
                return None;
            }
            KeyCode::Char(' ') => Command::TogglePause,
            KeyCode::Char('n') => Command::Next,
            KeyCode::Char('p') => Command::Previous,
            KeyCode::Char('s') => Command::Stop,
            KeyCode::Char('[') => Command::SeekBack(SEEK_STEP),
            KeyCode::Char(']') => Command::SeekForward(SEEK_STEP),
            KeyCode::Char('-') => Command::VolumeDown,
            // `=` is the same key as `+`, without Shift.
            KeyCode::Char('+' | '=') => Command::VolumeUp,
            code => {
                return match self.focus {
                    Pane::Library => self.library_key(code),
                    Pane::Queue => self.queue_key(code, now).map(Action::Send),
                };
            }
        };
        Some(Action::Send(command))
    }

    fn library_key(&mut self, code: KeyCode) -> Option<Action> {
        let level = &mut self.level;
        level.goes_to_end = code == KeyCode::End;
        if let Some(row) = moved(code, level.selected, level.objects.len()) {
            level.selected = row;
            return None;
        }
        match code {
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => match level.selected()? {
                Object::Container(container) => {
                    let title = container.title.to_string();
                    let new = Level::new(self.next_level, container.id.clone(), title);
                    self.next_level += 1;
                    self.parents.push(std::mem::replace(&mut self.level, new));
                    None
                }
                // An arrow key moves. It must not add a track by accident.
                Object::Item(_) if code != KeyCode::Enter => None,
                Object::Item(_) => self.add(AddMode::Append),
            },
            KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => {
                if let Some(parent) = self.parents.pop() {
                    self.level = parent;
                }
                None
            }
            KeyCode::Char('r') => {
                let (id, title) = (level.id.clone(), std::mem::take(&mut level.title));
                self.level = Level::new(self.next_level, id, title);
                self.next_level += 1;
                None
            }
            KeyCode::Char('a') => self.add(AddMode::Append),
            KeyCode::Char('A') => self.add(AddMode::Replace),
            KeyCode::Char('d' | 'D') => {
                self.note = Some("Press [tab] first, to go to the queue.");
                None
            }
            _ => None,
        }
    }

    fn add(&mut self, mode: AddMode) -> Option<Action> {
        match self.level.selected()? {
            Object::Container(container) => Some(Action::AddContainer(container.id.clone(), mode)),
            Object::Item(item) => match track(item) {
                Ok(track) => Some(Action::Send(match mode {
                    AddMode::Append => Command::Add(vec![track]),
                    AddMode::Replace => Command::Replace(vec![track]),
                })),
                Err(reason) => {
                    self.note = Some(reason);
                    None
                }
            },
        }
    }

    fn queue_key(&mut self, code: KeyCode, now: &Snapshot) -> Option<Command> {
        let row = self.queue_row(now.queue.len());
        if let Some(row) = moved(code, row, now.queue.len()) {
            self.queue_selected = row;
            return None;
        }
        let entry = now.queue.get(row)?;
        match code {
            KeyCode::Enter => Some(Command::Jump(entry.id)),
            KeyCode::Char('d') => Some(Command::Remove(entry.id)),
            KeyCode::Char('D') => Some(Command::Clear),
            _ => None,
        }
    }
}

fn track(item: &Item) -> Result<Track, &'static str> {
    Track::new(item.clone()).map_err(text::unplayable)
}

/// The new row, if this key moves the selection.
fn moved(code: KeyCode, row: usize, length: usize) -> Option<usize> {
    let row = match code {
        KeyCode::Down | KeyCode::Char('j') => row.saturating_add(1),
        KeyCode::Up | KeyCode::Char('k') => row.saturating_sub(1),
        KeyCode::PageDown => row.saturating_add(PAGE_STEP),
        KeyCode::PageUp => row.saturating_sub(PAGE_STEP),
        KeyCode::Home => 0,
        KeyCode::End => usize::MAX,
        _ => return None,
    };
    Some(row.min(length.saturating_sub(1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{container, item, snapshot, unplayable_item};

    fn page(objects: Vec<Object>, total: Option<u32>) -> Result<Page, LibraryError> {
        Ok(Page { objects, total })
    }

    /// Shows two containers and two tracks. The last track has no file.
    fn app() -> App {
        let mut app = App::new();
        let Some(Action::Browse {
            level, start: 0, ..
        }) = app.wanted_page()
        else {
            panic!("no first page");
        };
        let objects = vec![
            container("one"),
            container("two"),
            Object::Item(item("track")),
            Object::Item(unplayable_item("broken")),
        ];
        app.page(level, page(objects, Some(4)));
        assert_eq!(app.wanted_page(), None);
        app
    }

    fn press(app: &mut App, keys: &str) -> Option<Action> {
        press_with(app, keys, &snapshot(3))
    }

    /// Presses each key, and gives the action of the last one.
    fn press_with(app: &mut App, keys: &str, now: &Snapshot) -> Option<Action> {
        let mut action = None;
        for key in keys.chars() {
            let code = match key {
                '\t' => KeyCode::Tab,
                '\n' => KeyCode::Enter,
                key => KeyCode::Char(key),
            };
            action = app.key(KeyEvent::from(code), now);
        }
        action
    }

    #[test]
    fn every_command_has_its_key() {
        let cases = [
            (' ', Command::TogglePause),
            ('n', Command::Next),
            ('p', Command::Previous),
            ('s', Command::Stop),
            ('[', Command::SeekBack(SEEK_STEP)),
            (']', Command::SeekForward(SEEK_STEP)),
            ('-', Command::VolumeDown),
            ('+', Command::VolumeUp),
            ('=', Command::VolumeUp),
        ];
        for (key, command) in cases {
            for pane in ["", "\t"] {
                let mut app = app();
                press(&mut app, pane);
                let action = press(&mut app, &key.to_string());
                assert_eq!(action, Some(Action::Send(command.clone())), "{key}");
            }
        }
        assert_eq!(press(&mut app(), "q"), Some(Action::Quit));
        let control_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app().key(control_c, &snapshot(0)), Some(Action::Quit));
    }

    #[test]
    fn control_keys_move_ten_rows() {
        let now = snapshot(30);
        let mut app = app();
        press(&mut app, "\t");
        for (key, row) in [('d', 10), ('d', 20), ('u', 10), ('a', 10), ('x', 10)] {
            let key = KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL);
            // Above all, it removes nothing.
            assert_eq!(app.key(key, &now), None);
            assert_eq!(app.queue_row(30), row, "{key:?}");
        }
    }

    #[test]
    fn a_released_key_does_nothing() {
        let mut key = KeyEvent::from(KeyCode::Char('q'));
        key.kind = KeyEventKind::Release;
        assert_eq!(app().key(key, &snapshot(0)), None);
    }

    #[test]
    fn a_container_opens_and_closes() {
        let mut app = app();
        assert_eq!(press(&mut app, "jl"), None);
        assert_eq!(app.level.title, "two");
        let action = app.wanted_page().unwrap();
        let expected = ObjectId::new("two");
        assert!(
            matches!(&action, Action::Browse { container, start: 0, .. } if *container == expected)
        );
        // Only one request at a time.
        assert_eq!(app.wanted_page(), None);
        press(&mut app, "h");
        // The list is still there, with the same selection.
        assert_eq!((app.level.objects.len(), app.level.selected), (4, 1));
        assert_eq!(app.wanted_page(), None);
        // The page for the closed level comes too late.
        let Action::Browse { level, .. } = action else {
            unreachable!()
        };
        app.page(level, page(vec![container("late")], None));
        assert_eq!(app.level.objects.len(), 4);
        // Nothing is above the top.
        press(&mut app, "h");
        assert_eq!(app.level.title, "Library");
    }

    #[test]
    fn a_page_for_a_parent_still_arrives() {
        let mut app = App::new();
        app.wanted_page();
        app.page(0, page(vec![container("one")], None));
        app.wanted_page();
        press(&mut app, "l");
        app.page(0, page(vec![container("two")], Some(2)));
        press(&mut app, "h");
        assert_eq!(app.level.objects.len(), 2);
    }

    #[test]
    fn more_pages_load_when_the_selection_comes_near() {
        let many = |count| (0..count).map(|_| container("x")).collect::<Vec<_>>();
        let mut app = App::new();
        app.wanted_page();
        app.page(0, page(many(200), Some(250)));
        assert_eq!(app.wanted_page(), None);
        app.key(KeyEvent::from(KeyCode::End), &snapshot(0));
        let action = app.wanted_page();
        assert!(matches!(action, Some(Action::Browse { start: 200, .. })));
        app.page(0, page(many(50), Some(250)));
        app.key(KeyEvent::from(KeyCode::End), &snapshot(0));
        assert_eq!(app.level.selected, 249);
        assert_eq!(app.level.load, Load::Complete);

        // A server that never ends.
        let mut app = App::new();
        for _ in 0..200 {
            app.key(KeyEvent::from(KeyCode::End), &snapshot(0));
            if app.wanted_page().is_some() {
                app.page(0, page(many(200), Some(u32::MAX)));
            }
        }
        assert_eq!(app.level.objects.len(), MAX_OBJECTS);
    }

    #[test]
    fn end_goes_to_the_last_row_of_a_long_list() {
        let many = |count| (0..count).map(|_| container("x")).collect::<Vec<_>>();
        let press_end = || {
            let mut app = App::new();
            app.wanted_page();
            app.page(0, page(many(200), Some(450)));
            app.key(KeyEvent::from(KeyCode::End), &snapshot(0));
            app
        };
        let mut app = press_end();
        for (count, row) in [(200, 399), (50, 449)] {
            assert!(app.wanted_page().is_some());
            app.page(0, page(many(count), Some(450)));
            assert_eq!(app.level.selected, row);
        }
        assert_eq!(app.wanted_page(), None);

        // Another key means that the user wants to be somewhere else.
        let mut app = press_end();
        app.wanted_page();
        press(&mut app, "k");
        app.page(0, page(many(200), Some(450)));
        assert_eq!(app.level.selected, 198);
    }

    #[test]
    fn an_empty_page_ends_the_list() {
        let mut app = App::new();
        app.wanted_page();
        app.page(0, page(vec![], Some(100)));
        assert_eq!(app.level.load, Load::Complete);
        for key in ["j", "k", "l", "a", "A"] {
            assert_eq!(press(&mut app, key), None);
        }
    }

    #[test]
    fn a_failed_list_loads_again_with_a_key() {
        let mut app = App::new();
        app.wanted_page();
        app.page(0, Err(LibraryError::Closed));
        assert_eq!(app.wanted_page(), None);
        press(&mut app, "r");
        assert!(matches!(
            app.wanted_page(),
            Some(Action::Browse { start: 0, .. })
        ));
        assert_eq!(app.level.title, "Library");
    }

    #[test]
    fn containers_and_tracks_go_into_the_queue() {
        let id = ObjectId::new("one");
        let action = press(&mut app(), "a");
        assert_eq!(
            action,
            Some(Action::AddContainer(id.clone(), AddMode::Append))
        );
        let action = press(&mut app(), "A");
        assert_eq!(action, Some(Action::AddContainer(id, AddMode::Replace)));

        let track = Track::new(item("track")).unwrap();
        for (keys, command) in [
            ("jja", Command::Add(vec![track.clone()])),
            ("jj\n", Command::Add(vec![track.clone()])),
            ("jjA", Command::Replace(vec![track])),
        ] {
            assert_eq!(press(&mut app(), keys), Some(Action::Send(command)));
        }
    }

    #[test]
    fn the_right_arrow_only_opens_containers() {
        let now = snapshot(3);
        for code in [KeyCode::Right, KeyCode::Char('l')] {
            // On a track, it adds nothing.
            let mut app = app();
            press(&mut app, "jj");
            assert_eq!(app.key(KeyEvent::from(code), &now), None);
            assert_eq!(app.level.title, "Library");
            // In the queue, it does not start the music again.
            press(&mut app, "\t");
            assert_eq!(app.key(KeyEvent::from(code), &now), None);
            press(&mut app, "\tk");
            app.key(KeyEvent::from(code), &now);
            assert_eq!(app.level.title, "two");
        }
    }

    #[test]
    fn an_item_without_a_file_gives_a_reason() {
        let mut app = app();
        assert_eq!(press(&mut app, "jjja"), None);
        assert!(app.note.is_some());
        press(&mut app, "k");
        assert!(app.note.is_none());
    }

    #[test]
    fn the_queue_has_its_own_keys() {
        let now = snapshot(3);
        let id = |row: usize| now.queue.get(row).unwrap().id;
        let cases = [
            ("\t\n", Command::Jump(id(0))),
            ("\tj\n", Command::Jump(id(1))),
            ("\tjjjjd", Command::Remove(id(2))),
            ("\tD", Command::Clear),
        ];
        for (keys, command) in cases {
            let action = press_with(&mut app(), keys, &now);
            assert_eq!(action, Some(Action::Send(command)), "{keys:?}");
        }
        // The library must not clear the queue by accident.
        let mut app = app();
        assert_eq!(press(&mut app, "D"), None);
        assert!(app.note.is_some());
        // An empty queue has nothing to do.
        assert_eq!(press_with(&mut app, "\td\n", &snapshot(0)), None);
    }

    #[test]
    fn the_selection_stays_inside_a_queue_that_gets_shorter() {
        let mut app = app();
        press_with(&mut app, "\tjjjj", &snapshot(5));
        assert_eq!(app.queue_row(5), 4);
        assert_eq!(app.queue_row(2), 1);
        assert_eq!(app.queue_row(0), 0);
        let now = snapshot(2);
        let action = press_with(&mut app, "k\n", &now);
        assert_eq!(action, Some(Action::Send(Command::Jump(now.queue[0].id))));
    }

    #[test]
    fn any_key_closes_the_help() {
        let mut app = app();
        press(&mut app, "?");
        assert!(app.shows_help);
        assert_eq!(press(&mut app, "n"), None);
        assert!(!app.shows_help);
        assert_eq!(press(&mut app, "?q"), Some(Action::Quit));
    }
}
