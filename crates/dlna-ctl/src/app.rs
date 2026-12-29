//! What the user sees and does, without any I/O. A key press changes this
//! state, and gives the actions that must follow.

use dlna_ctl_protocol::{AddMode, Command, Entry, EntryRef, Millis, Object, ObjectId, Page, Text};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::link::Now;
use crate::text;

const BACK_STEP: Millis = Millis(10_000);
const FORWARD_STEP: Millis = Millis(30_000);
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
    /// Add a track, or all tracks of a container.
    Add(ObjectId, AddMode),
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
    /// The keys go into the filter of the list.
    pub is_typing: bool,
    /// Something that the last key press should tell.
    pub note: Option<&'static str>,
    /// The containers above the one on the screen, from the top.
    pub parents: Vec<Level>,
    pub level: Level,
    /// Can be past the end, because the queue changes by itself. See
    /// [`App::queue_row`].
    queue_selected: usize,
    /// The entry in that row, when the user last pressed a key there. The
    /// selection stays on it, also if its row changes.
    queue_entry: Option<u64>,
    next_level: u64,
}

/// One container of the library.
#[derive(Debug)]
pub struct Level {
    number: u64,
    id: ObjectId,
    pub title: String,
    pub objects: Vec<Object>,
    /// What the user typed to see only a part of the objects.
    pub filter: String,
    /// The places in `objects` of those that match the filter.
    pub rows: Vec<usize>,
    /// A place in `rows`.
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
    /// The reason, for a person to read.
    Failed(String),
}

impl Level {
    fn new(number: u64, id: ObjectId, title: String) -> Self {
        Self {
            number,
            id,
            title,
            objects: Vec::new(),
            filter: String::new(),
            rows: Vec::new(),
            selected: 0,
            load: Load::Partial,
            total: None,
            goes_to_end: false,
        }
    }

    fn selected(&self) -> Option<&Object> {
        self.objects.get(*self.rows.get(self.selected)?)
    }

    /// Adds objects at the end. The selection does not move.
    fn extend(&mut self, objects: Vec<Object>) {
        let start = self.objects.len();
        self.objects.extend(objects);
        let new = (start..).zip(&self.objects[start..]);
        let new = new.filter(|(_, object)| matches(object, &self.filter));
        self.rows.extend(new.map(|(place, _)| place));
    }

    /// Shows only what matches. The selected object stays selected if it is
    /// still there.
    fn set_filter(&mut self, filter: String) {
        let selected = self.rows.get(self.selected).copied();
        self.filter = filter;
        let all = self.objects.iter().enumerate();
        self.rows = all
            .filter(|(_, object)| matches(object, &self.filter))
            .map(|(place, _)| place)
            .collect();
        let row = selected.and_then(|place| self.rows.binary_search(&place).ok());
        self.selected = row.unwrap_or(0);
        self.goes_to_end = false;
    }

