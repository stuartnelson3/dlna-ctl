//! Draws the screen. It shows values, and changes nothing.
//!
//! The colours are those of the terminal, so its theme decides. No colour is
//! the only sign of something.

use std::time::{Duration, Instant};

use dlna_ctl_core::protocol::{DisplayText, Object};
use dlna_ctl_core::queue::Track;
use dlna_ctl_core::snapshot::{CurrentTrack, Playback, Snapshot};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Clear, Paragraph, Row, Table};

use crate::app::{App, Level, Load, Pane};
use crate::text;

/// The width of `1:02:05`.
const TIME_WIDTH: u16 = 7;

const HELP: [(&str, &str); 22] = [
    ("j k, arrows", "Move. Home and End too"),
    (
        "[ctrl]+d [ctrl]+u",
        "Move 10 rows. Page Down and Page Up too",
    ),
    (
        "[enter]",
        "Open a container, add a track, or play from the queue",
    ),
    ("l, right", "Open a container"),
    ("h, left", "Go up one level. [backspace] too"),
    ("a", "Add the track, or all tracks of the container"),
    ("i", "The same, but directly after the current track"),
    ("A", "Replace the queue, and play"),
    ("r", "Read this list again"),
    ("/", "Filter this list. [enter] keeps it, [esc] clears it"),
    ("[tab]", "Go to the other side"),
    ("d", "Remove from the queue"),
    ("D", "Clear the queue, and stop"),
    ("J K", "Move the track down or up in the queue"),
    ("", ""),
    ("[space]", "Play or pause"),
    ("n p", "Next or previous track"),
    ("[ and ]", "Go back 10 seconds, or forward 30"),
    ("- +", "Volume"),
    ("s", "Stop"),
    ("?", "This help"),
    ("q", "Stop the music and quit"),
];

pub fn draw(frame: &mut Frame, app: &App, now: &Snapshot, time: Instant) {
    let [panes, status] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(4)]).areas(frame.area());
    let [library, queue] = Layout::horizontal([Constraint::Fill(1); 2]).areas(panes);
    draw_library(frame, library, app);
    draw_queue(frame, queue, app, now);
    draw_status(frame, status, app, now, time);
    if app.shows_help {
        draw_help(frame);
    }
}

fn pane(title: String, has_focus: bool) -> Block<'static> {
    let block = Block::bordered().border_type(BorderType::Rounded);
    if has_focus {
        block.title(title.bold()).border_style(Color::Cyan)
    } else {
        block.title(title).border_style(Modifier::DIM)
    }
}

fn selected(has_focus: bool) -> Style {
    if has_focus {
        Modifier::REVERSED.into()
    } else {
        Modifier::UNDERLINED.into()
    }
}

/// The first row to show, so that `row` is in the middle where possible.
fn first_row(row: usize, height: usize, length: usize) -> usize {
    row.saturating_sub(height / 2)
        .min(length.saturating_sub(height))
}

fn draw_library(frame: &mut Frame, area: Rect, app: &App) {
    let has_focus = app.focus == Pane::Library;
    let level = &app.level;
    let title = match app.parents.last() {
        Some(parent) if !app.parents.is_empty() && app.parents.len() > 1 => {
            format!(" {} / {} ", parent.title, level.title)
        }
        _ => format!(" {} ", level.title),
    };
    let mut block = pane(title, has_focus);
    let inner = block.inner(area);
    let has_filter = !level.filter.is_empty();
    let count = level.rows.len();
    if count > inner.height.into() || (has_filter && count > 0) {
        let total = match level.total {
            Some(total) if !has_filter => count.max(total as usize),
            _ => count,
        };
        let place = format!(" {} of {total} ", level.selected + 1);
        block = block.title_bottom(Line::from(place).right_aligned());
    }
    frame.render_widget(block, area);

    let filter_height = u16::from(has_filter || app.is_typing);
    let [filter, inner] =
        Layout::vertical([Constraint::Length(filter_height), Constraint::Min(0)]).areas(inner);
    draw_filter(frame, filter, app);
    let [list, message] = match library_message(level) {
        Some(_) if count == 0 => [Rect::default(), inner],
        Some(_) => Layout::vertical([Constraint::Min(0), Constraint::Length(2)]).areas(inner),
        None => [inner, Rect::default()],
    };
    let first = first_row(level.selected, list.height.into(), count);
    let objects = level.rows.iter().map(|place| &level.objects[*place]);
    let shown: Vec<_> = (first..)
        .zip(objects.skip(first))
        .take(list.height.into())
        .map(|(index, object)| (index, library_cells(object, &level.title)))
        .collect();
    let longest = shown.iter().map(|(_, (_, right))| right.len()).max();
    let rows = shown.into_iter().map(|(index, (left, right))| {
        let right = Line::from(right).right_aligned().dim();
        let row = Row::new([left, right]);
        if index == level.selected {
            row.style(selected(has_focus))
        } else {
            row
        }
    });
    let longest = u16::try_from(longest.unwrap_or(0)).unwrap_or(u16::MAX);
    let widths = [Constraint::Fill(1), Constraint::Length(longest)];
    frame.render_widget(Table::new(rows, widths), list);
    if let Some(text) = library_message(level) {
        let style = match level.load {
            Load::Failed(_) => Style::from(Color::Red),
            _ => Modifier::DIM.into(),
        };
        let text = Paragraph::new(text).wrap(ratatui::widgets::Wrap { trim: true });
        frame.render_widget(text.style(style), message);
    }
}

