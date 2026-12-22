//! Ask before opening a large file. The tab opens at once, but the contents
//! stay where they are, on disk or on the SSH server, until "Open Anyway".
//! Browsing the Explorer, renaming or deleting never starts a big transfer.
use crate::{
    app::{ActivePane, App, TabKind},
    editor::Editor,
    session::SessionRestore,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Alignment, Position, Rect},
    style::{Modifier, Style},
    widgets::Paragraph,
};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

pub(crate) const DEFAULT_CONFIRMATION_MB: u64 = 30;
pub(crate) const MAX_CONFIRMATION_MB: u64 = 1024 * 1024;

const BUTTONS: [(&str, Action); 2] = [
    ("Open Anyway", Action::Open),
    ("Configure Limit", Action::Configure),
];

/// Whether the user agreed to load this document despite its size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SizeGate {
    #[default]
    Unasked,
    /// Only the size was read. The editor still counts as loading.
    Waiting { size: u64, skip_open_prompt: bool },
    /// Holds until the tab closes, so later reads of this file don't ask.
    Confirmed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Open,
    Configure,
}

#[derive(Default)]
pub(crate) struct State {
    /// Buttons on screen, with the view they belong to.
    buttons: Vec<(Rect, u64, Action)>,
    focused: usize,
}

/// Returned by loaders in place of the contents of a file over the limit.
#[derive(Debug)]
struct NeedsConfirmation(u64);

impl std::fmt::Display for NeedsConfirmation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The file is large ({}). Confirm to open it.",
            crate::ui_folder_browser::format_size(self.0)
        )
    }
}
impl std::error::Error for NeedsConfirmation {}

pub(crate) fn needs_confirmation(size: u64) -> std::io::Error {
    std::io::Error::other(NeedsConfirmation(size))
}

pub(crate) fn check_size(size: u64, limit: Option<u64>) -> std::io::Result<()> {
    if limit.is_some_and(|limit| size > limit) {
        return Err(needs_confirmation(size));
    }
    Ok(())
}

/// The file's size, when a load stopped to ask first.
pub(crate) fn unconfirmed_size(error: &std::io::Error) -> Option<u64> {
    error
        .get_ref()?
        .downcast_ref::<NeedsConfirmation>()
        .map(|error| error.0)
}

impl Editor {
    /// The size of a file that waits for the user before it loads.
    pub(crate) fn unconfirmed_size(&self) -> Option<u64> {
        match self.size_gate {
            SizeGate::Waiting { size, .. } if self.bg_loading => Some(size),
            _ => None,
        }
    }

    fn set_size_gate(&mut self, gate: SizeGate) {
        self.size_gate = gate;
        self.publish_document();
    }
}

impl App {
    /// Files larger than this many bytes ask before they load.
    pub(crate) fn open_size_limit(&self, path: &Path) -> Option<u64> {
        let limit = self.large_file_confirmation_mb.saturating_mul(1024 * 1024);
        let confirmed = || {
            self.tabs
                .iter()
                .chain(self.groups.iter().flat_map(|group| &group.tabs))
                .any(|tab| {
                    tab.kind == TabKind::File
                        && tab.editor.size_gate == SizeGate::Confirmed
                        && tab
                            .editor
                            .file_path
                            .as_deref()
                            .is_some_and(|other| Self::same_open_path(other, path))
                })
        };
        (limit > 0 && !confirmed()).then_some(limit)
    }

    /// Turn the loading tabs of a large file into a question.
    pub(crate) fn hold_large_file(
        &mut self,
        path: &Path,
        size: u64,
        restores: &[SessionRestore],
        skip_open_prompt: bool,
    ) {
        if restores.is_empty() && !skip_open_prompt {
            // "Open With" already asks, and its viewers may not need the text.
            let commands = self.extension_manager.file_open_commands_for_path(path);
            if !commands.is_empty() {
                self.offer_open_with(path, commands, true);
                return;
            }
        }
        for tab in self
            .tabs
            .iter_mut()
            .chain(self.groups.iter_mut().flat_map(|group| &mut group.tabs))
        {
            let editor = &mut tab.editor;
            editor.refresh_document();
            if tab.kind != TabKind::File
                || !editor.bg_loading
                || editor.size_gate == SizeGate::Confirmed
                || editor.file_path.as_deref() != Some(path)
            {
                continue;
            }
            let belongs = match &editor.pending_session_restore {
                Some(pending) => restores.iter().any(|restore| restore.id == pending.id),
                None => restores.is_empty(),
            };
            if belongs {
                editor.file_size = size;
                editor.set_size_gate(SizeGate::Waiting {
                    size,
                    skip_open_prompt,
                });
            }
        }
        self.large_file_open.focused = 0;
        self.status_message = format!("Not loaded: {}", self.display_path_label(path));
    }