    /// Whether the key moves the selection.
    fn moves(&mut self, code: KeyCode) -> bool {
        self.goes_to_end = code == KeyCode::End;
        let row = moved(code, self.selected, self.rows.len());
        self.selected = row.unwrap_or(self.selected);
        row.is_some()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            focus: Pane::Library,
            shows_help: false,
            is_typing: false,
            note: None,
            parents: Vec::new(),
            level: Level::new(0, ObjectId::root(), "Library".to_string()),
            queue_selected: 0,
            queue_entry: None,
            next_level: 1,
        }
    }

    /// The selected row of the queue. If the selected entry is gone, the one
    /// that took its row.
    pub fn queue_row(&self, queue: &[Entry]) -> usize {
        let row = queue
            .iter()
            .position(|entry| Some(entry.number) == self.queue_entry);
        row.unwrap_or(self.queue_selected.min(queue.len().saturating_sub(1)))
    }

    fn select_row(&mut self, row: usize, queue: &[Entry]) {
        self.queue_selected = row;
        self.queue_entry = queue.get(row).map(|entry| entry.number);
    }

    /// The page that the library needs now, if any. Call this after each
    /// change.
    pub fn wanted_page(&mut self) -> Option<Action> {
        let level = &mut self.level;
        let is_near_end = level.selected + LOAD_AHEAD >= level.objects.len();
        // A filter must see the whole list.
        let needs_more = is_near_end || self.is_typing || !level.filter.is_empty();
        if level.load != Load::Partial || !needs_more {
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
    pub fn page(&mut self, number: u64, page: Result<Page, String>) {
        let mut levels = self.parents.iter_mut().chain([&mut self.level]);
        let Some(level) = levels.find(|level| level.number == number) else {
            return;
        };
        level.load = match page {
            Err(error) => Load::Failed(error),
            Ok(page) => {
                let is_empty = page.objects.is_empty();
                level.extend(page.objects);
                level.total = page.total;
                let count = level.objects.len();
                if level.goes_to_end {
                    level.selected = level.rows.len().saturating_sub(1);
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

    /// Without a connection, only the keys that need no player have an effect.
    pub fn key(&mut self, key: KeyEvent, now: &Now) -> Option<Action> {
        let action = self.pressed(key, now)?;
        if now.lost.is_some() && action != Action::Quit {
            self.note = Some(text::NOT_CONNECTED);
            return None;
        }
        Some(action)
    }

    fn pressed(&mut self, key: KeyEvent, now: &Now) -> Option<Action> {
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
            return self.pressed(KeyEvent::from(code), now);
        }
        if self.shows_help && key.code != KeyCode::Char('q') {
            self.shows_help = false;
            return None;
        }
        if self.is_typing {
            self.filter_key(key.code);
            return None;
        }
        let command = match key.code {
            KeyCode::Char('q') => return Some(Action::Quit),
            KeyCode::Char('?') => {
                self.shows_help = true;
                return None;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.change_side();
                return None;
            }
            KeyCode::Char(' ') => Command::Toggle,
            KeyCode::Char('n') => Command::Next,
            KeyCode::Char('p') => Command::Previous,
            KeyCode::Char('s') => Command::Stop,
            KeyCode::Char('[') => Command::SeekBack(BACK_STEP),
            KeyCode::Char(']') => Command::SeekForward(FORWARD_STEP),
            KeyCode::Char('-') => Command::VolumeDown,
            // `=` is the same key as `+`, without Shift.
            KeyCode::Char('+' | '=') => Command::VolumeUp,
            code => {
                return match self.focus {
                    Pane::Library => self.library_key(code),
                    Pane::Queue => {
                        let has_shift = key.modifiers.contains(KeyModifiers::SHIFT);
                        let code = match code {
                            KeyCode::Down if has_shift => KeyCode::Char('J'),
                            KeyCode::Up if has_shift => KeyCode::Char('K'),
                            code => code,
                        };
                        self.queue_key(code, now).map(Action::Send)
                    }
                };
            }
        };
        Some(Action::Send(command))
    }

    fn change_side(&mut self) {
        self.focus = match self.focus {
            Pane::Library => Pane::Queue,
            Pane::Queue => Pane::Library,
        };
    }

    /// A key while the user types a filter. Letters have no other meaning then.
    fn filter_key(&mut self, code: KeyCode) {
        let level = &mut self.level;
        let mut filter = level.filter.clone();
        match code {
            KeyCode::Char(letter) => {
                filter.push(letter);
                level.set_filter(filter);
            }
            KeyCode::Backspace => match filter.pop() {
                Some(_) => level.set_filter(filter),
                None => self.is_typing = false,
            },
            KeyCode::Enter => self.is_typing = false,
            KeyCode::Esc => {
                level.set_filter(String::new());
                self.is_typing = false;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.is_typing = false;
                self.change_side();
            }
            code => {
                level.moves(code);
            }
        }
    }

    fn library_key(&mut self, code: KeyCode) -> Option<Action> {
        let level = &mut self.level;
        if level.moves(code) {
            return None;
        }
        match code {
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => match level.selected()? {
                Object::Container { id, title, .. } => {
                    let new = Level::new(self.next_level, id.clone(), title.to_string());
                    self.next_level += 1;
                    self.parents.push(std::mem::replace(&mut self.level, new));
                    None
                }
                // An arrow key moves. It must not add a track by accident.
                Object::Track { .. } if code != KeyCode::Enter => None,
                Object::Track { .. } => self.add(AddMode::Append),
            },
            KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => {
                if let Some(parent) = self.parents.pop() {
                    self.level = parent;
                }
                None
            }
            KeyCode::Char('r') => {
                let (id, title) = (level.id.clone(), std::mem::take(&mut level.title));
                let filter = std::mem::take(&mut level.filter);
                self.level = Level::new(self.next_level, id, title);
                self.level.set_filter(filter);
                self.next_level += 1;
                None
            }
            KeyCode::Char('/') => {
                self.is_typing = true;
                None
            }
            KeyCode::Esc => {
                level.set_filter(String::new());
                None
            }
            KeyCode::Char('a') => self.add(AddMode::Append),
            KeyCode::Char('i') => self.add(AddMode::Next),
            KeyCode::Char('A') => self.add(AddMode::Replace),
            KeyCode::Char('d' | 'D' | 'J' | 'K') => {
                self.note = Some("Press [tab] first, to go to the queue.");
                None
            }
            _ => None,
        }
    }

    fn add(&mut self, mode: AddMode) -> Option<Action> {
        match self.level.selected()? {
            Object::Track {
                unplayable: Some(reason),
                ..
            } => {
                self.note = Some(text::unplayable(*reason));
                None
            }
            Object::Container { id, .. } | Object::Track { id, .. } => {
                Some(Action::Add(id.clone(), mode))
            }
        }
    }

    fn queue_key(&mut self, code: KeyCode, now: &Now) -> Option<Command> {
        if matches!(code, KeyCode::Char('/' | 'i')) {
            self.note = Some("Press [tab] first, to go to the library.");
            return None;
        }
        let queue = &now.view.queue.entries;
        let row = self.queue_row(queue);
        let new = moved(code, row, queue.len());
        self.select_row(new.unwrap_or(row), queue);
        if new.is_some() {
            return None;
        }
        let entry = EntryRef {
            run: now.run.to_string(),
            entry: queue.get(row)?.number,
        };
        match code {
            KeyCode::Enter => Some(Command::Jump(entry)),
            KeyCode::Char('d') => Some(Command::Remove(entry)),
            KeyCode::Char('J') => Some(Command::MoveDown(entry)),
            KeyCode::Char('K') => Some(Command::MoveUp(entry)),
            KeyCode::Char('D') => Some(Command::Clear),
            _ => None,
        }
    }
}

/// Whether each word is somewhere in the title or the artist. Upper and lower
/// case are the same.
fn matches(object: &Object, filter: &str) -> bool {
    let (Object::Container { title, artist, .. } | Object::Track { title, artist, .. }) = object;
    let artist = artist.as_ref().map_or("", Text::as_str);
    // No word can contain the line break, so none goes over the end of a part.
    let text = format!("{title}\n{artist}").to_lowercase();
    let filter = filter.to_lowercase();
    filter.split_whitespace().all(|word| text.contains(word))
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

    use crate::test_support::{album, container, idle, track, unplayable_track};
    use dlna_ctl_protocol::Queue;
    use std::sync::Arc;

    fn page(objects: Vec<Object>, total: Option<u32>) -> Result<Page, String> {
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
            track("track"),
            unplayable_track("broken"),
        ];
        app.page(level, page(objects, Some(4)));
        assert_eq!(app.wanted_page(), None);
        app
    }

    fn entry(now: &Now, row: usize) -> EntryRef {
        EntryRef {
            run: "run".to_string(),
            entry: now.view.queue.entries[row].number,
        }
    }

    fn press(app: &mut App, keys: &str) -> Option<Action> {
        press_with(app, keys, &idle(3))
    }

    /// Presses each key, and gives the action of the last one.
    fn press_with(app: &mut App, keys: &str, now: &Now) -> Option<Action> {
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
            (' ', Command::Toggle),
            ('n', Command::Next),
            ('p', Command::Previous),
            ('s', Command::Stop),
            ('[', Command::SeekBack(Millis(10_000))),
            (']', Command::SeekForward(Millis(30_000))),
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
        assert_eq!(app().key(control_c, &idle(0)), Some(Action::Quit));
    }

    #[test]
    fn control_keys_move_ten_rows() {
        let now = idle(30);
        let mut app = app();
        press(&mut app, "\t");
        for (key, row) in [('d', 10), ('d', 20), ('u', 10), ('a', 10), ('x', 10)] {
            let key = KeyEvent::new(KeyCode::Char(key), KeyModifiers::CONTROL);
            // Above all, it removes nothing.
            assert_eq!(app.key(key, &now), None);
            assert_eq!(app.queue_row(&now.view.queue.entries), row, "{key:?}");
        }
    }

    #[test]
    fn a_released_key_does_nothing() {
        let mut key = KeyEvent::from(KeyCode::Char('q'));
        key.kind = KeyEventKind::Release;
        assert_eq!(app().key(key, &idle(0)), None);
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
        app.key(KeyEvent::from(KeyCode::End), &idle(0));
        let action = app.wanted_page();
        assert!(matches!(action, Some(Action::Browse { start: 200, .. })));
        app.page(0, page(many(50), Some(250)));
        app.key(KeyEvent::from(KeyCode::End), &idle(0));
        assert_eq!(app.level.selected, 249);
        assert_eq!(app.level.load, Load::Complete);

        // A server that never ends.
        let mut app = App::new();
        for _ in 0..200 {
            app.key(KeyEvent::from(KeyCode::End), &idle(0));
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
            app.key(KeyEvent::from(KeyCode::End), &idle(0));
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
        app.page(0, Err("It broke.".to_string()));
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
        assert_eq!(action, Some(Action::Add(id.clone(), AddMode::Append)));
        let action = press(&mut app(), "i");
        assert_eq!(action, Some(Action::Add(id.clone(), AddMode::Next)));
        let action = press(&mut app(), "A");
        assert_eq!(action, Some(Action::Add(id, AddMode::Replace)));

        let id = ObjectId::new("track");
        for (keys, mode) in [
            ("jja", AddMode::Append),
            ("jj\n", AddMode::Append),
            ("jji", AddMode::Next),
            ("jjA", AddMode::Replace),
        ] {
            assert_eq!(press(&mut app(), keys), Some(Action::Add(id.clone(), mode)));
        }
    }

    #[test]
    fn the_right_arrow_only_opens_containers() {
        let now = idle(3);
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

    /// The titles that the filter lets through.
    fn shown(app: &App) -> Vec<&str> {
        let level = &app.level;
        let objects = level.rows.iter().map(|row| &level.objects[*row]);
        objects
            .map(|object| match object {
                Object::Container { title, .. } | Object::Track { title, .. } => title.as_str(),
            })
            .collect()
    }

    fn albums() -> App {
        let mut app = App::new();
        app.wanted_page();
        let objects = vec![
            album("Greatest Hits", "Queen"),
            album("Greatest Hits", "Aerosmith"),
            album("Quiet Nights", "Miles Davis"),
            container("ÉTUDES"),
        ];
        app.page(0, page(objects, Some(4)));
        app
    }

    #[test]
    fn a_filter_shows_what_has_each_word_in_its_title_or_artist() {
        for (text, expected) in [
            (
                "",
                vec!["Greatest Hits", "Greatest Hits", "Quiet Nights", "ÉTUDES"],
            ),
            ("queen hits", vec!["Greatest Hits"]),
            ("  HITS ", vec!["Greatest Hits", "Greatest Hits"]),
            ("qu", vec!["Greatest Hits", "Quiet Nights"]),
            ("étu", vec!["ÉTUDES"]),
            // One word must not go over the end of the title.
            ("hitsqueen", vec![]),
            ("nothing", vec![]),
        ] {
            let mut app = albums();
            press(&mut app, "/");
            press(&mut app, text);
            assert_eq!(shown(&app), expected, "{text:?}");
        }
        // It also finds a track by its title or artist.
        let mut app = app();
        press(&mut app, "/the artist tra");
        assert_eq!(shown(&app), ["track"]);
    }

    #[test]
    fn keys_go_into_the_filter_until_it_is_done() {
        let mut app = albums();
        press(&mut app, "/");
        // Each of these has another meaning outside the filter.
        for key in "q nps[]-+?adDAjkhlr/".chars() {
            assert_eq!(press(&mut app, &key.to_string()), None, "{key}");
        }
        assert_eq!(app.level.filter, "q nps[]-+?adDAjkhlr/");
        assert!(!app.shows_help);
        let control_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.key(control_c, &idle(0)), Some(Action::Quit));

        // Enter keeps the filter, and the keys work again.
        let mut app = albums();
        assert_eq!(press(&mut app, "/hits\n"), None);
        assert!(!app.is_typing);
        assert_eq!(app.level.filter, "hits");
        let action = press(&mut app, "ja");
        let id = ObjectId::new("Greatest Hits");
        assert_eq!(action, Some(Action::Add(id, AddMode::Append)));
        assert_eq!(app.level.selected, 1);
        press(&mut app, "j");
        assert_eq!(app.level.selected, 1, "there is no third row");
        // It can change later.
        press(&mut app, "/ queen");
        assert_eq!(app.level.filter, "hits queen");
        assert_eq!(app.level.selected, 0);
    }

    #[test]
    fn the_filter_goes_away() {
        let code = |app: &mut App, code| app.key(KeyEvent::from(code), &idle(0));
        // The selected album stays selected in the full list.
        for keys in ["/quiet", "/quiet\n"] {
            let mut app = albums();
            press(&mut app, keys);
            assert_eq!((shown(&app), app.level.selected), (vec!["Quiet Nights"], 0));
            assert_eq!(code(&mut app, KeyCode::Esc), None);
            assert_eq!((app.level.rows.len(), app.level.selected), (4, 2));
            assert!(app.level.filter.is_empty() && !app.is_typing);
        }
        // Backspace removes a character, and at the end the filter.
        let mut app = albums();
        press(&mut app, "/qx");
        assert!(shown(&app).is_empty());
        assert_eq!(press(&mut app, "\n"), None);
        assert_eq!(press(&mut app, "a"), None, "nothing is selected");
        press(&mut app, "/");
        code(&mut app, KeyCode::Backspace);
        assert_eq!(shown(&app).len(), 2);
        code(&mut app, KeyCode::Backspace);
        assert!(app.is_typing);
        code(&mut app, KeyCode::Backspace);
        assert!(!app.is_typing);
        // The queue has no filter.
        press(&mut app, "\t/");
        assert!(!app.is_typing && app.note.is_some());
    }

    #[test]
    fn arrows_move_while_the_user_types() {
        let mut app = albums();
        press(&mut app, "/hits");
        app.key(KeyEvent::from(KeyCode::Down), &idle(0));
        assert_eq!(app.level.selected, 1);
        assert!(app.is_typing);
        app.key(KeyEvent::from(KeyCode::Up), &idle(0));
        assert_eq!(app.level.selected, 0);
        press(&mut app, "\t");
        assert!(!app.is_typing && app.focus == Pane::Queue);
    }

    #[test]
    fn a_filter_stays_when_a_container_closes_or_loads_again() {
        let mut app = albums();
        press(&mut app, "/quiet\nl");
        assert_eq!(app.level.title, "Quiet Nights");
        assert!(app.level.filter.is_empty());
        press(&mut app, "h");
        assert_eq!(shown(&app), ["Quiet Nights"]);
        press(&mut app, "r");
        app.wanted_page();
        assert_eq!(app.level.filter, "quiet");
        let number = app.level.number;
        app.page(
            number,
            page(vec![container("x"), container("quiet")], Some(2)),
        );
        assert_eq!(shown(&app), ["quiet"]);
    }

    #[test]
    fn a_filter_loads_the_whole_list() {
        let many = |count| (0..count).map(|_| container("x")).collect::<Vec<_>>();
        let mut app = App::new();
        app.wanted_page();
        app.page(0, page(many(200), Some(401)));
        assert_eq!(app.wanted_page(), None);
        press(&mut app, "/");
        assert!(
            app.wanted_page().is_some(),
            "it can start before the first letter"
        );
        press(&mut app, "last");
        app.page(0, page(many(200), Some(401)));
        assert!(app.wanted_page().is_some());
        app.page(0, page(vec![container("the last")], Some(401)));
        assert_eq!(app.wanted_page(), None);
        assert_eq!(shown(&app), ["the last"]);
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
        let now = idle(3);
        let id = |row: usize| entry(&now, row);
        let cases = [
            ("\t\n", Command::Jump(id(0))),
            ("\tj\n", Command::Jump(id(1))),
            ("\tjjjjd", Command::Remove(id(2))),
            ("\tjJ", Command::MoveDown(id(1))),
            ("\tjjK", Command::MoveUp(id(2))),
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
        assert_eq!(press_with(&mut app, "\ti", &now), None);
        assert!(app.note.is_some());
        press(&mut app, "\t");
        // An empty queue has nothing to do.
        assert_eq!(press_with(&mut app, "\td\n", &idle(0)), None);
    }

    #[test]
    fn the_selection_stays_inside_a_queue_that_gets_shorter() {
        let mut app = app();
        press_with(&mut app, "\tjjjj", &idle(5));
        assert_eq!(app.queue_row(&idle(5).view.queue.entries), 4);
        assert_eq!(app.queue_row(&idle(2).view.queue.entries), 1);
        assert_eq!(app.queue_row(&idle(0).view.queue.entries), 0);
        let now = idle(2);
        let action = press_with(&mut app, "k\n", &now);
        assert_eq!(action, Some(Action::Send(Command::Jump(entry(&now, 0)))));
    }

    /// The rows of a queue in another order, or only some of them.
    fn with_rows(now: &Now, rows: &[usize]) -> Now {
        let mut now = now.clone();
        let entries = rows
            .iter()
            .map(|row| now.view.queue.entries[*row].clone())
            .collect();
        now.view.queue = Arc::new(Queue {
            revision: 1,
            entries,
        });
        now
    }

    #[test]
    fn the_selection_stays_on_a_track_that_moves() {
        let now = idle(4);
        let down = Some(Action::Send(Command::MoveDown(entry(&now, 1))));
        let mut app = app();
        assert_eq!(press_with(&mut app, "\tjJ", &now), down);
        // The second press comes before the screen shows the first one.
        assert_eq!(press_with(&mut app, "J", &now), down);
        let now = with_rows(&now, &[0, 2, 1, 3]);
        assert_eq!(app.queue_row(&now.view.queue.entries), 2);
        assert_eq!(press_with(&mut app, "J", &now), down);
        // The other keys go on from the new row.
        press_with(&mut app, "k", &now);
        assert_eq!(app.queue_row(&now.view.queue.entries), 1);
    }

    #[test]
    fn the_selection_goes_to_the_track_after_a_removed_one() {
        let now = idle(4);
        let remove = |row: usize| Some(Action::Send(Command::Remove(entry(&now, row))));
        let mut app = app();
        assert_eq!(press_with(&mut app, "\tjd", &now), remove(1));
        let shorter = with_rows(&now, &[0, 2, 3]);
        assert_eq!(app.queue_row(&shorter.view.queue.entries), 1);
        assert_eq!(press_with(&mut app, "d", &shorter), remove(2));
        let shorter = with_rows(&now, &[0, 3]);
        assert_eq!(press_with(&mut app, "d", &shorter), remove(3));
    }

    #[test]
    fn shift_with_an_arrow_moves_a_track() {
        let now = idle(3);
        let id = entry(&now, 0);
        let mut app = app();
        for (code, command) in [
            (KeyCode::Down, Command::MoveDown(id.clone())),
            (KeyCode::Up, Command::MoveUp(id)),
        ] {
            app.focus = Pane::Queue;
            let key = KeyEvent::new(code, KeyModifiers::SHIFT);
            assert_eq!(app.key(key, &now), Some(Action::Send(command)));
            // In the library, it moves the selection as before.
            app.focus = Pane::Library;
            assert_eq!(app.key(key, &now), None);
            assert!(app.note.is_none());
        }
        press_with(&mut app, "J", &now);
        assert!(app.note.is_some());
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

    #[test]
    fn without_a_connection_only_the_player_is_out_of_reach() {
        let mut now = idle(3);
        now.lost = Some("It is gone.".to_string());
        for keys in ["a", "n", " ", "+", "s", "\td", "\t\n"] {
            let mut app = app();
            assert_eq!(press_with(&mut app, keys, &now), None, "{keys:?}");
            assert_eq!(app.note, Some(text::NOT_CONNECTED), "{keys:?}");
        }
        let mut app = app();
        press_with(&mut app, "j", &now);
        assert_eq!((app.level.selected, app.note), (1, None));
        assert_eq!(press_with(&mut app, "q", &now), Some(Action::Quit));
    }
}
