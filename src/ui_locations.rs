//! The list behind "Find References" and every "Go to" with several answers.
//! It is one of the quick pickers: each row shows the source line, and typing
//! narrows the list.
use crate::app::App;
use crate::text_input::TextInputId;
use crossterm::event::{KeyCode, KeyModifiers};
use lsp_types::Location;
use std::collections::{HashMap, HashSet};

/// Source lines are read from disk only for lists people look through.
const MAX_FILES: usize = 100;
const MAX_FILE: u64 = 2 * 1024 * 1024;
const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// What a language extension says about one location.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Note {
    pub kind: String,
    pub text: String,
}

#[derive(Debug)]
pub(crate) struct Entry {
    pub location: Location,
    pub note: Note,
    /// `core.sv:12`
    pub place: String,
    /// The path in the workspace.
    pub path: String,
}

#[derive(Default)]
pub(crate) struct Locations {
    pub active: bool,
    pub title: &'static str,
    pub entries: Vec<Entry>,
    pub filtered: Vec<usize>,
    pub selected: usize,
    pub query: String,
    pub cursor: usize,
    pub anchor: Option<usize>,
    /// The title for the answer on its way.
    pub pending: &'static str,
}

impl Locations {
    pub(crate) fn close(&mut self) {
        *self = Self {
            pending: self.pending,
            ..Self::default()
        };
    }

    pub(crate) fn filter(&mut self) {
        let words: Vec<_> = self
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.filtered = (0..self.entries.len())
            .filter(|&i| {
                let e = &self.entries[i];
                let text = format!("{}\n{}\n{}\n{}", e.note.text, e.place, e.path, e.note.kind)
                    .to_lowercase();
                words.iter().all(|w| text.contains(w))
            })
            .collect();
        self.selected = 0;
    }

    pub(crate) fn entry(&self, row: usize) -> Option<&Entry> {
        self.entries.get(*self.filtered.get(row)?)
    }
}

/// The characters of a row that the filter's words cover.
pub(crate) fn matches(text: &str, query: &str) -> Vec<usize> {
    let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
    let text: Vec<char> = text.chars().map(lower).collect();
    let mut hit = vec![false; text.len()];
    for word in query.split_whitespace() {
        let word: Vec<char> = word.chars().map(lower).collect();
        for at in 0..(text.len() + 1).saturating_sub(word.len()) {
            if text[at..at + word.len()] == word[..] {
                hit[at..at + word.len()].fill(true);
            }
        }
    }
    (0..hit.len()).filter(|&i| hit[i]).collect()
}

/// The same place can be listed twice, such as by two overlapping projects.
pub(crate) fn distinct(locations: &mut Vec<Location>, notes: &mut Vec<Note>) {
    if notes.len() != locations.len() {
        notes.clear();
        notes.resize(locations.len(), Note::default());
    }
    let mut seen = HashSet::new();
    let keep: Vec<bool> = locations
        .iter()
        .map(|l| {
            let at = l.range.start;
            seen.insert((l.uri.clone(), at.line, at.character))
        })
        .collect();
    let mut index = 0;
    locations.retain(|_| {
        index += 1;
        keep[index - 1]
    });
    index = 0;
    notes.retain(|_| {
        index += 1;
        keep[index - 1]
    });
}