    /// An edit the user started needs this deferred tab's text, so don't ask.
    pub(crate) fn load_deferred_file_for_edit(&mut self, path: &Path) {
        for tab in self
            .tabs
            .iter_mut()
            .chain(self.groups.iter_mut().flat_map(|group| &mut group.tabs))
        {
            if tab.editor.file_path.as_deref() == Some(path) && tab.editor.has_deferred_file() {
                tab.editor.set_size_gate(SizeGate::Confirmed);
            }
        }
        self.load_deferred_file(path);
    }

    /// Load the active tab's file after all.
    pub(crate) fn open_large_file_anyway(&mut self) {
        let Some(editor) = self.editor() else {
            return;
        };
        let (Some(path), SizeGate::Waiting { .. }) = (editor.file_path.clone(), editor.size_gate)
        else {
            return;
        };
        let mut restores: Vec<SessionRestore> = Vec::new();
        let mut plain = None;
        for tab in self
            .tabs
            .iter_mut()
            .chain(self.groups.iter_mut().flat_map(|group| &mut group.tabs))
        {
            let editor = &mut tab.editor;
            editor.refresh_document();
            if !editor.bg_loading || editor.file_path.as_deref() != Some(path.as_path()) {
                continue;
            }
            // A view sharing this document may have published the answer already.
            match editor.size_gate {
                SizeGate::Waiting {
                    skip_open_prompt, ..
                } => {
                    if editor.pending_session_restore.is_none() {
                        plain = Some(skip_open_prompt);
                    }
                    editor.set_size_gate(SizeGate::Confirmed);
                }
                SizeGate::Confirmed => {}
                SizeGate::Unasked => continue,
            }
            if let Some(restore) = &editor.pending_session_restore
                && !restores.iter().any(|other| other.id == restore.id)
            {
                restores.push(restore.clone());
            }
        }
        // The next Explorer click must not throw away a file the user chose.
        self.pin_preview_tab();
        self.status_message = format!("Loading: {}...", self.display_path_label(&path));
        if !restores.is_empty() {
            self.queue_background_session_file_load(path.clone(), restores, true);
        }
        if let Some(skip_open_prompt) = plain {
            self.queue_background_file_load(path, skip_open_prompt);
        }
    }

    /// Replace a file's loading tabs with the "Open With" picker.
    pub(crate) fn offer_open_with(
        &mut self,
        path: &Path,
        commands: Vec<crate::extensions::ExtensionContextCommand>,
        open_normally: bool,
    ) -> bool {
        let mut removed = false;
        let mut keep = |tab: &crate::app::Tab| {
            let remove = tab.editor.bg_loading
                && tab.editor.pending_session_restore.is_none()
                && tab.editor.file_path.as_deref() == Some(path);
            removed |= remove;
            !remove
        };
        crate::tab_collection::retain(
            &mut self.tabs,
            &mut self.active_tab,
            &mut self.tab_mru_order,
            |_, tab| keep(tab),
        );
        for group in &mut self.groups {
            crate::tab_collection::retain(
                &mut group.tabs,
                &mut group.active_tab,
                &mut group.tab_mru_order,
                |_, tab| keep(tab),
            );
        }
        self.active_tab = self.active_tab.min(self.tabs.len().saturating_sub(1));
        if removed {
            self.binary_open_prompt_active = true;
            self.binary_open_prompt_path = Some(path.to_path_buf());
            self.binary_open_prompt_selected = 1.min(commands.len());
            self.binary_open_prompt_commands = commands;
            self.binary_open_prompt_open_normally = open_normally;
        }
        removed
    }

    fn run_large_file_action(&mut self, action: Action) {
        match action {
            Action::Open => self.open_large_file_anyway(),
            Action::Configure => self.open_large_file_settings("large_file_confirmation_mb"),
        }
    }
}