/// The text of the filter. If it is too long, its end is on the screen.
fn draw_filter(frame: &mut Frame, area: Rect, app: &App) {
    let mut line = Line::from(vec!["/".dim(), app.level.filter.as_str().into()]);
    if app.is_typing {
        line.push_span(" ".reversed());
    }
    let hidden = line.width().saturating_sub(area.width.into());
    let hidden = u16::try_from(hidden).unwrap_or(u16::MAX);
    frame.render_widget(Paragraph::new(line).scroll((0, hidden)), area);
}

/// What the user must know about a list that is not complete.
fn library_message(level: &Level) -> Option<String> {
    match &level.load {
        Load::Loading if level.rows.is_empty() => Some("Loading...".to_string()),
        Load::Complete if level.objects.is_empty() => Some("Nothing is here.".to_string()),
        Load::Complete if level.rows.is_empty() => Some("Nothing matches.".to_string()),
        Load::Failed(error) => Some(format!(
            "{} Press [r] to try again.",
            text::library_error(error)
        )),
        Load::Partial | Load::Loading | Load::Complete => None,
    }
}

/// The text on the left and on the right of a row.
fn library_cells<'a>(object: &'a Object, list_title: &str) -> (Line<'a>, String) {
    match object {
        Object::Container(container) => {
            let mut title = Line::from(container.title.as_str());
            // In the list of an artist, each row would say the same.
            let artist = container.artist.as_ref().map(DisplayText::as_str);
            if let Some(artist) = artist.filter(|artist| *artist != list_title) {
                title.push_span(" · ".dim());
                title.push_span(artist.dim());
            }
            let count = container.child_count;
            let count = count.map_or(String::new(), |count| count.to_string());
            (title, format!("{count} >"))
        }
        Object::Item(item) => match &item.resource {
            Ok(resource) => {
                let duration = resource.duration.map(text::time).unwrap_or_default();
                (Line::from(item.title.as_str()), duration)
            }
            Err(_) => (Line::from(item.title.as_str()).dim(), "no file".to_string()),
        },
    }
}

fn draw_queue(frame: &mut Frame, area: Rect, app: &App, now: &Snapshot) {
    let has_focus = app.focus == Pane::Queue;
    let count = now.queue.len();
    let title = match now.queue_index {
        Some(index) => format!(" Queue, {} of {count} ", index + 1),
        None => format!(" Queue, {count} "),
    };
    let block = pane(title, has_focus);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if count == 0 {
        let text = "Press [a] on an album to add it.";
        frame.render_widget(Paragraph::new(text).dim(), inner);
        return;
    }

    let row = app.queue_row(&now.queue);
    // Without the focus, follow the music.
    let shown = if has_focus {
        row
    } else {
        now.queue_index.unwrap_or(row)
    };
    let first = first_row(shown, inner.height.into(), count);
    let coming = now.coming.as_ref().map(|place| place.entry.id);
    let rows = (first..)
        .zip(now.queue.iter().skip(first))
        .take(inner.height.into())
        .map(|(index, entry)| {
            let is_current = now.queue_index == Some(index);
            let is_coming = !is_current && coming == Some(entry.id);
            let Track { item, resource } = &*entry.track;
            let duration = resource.duration.map(text::time).unwrap_or_default();
            let table_row = Row::new([
                Cell::from(match () {
                    () if is_current => ">",
                    () if is_coming => "»",
                    () => "",
                }),
                Cell::from(item.title.as_str()),
                Cell::from(Line::from(duration).right_aligned().dim()),
            ]);
            let style = if has_focus && index == row {
                selected(has_focus)
            } else {
                Style::default()
            };
            table_row.style(if is_current { style.bold() } else { style })
        });
    let widths = [
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(TIME_WIDTH),
    ];
    frame.render_widget(Table::new(rows, widths), inner);
}