pub(crate) fn open(app: &mut App, title: &'static str, locations: Vec<Location>, notes: Vec<Note>) {
    let mut entries: Vec<_> = locations
        .into_iter()
        .zip(notes)
        .map(|(location, note)| {
            let line = location.range.start.line + 1;
            let (name, path) = match location.uri.to_file_path() {
                Ok(path) => (
                    crate::remote::workspace::name_label(&path).into_owned(),
                    crate::remote::workspace::path_label_in(&path, &app.explorer.root),
                ),
                Err(()) => (
                    location.uri.path().to_owned(),
                    location.uri.path().to_owned(),
                ),
            };
            Entry {
                note,
                place: format!("{name}:{line}"),
                path: format!("{path}:{line}"),
                location,
            }
        })
        .collect();
    // Files of the same name are told apart by the folders they differ in.
    let mut places: HashMap<String, HashSet<&str>> = HashMap::new();
    for entry in &entries {
        let name = entry.place.rsplit_once(':').map_or("", |(name, _)| name);
        let file = entry.path.rsplit_once(':').map_or("", |(path, _)| path);
        places.entry(name.to_owned()).or_default().insert(file);
    }
    let longer: Vec<_> = entries
        .iter()
        .map(|entry| {
            let name = entry.place.rsplit_once(':')?.0;
            let (file, line) = entry.path.rsplit_once(':')?;
            let twins: Vec<_> = places.get(name)?.iter().filter(|p| **p != file).collect();
            if twins.is_empty() {
                return None;
            }
            let starts = file.rmatch_indices(['/', '\\']).map(|(at, _)| at + 1);
            let short = starts.skip(1).find_map(|at| {
                let tail = &file[at..];
                let same = |p: &&&str| {
                    p.strip_suffix(tail)
                        .is_some_and(|rest| rest.is_empty() || rest.ends_with(['/', '\\']))
                };
                (!twins.iter().any(|p| same(&p))).then_some(tail)
            });
            Some(format!("{}:{line}", short.unwrap_or(file)))
        })
        .collect();
    for (entry, place) in entries.iter_mut().zip(longer) {
        if let Some(place) = place {
            entry.place = place;
        }
    }
    read_lines(app, &mut entries);
    // The provider's kinds describe the list better than the command does.
    let all = |kinds: &[&str]| entries.iter().all(|e| kinds.contains(&&*e.note.kind));
    let title = if title == "References" {
        title
    } else if all(&["instance"]) {
        "Instances"
    } else if all(&["write", "output"]) {
        "Assignments"
    } else if all(&["write", "output", "input", "connection", "parameter"]) {
        "Drivers"
    } else if entries
        .iter()
        .any(|e| matches!(&*e.note.kind, "read" | "instance"))
    {
        "Uses"
    } else {
        title
    };
    let pending = app.locations.pending;
    app.locations = Locations {
        active: true,
        title,
        entries,
        pending,
        ..Locations::default()
    };
    app.locations.filter();
}

fn read_lines(app: &App, entries: &mut [Entry]) {
    let clean = |line: &str| -> String {
        line.trim()
            .chars()
            .take(400)
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect()
    };
    let mut files: HashMap<_, Vec<usize>> = HashMap::new();
    for (i, entry) in entries.iter_mut().enumerate() {
        if entry.note.text.is_empty() {
            if let Ok(path) = entry.location.uri.to_file_path() {
                files.entry(path).or_default().push(i);
            }
        } else {
            entry.note.text = clean(&entry.note.text);
        }
    }
    let mut budget = MAX_BYTES;
    for (path, wanted) in files.into_iter().take(MAX_FILES) {
        let open = app
            .tabs
            .iter()
            .map(|tab| &tab.editor)
            .find(|ed| ed.file_path.as_deref() == Some(&path) && !ed.bg_loading);
        if let Some(editor) = open {
            for i in wanted {
                let line = entries[i].location.range.start.line as usize;
                if line < editor.rope.len_lines() {
                    let text: String = editor.rope.line(line).chars().take(2000).collect();
                    entries[i].note.text = clean(&text);
                }
            }
            continue;
        }
        if app.remote_workspace.is_some() {
            continue;
        }
        let size = std::fs::metadata(&path)
            .map_or(u64::MAX, |m| if m.is_file() { m.len() } else { u64::MAX });
        if size > MAX_FILE.min(budget) {
            continue;
        }
        budget -= size;
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<_> = text.lines().collect();
        for i in wanted {
            if let Some(line) = lines.get(entries[i].location.range.start.line as usize) {
                entries[i].note.text = clean(line);
            }
        }
    }
}

/// Open a location and make it one step of the navigation history.
pub(crate) fn go(app: &mut App, location: &Location) {
    let Ok(path) = location.uri.to_file_path() else {
        return;
    };
    app.push_nav_history();
    app.open_file(&path);
    if let Some(ed) = app.editor_mut() {
        ed.clear_selection();
        ed.set_lsp_cursor(
            location.range.start.line as usize,
            location.range.start.character,
        );
        ed.center_cursor();
    }
    app.finish_navigation();
}