/// Draw the question in place of the text. False when this file has none.
pub(crate) fn draw(f: &mut Frame, app: &mut App, area: Rect) -> bool {
    let Some((size, view, path)) = app
        .tabs
        .get(app.active_tab)
        .filter(|tab| tab.kind == TabKind::File)
        .and_then(|tab| {
            let editor = &tab.editor;
            Some((
                editor.unconfirmed_size()?,
                editor.navigation_id,
                editor.file_path.clone()?,
            ))
        })
    else {
        return false;
    };
    crate::ui_loading::clear_editor(f, app, area);
    app.large_file_open
        .buttons
        .retain(|button| button.1 != view);
    let area = area.intersection(f.area());
    if area.is_empty() {
        return true;
    }

    let size = crate::ui_folder_browser::format_size(size);
    let limit = app.large_file_confirmation_mb;
    let detail = if crate::remote::workspace::is_view_key(&path) {
        format!("Files over {limit} MB ask first. Opening it downloads it over SSH.")
    } else {
        format!("Files over {limit} MB ask first.")
    };
    let title = format!("This file is not shown because it is large ({size}).");
    let width = area.width.saturating_sub(4).clamp(1, 72).min(area.width);
    let left = area.x + (area.width - width) / 2;
    let title = App::wrap_setting_text_for_width(&title, width as usize);
    let detail = App::wrap_setting_text_for_width(&detail, width as usize);
    let labels = BUTTONS.map(|(label, _)| label.width() as u16 + 4);
    let stacked = labels.iter().sum::<u16>() + 2 > width;
    let button_rows = if stacked { 2 } else { 1 };
    let height = (title.len() + detail.len()) as u16 + 2 + button_rows;
    let mut y = area.y + area.height.saturating_sub(height) / 2;

    let bg = app.colors.bg_editor;
    let text = Style::default().fg(app.colors.fg_text).bg(bg);
    let dim = Style::default()
        .fg(app.colors.ui.description_color(bg))
        .bg(bg);
    // Keep the buttons on screen in a short pane; the text gives way.
    let last_text_row = area.bottom().saturating_sub(button_rows);
    for (lines, style) in [(title, text.add_modifier(Modifier::BOLD)), (detail, dim)] {
        for line in lines {
            if y < last_text_row {
                f.render_widget(
                    Paragraph::new(line)
                        .style(style)
                        .alignment(Alignment::Center),
                    Rect::new(left, y, width, 1),
                );
                y += 1;
            }
        }
        if y < last_text_row {
            y += 1;
        }
    }

    let y = y.min(last_text_row);
    let mut x = left + width.saturating_sub(labels.iter().sum::<u16>() + 2) / 2;
    let focused = !app.rendering_inactive_editor && app.active_pane == ActivePane::Editor;
    let mouse = Position::new(app.mouse_col, app.mouse_row);
    for (index, (label, action)) in BUTTONS.into_iter().enumerate() {
        let button = if stacked {
            let width = labels[index].min(width);
            Rect::new(
                area.x + (area.width - width) / 2,
                y + index as u16,
                width,
                1,
            )
        } else {
            Rect::new(x, y, labels[index], 1)
        }
        .intersection(area);
        x += labels[index] + 2;
        if button.is_empty() {
            continue;
        }
        crate::ui_widgets::draw_dialog_button_with_hover(
            f,
            button,
            label,
            &app.colors,
            index == 0,
            focused && app.large_file_open.focused == index,
            button.contains(mouse),
            false,
            true,
        );
        app.large_file_open.buttons.push((button, view, action));
    }
    true
}

fn waiting_view(app: &App) -> Option<u64> {
    let tab = app.tabs.get(app.active_tab)?;
    (tab.kind == TabKind::File && tab.editor.unconfirmed_size().is_some())
        .then_some(tab.editor.navigation_id)
}

/// Handle a left click in the focused pane. True when it shows the question.
pub(crate) fn click(app: &mut App, position: Position) -> bool {
    let Some(view) = waiting_view(app) else {
        return false;
    };
    app.active_pane = ActivePane::Editor;
    let action = app
        .large_file_open
        .buttons
        .iter()
        .find(|(area, owner, _)| *owner == view && area.contains(position))
        .map(|button| button.2);
    if let Some(action) = action {
        app.run_large_file_action(action);
    }
    true
}

/// Whether moving the pointer changes which button is highlighted.
pub(crate) fn hover_changed(app: &App, previous: Position, current: Position) -> bool {
    app.large_file_open
        .buttons
        .iter()
        .any(|(area, ..)| area.contains(previous) != area.contains(current))
}

/// Only the keys that work the buttons; all others keep their usual meaning.
pub(crate) fn handle_key(app: &mut App, key: KeyEvent) -> bool {
    if app.active_pane != ActivePane::Editor
        || !key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
        || waiting_view(app).is_none()
        || app.focused_text_input_id().is_some()
        || app.vim.cmdline.is_some()
        || app.vim_window_prefix
        || app.docked_terminal_has_focus()
        || crate::vim::app_host::popup_open(app)
    {
        return false;
    }
    match key.code {
        KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
            app.large_file_open.focused = 1 - app.large_file_open.focused.min(1);
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            // Holding the key that opened the tab must not answer for the user.
            if key.kind != crossterm::event::KeyEventKind::Repeat {
                app.run_large_file_action(BUTTONS[app.large_file_open.focused.min(1)].1);
            }
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
#[path = "large_file_open_tests.rs"]
mod tests;