fn draw_status(frame: &mut Frame, area: Rect, app: &App, now: &Snapshot, time: Instant) {
    let [track, progress, format, message] =
        Layout::vertical([Constraint::Length(1); 4]).areas(area);
    let volume = match now.volume {
        Some(volume) => format!("  volume {volume}"),
        None => "  volume ?".to_string(),
    };
    let width = u16::try_from(volume.len()).unwrap_or(0);
    let [progress, right] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(width)]).areas(progress);
    frame.render_widget(Line::from(volume), right);

    frame.render_widget(track_line(now), track);
    if let Some(current) = &now.current {
        let position = shown_position(now, current, time);
        let line = progress_line(position, current.duration, progress.width);
        frame.render_widget(line, progress);
        if let Some(source) = text::source(&current.entry.track.resource.source_format) {
            frame.render_widget(Line::from(source).dim(), format);
        }
    }
    if let Some(next) = text::next(now.next) {
        // It lies over the format if there is not enough room for both.
        let width = u16::try_from(next.len() + 2).unwrap_or(0);
        let [_, right] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(width)]).areas(format);
        frame.render_widget(Clear, right);
        frame.render_widget(Line::from(next).right_aligned(), right);
    }
    frame.render_widget(message_line(app, now, message.width), message);
}

fn track_line(now: &Snapshot) -> Line<'_> {
    let state = match now.playback {
        Playback::Idle => return "Nothing plays".dim().into(),
        Playback::OtherApp => return "Another app uses the amplifier".yellow().into(),
        Playback::Starting => "Starting ".yellow(),
        Playback::Waiting => "Waiting ".yellow(),
        Playback::Playing => "Playing ".green(),
        Playback::Paused => "Paused ".yellow(),
        Playback::Stopped => "Stopped ".into(),
    };
    let mut line = Line::from(state.bold());
    if let Some(current) = &now.current {
        let item = &current.entry.track.item;
        line.push_span(Span::from(item.title.as_str()).bold());
        for part in [&item.artist, &item.album].into_iter().flatten() {
            line.push_span(" - ".dim());
            line.push_span(part.as_str());
        }
    }
    line
}

/// During a seek this is the target, although the old sound plays on. So a key
/// press has an effect at once.
fn shown_position(now: &Snapshot, current: &CurrentTrack, time: Instant) -> Option<Duration> {
    match (&now.coming, now.seek_from) {
        (Some(place), Some(_)) => Some(place.position),
        _ => current.position.map(|position| position.estimate(time)),
    }
}

/// `1:02 ━━━━━━──────── 3:20`. Without a length there is no bar.
fn progress_line(
    position: Option<Duration>,
    duration: Option<Duration>,
    width: u16,
) -> Line<'static> {
    let Some(duration) = duration.filter(|duration| !duration.is_zero()) else {
        return Line::from(position.map(text::time).unwrap_or_default());
    };
    let position = position.map(|position| position.min(duration));
    let left = position.map_or("-:--".to_string(), text::time);
    let right = text::time(duration);
    let room = usize::from(width).saturating_sub(left.len() + right.len() + 2);
    let part = position.map_or(0.0, |position| position.div_duration_f64(duration));
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let done = ((room as f64 * part) as usize).min(room);
    Line::from(vec![
        format!("{left} ").into(),
        "━".repeat(done).cyan(),
        "─".repeat(room - done).dim(),
        format!(" {right}").into(),
    ])
}

/// The most important thing to say now, or a reminder of some keys.
fn message_line(app: &App, now: &Snapshot, width: u16) -> Line<'static> {
    if let Some(note) = app.note {
        return note.yellow().into();
    }
    if let Some(error) = &now.error {
        return text::player_error(error).red().into();
    }
    if now.is_offline {
        return "The amplifier does not answer.".red().into();
    }
    if now.adding > 0 {
        return "Adding tracks...".yellow().into();
    }
    if now.playback == Playback::Waiting {
        return "The media server is away. The music goes on when it is back."
            .yellow()
            .into();
    }
    if let Some(place) = &now.coming {
        return text::coming(place, now.seek_from).yellow().into();
    }
    key_line(app, now, width)
}