pub(crate) fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    let last = app.locations.filtered.len().saturating_sub(1);
    let selected = app.locations.selected;
    match code {
        KeyCode::Esc => app.locations.close(),
        KeyCode::Enter => {
            if let Some(entry) = app.locations.entry(selected) {
                let location = entry.location.clone();
                app.locations.close();
                go(app, &location);
            }
        }
        KeyCode::Up => app.locations.selected = selected.saturating_sub(1),
        KeyCode::Down => app.locations.selected = (selected + 1).min(last),
        KeyCode::PageUp => app.locations.selected = selected.saturating_sub(10),
        KeyCode::PageDown => app.locations.selected = (selected + 10).min(last),
        _ => {
            if app
                .edit_text_input(TextInputId::Locations, code, modifiers, None)
                .changed
            {
                app.locations.filter();
            }
        }
    }
}

/// The hover card a language extension fills in. Its rows can lead somewhere.
pub(crate) fn hover_row(app: &App, col: u16, row: u16) -> Option<&Location> {
    let area = app.lsp_hover_area.get();
    if !app.lsp_hover_active || col <= area.x || col + 1 >= area.right() {
        return None;
    }
    let index = row.checked_sub(area.y + 1)?;
    if row + 1 >= area.bottom() {
        return None;
    }
    app.lsp_manager
        .hover_rows
        .get(usize::from(index))?
        .location
        .as_ref()
}