/// The keys that are useful on this side. The help has all of them, so it
/// stays when there is not enough room.
fn key_line(app: &App, now: &Snapshot, width: u16) -> Line<'static> {
    let space = match now.playback {
        Playback::Starting | Playback::Waiting | Playback::Playing => "pause",
        _ => "play",
    };
    let has_filter = !app.level.filter.is_empty();
    let (own, other_side): (&[_], _) = match app.focus {
        Pane::Library if has_filter => (
            &[
                ("esc", "show all"),
                ("a", "add"),
                ("i", "play next"),
                ("A", "play now"),
            ],
            "queue",
        ),
        Pane::Library => (
            &[("a", "add"), ("i", "play next"), ("A", "play now")],
            "queue",
        ),
        Pane::Queue if now.queue.is_empty() => (&[], "library"),
        Pane::Queue => (
            &[("d", "remove"), ("D", "clear"), ("J K", "move")],
            "library",
        ),
    };
    let mut keys = own.to_vec();
    keys.push(("tab", other_side));
    if app.focus == Pane::Library {
        keys.push(("/", "find"));
    }
    // The first one to go, because many players have this key.
    keys.push(("space", space));
    let mut last = [("?", "help"), ("q", "quit")];
    if app.is_typing {
        // All other keys go into the filter.
        keys.clear();
        last = [("enter", "keep the filter"), ("esc", "show all")];
    }
    loop {
        let shown = keys.iter().chain(&last);
        let texts: Vec<_> = shown
            .map(|(key, meaning)| (format!("[{key}]"), format!(" {meaning}")))
            .collect();
        let length: usize = texts.iter().map(|(a, b)| a.len() + b.len() + 2).sum();
        // There is no space after the last one.
        if length <= usize::from(width) + 2 || keys.pop().is_none() {
            let spans = texts
                .into_iter()
                .flat_map(|(key, meaning)| [key.into(), meaning.dim(), "  ".into()]);
            return Line::from_iter(spans);
        }
    }
}

fn draw_help(frame: &mut Frame) {
    let screen = frame.area();
    let height = u16::try_from(HELP.len() + 2).unwrap_or(u16::MAX);
    let [area] = Layout::vertical([Constraint::Length(height)])
        .flex(ratatui::layout::Flex::Center)
        .areas(screen);
    let [area] = Layout::horizontal([Constraint::Length(74)])
        .flex(ratatui::layout::Flex::Center)
        .areas(area);
    let rows = HELP.map(|(keys, meaning)| Row::new([keys.bold(), meaning.into()]));
    let widths = [Constraint::Length(17), Constraint::Fill(1)];
    let table = Table::new(rows, widths).block(pane(" Keys ".to_string(), true));
    frame.render_widget(Clear, area);
    frame.render_widget(table, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Action;
    use crate::test_support::{album, container, item, snapshot, unplayable_item};
    use dlna_ctl_core::library::LibraryError;
    use dlna_ctl_core::player::PlayerError;
    use dlna_ctl_core::protocol::Page;
    use dlna_ctl_core::snapshot::{GapReason, NextTrack, Position};
    use dlna_ctl_core::stream::Place;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent};

    fn screen(app: &App, now: &Snapshot, time: Instant, size: (u16, u16)) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
        terminal.draw(|frame| draw(frame, app, now, time)).unwrap();
        let buffer = terminal.backend().buffer();
        let rows = buffer.content().chunks(size.0.into());
        rows.map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    fn text_of(app: &App, now: &Snapshot) -> String {
        screen(app, now, Instant::now(), (80, 24)).join("\n")
    }

    fn app(objects: Vec<Object>) -> App {
        let mut app = App::new();
        app.wanted_page();
        app.page(
            0,
            Ok(Page {
                objects,
                total: None,
            }),
        );
        app
    }

    /// Track 2 of 3 plays, one minute from its start.
    fn playing(time: Instant) -> Snapshot {
        let mut now = snapshot(3);
        now.playback = Playback::Playing;
        now.queue_index = Some(1);
        now.next = NextTrack::NoGap;
        now.current = Some(CurrentTrack {
            entry: now.queue[1].clone(),
            position: Some(Position {
                reported: Duration::from_secs(60),
                at: time,
                is_moving: true,
            }),
            duration: Some(Duration::from_secs(200)),
        });
        now
    }

    #[test]
    fn everything_fits_on_80_by_24() {
        let time = Instant::now();
        let app = app(vec![
            container("Albums"),
            Object::Item(item("A Track")),
            Object::Item(unplayable_item("Broken")),
        ]);
        let now = playing(time);
        let rows = screen(&app, &now, time + Duration::from_secs(2), (80, 24));
        let expected = [
            "╭ Library ─────────────────────────────╮╭ Queue, 2 of 3 ───────────────────────╮",
            "│Albums                            12 >││  track 1                         3:20│",
            "│A Track                           3:20││> track 2                         3:20│",
            "│Broken                         no file││  track 3                         3:20│",
        ];
        assert_eq!(rows[..4], expected);
        let status = [
            "Playing track 2 - The Artist - The Album                                        ",
            "1:02 ━━━━━━━━━━━━━━━━━━─────────────────────────────────────────  3:20  volume 24",
            "source: FLAC 24-bit / 192 kHz, 5204 kbps                            next: no gap",
            "[a] add  [i] play next  [A] play now  [tab] queue  [/] find  [?] help  [q] quit ",
        ];
        assert_eq!(rows[20], status[0]);
        assert!(rows[21].starts_with("1:02 ━") && rows[21].ends_with(" 3:20  volume 24"));
        assert_eq!(rows[22], status[2]);
        assert_eq!(rows[23], status[3]);
    }

    #[test]
    fn an_album_shows_its_artist() {
        let mut app = app(vec![
            album("Greatest Hits", "Queen"),
            album("Greatest Hits", "A Band With a Long Name"),
            album("A Title That Needs Almost All Room", "Queen"),
            container("No Artist"),
        ]);
        let list = |app: &App| {
            let rows = screen(app, &snapshot(0), Instant::now(), (80, 24));
            let left = |row: &String| row.chars().take(40).collect::<String>();
            rows[1..5].iter().map(left).collect::<Vec<_>>()
        };
        // The title has more of the room than the artist.
        assert_eq!(
            list(&app),
            [
                "│Greatest Hits · Queen             12 >│",
                "│Greatest Hits · A Band With a Lon 12 >│",
                "│A Title That Needs Almost All Roo 12 >│",
                "│No Artist                         12 >│",
            ]
        );
        // In the list of an artist, each row would say the same.
        app.level.title = "Queen".to_string();
        let rows = list(&app);
        assert!(!rows[0].contains("Queen"));
        assert!(rows[1].contains("A Band"));
    }

    #[test]
    fn each_side_shows_its_own_keys() {
        let mut app = app(vec![]);
        app.focus = Pane::Queue;
        let last_row = |now: &Snapshot| {
            let rows = screen(&app, now, Instant::now(), (90, 24));
            rows[23].trim_end().to_string()
        };
        assert_eq!(
            last_row(&snapshot(1)),
            "[d] remove  [D] clear  [J K] move  [tab] library  [space] play  [?] help  [q] quit"
        );
        assert!(last_row(&playing(Instant::now())).contains("[space] pause"));
        // There is nothing to remove.
        assert_eq!(
            last_row(&snapshot(0)),
            "[tab] library  [space] play  [?] help  [q] quit"
        );
    }

    #[test]
    fn a_small_window_still_shows_the_way_to_the_help() {
        let now = playing(Instant::now());
        for (width, expected) in [
            (
                94,
                "[a] add  [i] play next  [A] play now  [tab] queue  [/] find  [space] pause  [?] help  [q] quit",
            ),
            (
                78,
                "[a] add  [i] play next  [A] play now  [tab] queue  [?] help  [q] quit",
            ),
            (30, "[a] add  [?] help  [q] quit"),
            (20, "[?] help  [q] quit"),
        ] {
            let rows = screen(&app(vec![]), &now, Instant::now(), (width, 24));
            assert_eq!(rows[23].trim_end(), expected);
        }
    }

    #[test]
    fn a_filter_shows_what_the_user_typed() {
        let mut app = app(vec![
            album("Greatest Hits", "Queen"),
            container("Night Bus"),
            album("Greatest Hits", "Aerosmith"),
        ]);
        app.level.load = Load::Complete;
        let type_in = |app: &mut App, text: &str| {
            for key in text.chars() {
                app.key(KeyEvent::from(KeyCode::Char(key)), &snapshot(0));
            }
        };
        let rows = |app: &App| {
            let rows = screen(app, &snapshot(0), Instant::now(), (80, 24));
            let left = |row: &String| row.chars().take(40).collect::<String>();
            let list: Vec<_> = rows[1..5].iter().map(left).collect();
            (list, left(&rows[19]), rows[23].trim_end().to_string())
        };
        assert!(rows(&app).2.contains("[/] find"));
        type_in(&mut app, "/hits");
        let (list, bottom, keys) = rows(&app);
        assert_eq!(
            list,
            [
                "│/hits                                 │",
                "│Greatest Hits · Queen             12 >│",
                "│Greatest Hits · Aerosmith         12 >│",
                "│                                      │",
            ]
        );
        assert_eq!(bottom, "╰────────────────────────────── 1 of 2 ╯");
        assert_eq!(keys, "[enter] keep the filter  [esc] show all");

        // The end of a long text matters most.
        type_in(&mut app, &format!("{}END", "x".repeat(50)));
        let (list, bottom, _) = rows(&app);
        assert!(list[0].ends_with("xEND │"), "{list:?}");
        assert!(list[1].contains("Nothing matches."), "{list:?}");
        assert!(!bottom.contains("of"));

        app.key(KeyEvent::from(KeyCode::Enter), &snapshot(0));
        assert!(rows(&app).2.starts_with("[esc] show all  [a] add"));
        app.key(KeyEvent::from(KeyCode::Esc), &snapshot(0));
        assert!(rows(&app).0[1].contains("Night Bus"));
    }

    #[test]
    fn a_long_list_shows_where_you_are() {
        let mut app = app((0..100).map(|_| container("x")).collect());
        app.key(KeyEvent::from(KeyCode::PageDown), &snapshot(0));
        assert!(text_of(&app, &snapshot(0)).contains("─ 11 of 100 ╯"));
        app.level.total = Some(1028);
        assert!(text_of(&app, &snapshot(0)).contains("─ 11 of 1028 ╯"));
        let short = super::tests::app(vec![container("x")]);
        assert!(!text_of(&short, &snapshot(0)).contains(" of "));
    }

    #[test]
    fn the_longest_words_fit_too() {
        let time = Instant::now();
        let mut now = playing(time);
        now.next = NextTrack::Gap(GapReason::ChangedTooLate);
        now.volume = Some(100);
        let text = text_of(&app(vec![]), &now);
        assert!(text.contains("source: FLAC 24-bit / 192 kHz, 5204 kbps"));
        assert!(text.contains("next: gap, changed too late"));
        assert!(text.contains("volume 100"));
    }

    #[test]
    fn no_text_claims_an_output_format() {
        let text = text_of(&app(vec![]), &playing(Instant::now())).to_lowercase();
        assert!(!text.contains("output"));
    }

    #[test]
    fn the_bar_shows_the_part_that_played() {
        let time = Instant::now();
        let mut current = playing(time).current.unwrap();
        let line = |current: &CurrentTrack, later: u64| {
            let time = time + Duration::from_secs(later);
            let position = shown_position(&snapshot(0), current, time);
            progress_line(position, current.duration, 30).to_string()
        };
        // 20 columns for 200 seconds.
        assert_eq!(line(&current, 0), "1:00 ━━━━━━────────────── 3:20");
        assert_eq!(line(&current, 41), "1:41 ━━━━━━━━━━────────── 3:20");
        // An estimate never goes past the end.
        assert_eq!(line(&current, 900), "3:20 ━━━━━━━━━━━━━━━━━━━━ 3:20");
        current.duration = None;
        assert_eq!(line(&current, 0), "1:00");
        current.duration = Some(Duration::ZERO);
        assert_eq!(line(&current, 0), "1:00");
        current.duration = Some(Duration::from_secs(200));
        current.position = None;
        assert_eq!(line(&current, 0), "-:-- ──────────────────── 3:20");
    }

    #[test]
    fn no_size_of_the_terminal_is_a_problem() {
        let time = Instant::now();
        let mut app = app((0..50).map(|_| container("x")).collect());
        let now = playing(time);
        for shows_help in [false, true] {
            app.shows_help = shows_help;
            for width in [1, 2, 3, 5, 10, 20, 41, 79, 200] {
                for height in [1, 2, 3, 4, 5, 6, 7, 10, 24] {
                    screen(&app, &now, time, (width, height));
                }
            }
        }
    }

    #[test]
    fn a_long_list_keeps_the_selection_on_the_screen() {
        for (row, expected) in [(0, 0), (4, 0), (5, 0), (6, 1), (50, 45), (95, 90), (99, 90)] {
            assert_eq!(first_row(row, 10, 100), expected, "row {row}");
        }
        assert_eq!(first_row(2, 10, 3), 0);

        let mut app = app((0..100).map(|n| container(&format!("album {n}"))).collect());
        for _ in 0..50 {
            app.key(KeyEvent::from(KeyCode::Down), &snapshot(0));
            let selected = format!("album {} ", app.level.selected);
            assert!(text_of(&app, &snapshot(0)).contains(&selected));
        }
    }

    #[test]
    fn a_long_queue_follows_the_music() {
        let mut now = snapshot(100);
        now.queue_index = Some(70);
        assert!(text_of(&app(vec![]), &now).contains("> track 71 "));
    }

    #[test]
    fn a_skip_shows_what_comes() {
        let mut now = playing(Instant::now());
        let place = |index: usize, position| Place {
            entry: now.queue[index].clone(),
            position: Duration::from_secs(position),
        };
        let (skip, seek, again) = (place(0, 0), place(1, 135), place(1, 0));
        let skip_and_seek = place(0, 30);
        let from = Some(Duration::from_secs(60));
        let title = |place: &Place| place.entry.track.item.title.to_string();
        for (coming, seek_from, expected, mark) in [
            (skip.clone(), None, format!("Soon: {} ", title(&skip)), "»"),
            (
                skip_and_seek,
                None,
                format!("Soon: {}, 0:30 ", title(&skip)),
                "»",
            ),
            (seek, from, "Soon: 2:15 (+1:15) ".to_string(), ">"),
            (place(1, 50), from, "Soon: 0:50 (-0:10) ".to_string(), ">"),
            (
                again.clone(),
                from,
                format!("Soon: {} ", title(&again)),
                ">",
            ),
        ] {
            let marked = format!("{mark} {}", title(&coming));
            let target = text::time(coming.position);
            now.coming = Some(coming);
            now.seek_from = seek_from;
            let text = text_of(&app(vec![]), &now);
            // The bar goes to the target of a seek at once.
            if seek_from.is_some() {
                assert!(text.contains(&format!("\n{target} ")), "{text}");
            } else {
                assert!(text.contains("1:00 ━"), "{text}");
            }
            assert!(text.contains(&expected), "{text}");
            assert!(text.contains(&marked), "{text}");
        }
    }

    #[test]
    fn a_wait_for_the_media_server_is_not_an_error() {
        let app = app(vec![]);
        let mut now = snapshot(0);
        now.playback = Playback::Waiting;
        let text = text_of(&app, &now);
        assert!(text.contains("Waiting"), "{text}");
        assert!(text.contains("The media server is away."), "{text}");
    }

    #[test]
    fn problems_are_told_in_words() {
        let app = app(vec![]);
        let mut now = snapshot(0);
        now.is_offline = true;
        assert!(text_of(&app, &now).contains("The amplifier does not answer."));
        now.error = Some(PlayerError::NeverOpened);
        assert!(text_of(&app, &now).contains("A firewall can be the cause."));
        now.playback = Playback::OtherApp;
        assert!(text_of(&app, &now).contains("Another app uses the amplifier"));

        let mut app = App::new();
        let Some(Action::Browse { level, .. }) = app.wanted_page() else {
            panic!("no first page");
        };
        assert!(text_of(&app, &snapshot(0)).contains("Loading..."));
        app.page(level, Err(LibraryError::Closed));
        assert!(text_of(&app, &snapshot(0)).contains("Press [r]"));
    }

    #[test]
    fn the_help_names_every_key() {
        let mut app = app(vec![]);
        app.shows_help = true;
        let text = text_of(&app, &snapshot(0));
        for (keys, meaning) in HELP {
            assert!(text.contains(keys) && text.contains(meaning), "{keys}");
        }
    }

    #[test]
    fn a_title_cannot_leave_its_place() {
        let title = "wide 音楽 🎵 ".repeat(20);
        let app = app(vec![Object::Item(item(&title))]);
        let rows = screen(&app, &snapshot(0), Instant::now(), (80, 24));
        assert!(rows[1].contains("3:20│"));
    }
}