/// Whether the pointer is on such a card. It then stays up and takes clicks.
pub(crate) fn over_hover(app: &App, col: u16, row: u16) -> bool {
    app.lsp_hover_active
        && app.lsp_manager.hover_content.is_some()
        && app
            .lsp_manager
            .hover_rows
            .iter()
            .any(|r| r.location.is_some())
        && app.lsp_hover_area.get().contains((col, row).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend};

    fn at(path: &std::path::Path, line: u32) -> Location {
        let start = lsp_types::Position::new(line, 2);
        Location {
            uri: lsp_types::Url::from_file_path(path).unwrap(),
            range: lsp_types::Range::new(start, start),
        }
    }

    fn note(kind: &str, text: &str) -> Note {
        Note {
            kind: kind.into(),
            text: text.into(),
        }
    }

    fn screen(app: &mut App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| crate::ui_quick_picker::draw(f, app, crate::ui_quick_picker::Kind::Locations))
            .unwrap();
        terminal.backend().to_string()
    }

    fn fixture() -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.sv"),
            "module a;\n  b u_b();\nendmodule\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("c.sv"),
            "module c;\n  b u_c();\nendmodule\n",
        )
        .unwrap();
        let mut app = App::test_new();
        app.explorer.root = dir.path().to_owned();
        (dir, app)
    }

    #[test]
    fn rows_show_source_and_narrow_by_text_or_file() {
        let (dir, mut app) = fixture();
        let mut locations = vec![
            at(&dir.path().join("a.sv"), 1),
            at(&dir.path().join("a.sv"), 1),
            at(&dir.path().join("c.sv"), 1),
        ];
        let mut notes = Vec::new();
        distinct(&mut locations, &mut notes);
        assert_eq!(locations.len(), 2);
        open(&mut app, "Definitions", locations, notes);
        for (w, h) in [(100, 30), (60, 20), (34, 12)] {
            let text = screen(&mut app, w, h);
            assert!(text.contains("b u_b();"), "{text}");
            assert!(text.contains("a.sv:2"), "{text}");
        }
        for c in "c.sv".chars() {
            key(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
        }
        assert_eq!(app.locations.filtered, [1]);
        assert_eq!(matches("Ab ab c", "AB c"), [0, 1, 3, 4, 6]);
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(!app.locations.active);
        while app.editor().unwrap().bg_loading {
            app.poll_background_results();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let editor = app.editor().unwrap();
        assert_eq!(
            editor.file_path.as_deref(),
            Some(dir.path().join("c.sv").as_path())
        );
        assert_eq!(editor.cursor_line, 1);
    }

    #[test]
    fn a_click_opens_a_row_and_outside_closes() {
        let (dir, mut app) = fixture();
        let locations = vec![
            at(&dir.path().join("a.sv"), 1),
            at(&dir.path().join("c.sv"), 1),
        ];
        let notes = vec![note("instance", "b u_b();"), note("instance", "b u_c();")];
        open(&mut app, "Definitions", locations.clone(), notes.clone());
        assert_eq!(app.locations.title, "Instances");
        let text = screen(&mut app, 100, 30);
        if std::env::var_os("VTCODE_DUMP_VIEWS").is_some() {
            println!("{text}");
        }
        let (row, _) = app.quick_picker.rows[1];
        let click = |x, y| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        crate::mouse::handle_mouse(&mut app, click(row.x + 3, row.y));
        assert!(!app.locations.active);
        assert_eq!(
            app.editor().unwrap().file_path.as_deref(),
            Some(dir.path().join("c.sv").as_path())
        );
        open(&mut app, "Definitions", locations, notes);
        screen(&mut app, 100, 30);
        crate::mouse::handle_mouse(&mut app, click(0, 29));
        assert!(!app.locations.active);
    }

    #[test]
    fn files_of_one_name_show_their_folders() {
        let (dir, mut app) = fixture();
        let paths = [
            "ip/a/rtl/fifo.sv",
            "ip/b/rtl/fifo.sv",
            "top/top.sv",
            "fifo.sv",
        ];
        let found: Vec<_> = paths.iter().map(|p| at(&dir.path().join(p), 3)).collect();
        let notes = vec![note("read", "x"); found.len()];
        open(&mut app, "References", found, notes);
        let places: Vec<_> = app
            .locations
            .entries
            .iter()
            .map(|e| e.place.replace('\\', "/"))
            .collect();
        assert_eq!(
            places,
            [
                "a/rtl/fifo.sv:4",
                "b/rtl/fifo.sv:4",
                "top.sv:4",
                "fifo.sv:4"
            ]
        );
    }

    #[test]
    fn kinds_name_the_list() {
        let (dir, mut app) = fixture();
        let places = vec![
            at(&dir.path().join("a.sv"), 0),
            at(&dir.path().join("a.sv"), 1),
        ];
        for (kinds, asked, title) in [
            (["write", "output"], "Definitions", "Assignments"),
            (["write", "input"], "Implementations", "Drivers"),
            (["read", "write"], "Definitions", "Uses"),
            (["read", "write"], "References", "References"),
            (["", ""], "Definitions", "Definitions"),
        ] {
            let notes = kinds.map(|k| note(k, "x")).to_vec();
            open(&mut app, asked, places.clone(), notes);
            assert_eq!(app.locations.title, title);
        }
    }

    #[test]
    fn a_hover_card_stays_under_the_pointer_and_its_rows_open() {
        let (dir, mut app) = fixture();
        app.open_file(&dir.path().join("a.sv"));
        let target = at(&dir.path().join("c.sv"), 1);
        app.lsp_manager.hover_content = Some("sum".into());
        app.lsp_manager.hover_rows = crate::extension_sidebar::decode(serde_json::json!([
            {"kind":"signal","label":"sum","detail":"Signal"},
            {"kind":"write","label":"sum = a + b;","detail":"c.sv:2","location":target}
        ]));
        app.lsp_hover_active = true;
        app.lsp_hover_line = 1;
        app.lsp_hover_col = 4;
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let mut draw = |app: &mut App| {
            terminal
                .draw(|f| {
                    let area = ratatui::layout::Rect::new(0, 0, 90, 24);
                    crate::ui_editor::draw_editor(f, app, area);
                    crate::ui_dialogs::draw_lsp_hover(f, app);
                })
                .unwrap();
            terminal.backend().to_string()
        };
        let text = draw(&mut app);
        assert!(text.contains("sum = a + b;"), "{text}");
        let area = app.lsp_hover_area.get();
        let mouse = |kind, y| MouseEvent {
            kind,
            column: area.x + 4,
            row: y,
            modifiers: KeyModifiers::NONE,
        };
        crate::mouse::handle_mouse(&mut app, mouse(MouseEventKind::Moved, area.y + 1));
        // A row without a target keeps the card open.
        let press = MouseEventKind::Down(MouseButton::Left);
        crate::mouse::handle_mouse(&mut app, mouse(press, area.y + 1));
        assert!(app.lsp_hover_active);
        crate::mouse::handle_mouse(&mut app, mouse(press, area.y + 2));
        assert!(!app.lsp_hover_active);
        assert_eq!(
            app.editor().unwrap().file_path.as_deref(),
            Some(dir.path().join("c.sv").as_path())
        );
    }
}
