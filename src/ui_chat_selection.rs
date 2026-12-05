//! Text selection in the laid-out transcript. Row indices are relative to the
//! conversation, so scrolling never changes the text under the endpoints.
use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::app_chat_terminals::TerminalViews;
use std::{borrow::Cow, collections::HashMap};

type Point = (usize, usize); // rendered row and UTF-8 byte in that row

pub(super) struct TranscriptSelection {
    anchor: Point,
    end: Point,
    press: Option<(u16, u16)>,
    click: Option<ChatAction>,
    // Terminal pages can scroll or change independently of the transcript.
    terminal_lines: HashMap<usize, (u16, String)>,
}

impl TranscriptSelection {
    fn bounds(&self) -> (Point, Point) {
        (self.anchor.min(self.end), self.anchor.max(self.end))
    }
}

impl ChatCache {
    fn text_at(&self, index: usize) -> Option<(u16, Cow<'_, str>)> {
        let row = self.rows.get(index)?;
        if row.terminal.is_some() {
            let (inset, text) = self.selection.as_ref()?.terminal_lines.get(&index)?;
            Some((*inset, Cow::Borrowed(text)))
        } else if row.separator || row.flow.decoration {
            None
        } else {
            Some((0, Cow::Owned(row.line.to_string())))
        }
    }

    fn capture_terminals(&mut self, from: usize, to: usize, views: &TerminalViews) {
        let Some(selection) = &mut self.selection else {
            return;
        };
        for index in from.min(to)..=from.max(to) {
            if let Some((inset, text)) = self.rows[index]
                .terminal
                .as_ref()
                .and_then(|row| row.selection_text(views))
            {
                selection
                    .terminal_lines
                    .entry(index)
                    .or_insert_with(|| (inset, text.to_owned()));
            }
        }
    }

    fn row_at(&self, area: Rect, scroll: usize, mouse: MouseEvent) -> Option<usize> {
        let last = self.rows.len().checked_sub(1)?;
        let offset = mouse
            .row
            .saturating_sub(area.y)
            .min(area.height.checked_sub(1)?);
        Some((scroll + usize::from(offset)).min(last))
    }

    fn point(&self, mut area: Rect, index: usize, mouse: MouseEvent) -> Point {
        let row = &self.rows[index];
        let Some((inset, text)) = self.text_at(index) else {
            return (index, 0);
        };
        area.x = area.x.saturating_add(inset);
        let range = 0..text.len().saturating_sub(row.flow.padding);
        (
            index,
            crate::ui_text_selection::byte_at(&text, &range, area, mouse).max(row.flow.prefix),
        )
    }

    pub(crate) fn cancel_selection_drag(&mut self) {
        if let Some(selection) = &mut self.selection {
            selection.press = None;
            selection.click = None;
        }
    }

    pub(crate) fn clear_selection(&mut self) {
        self.selection = None;
    }

    pub(super) fn selecting_text(&self) -> bool {
        self.selection.as_ref().is_some_and(|s| s.anchor != s.end)
    }

    pub(super) fn validate_terminal_line(&mut self, index: usize, views: &TerminalViews) {
        let Some(selection) = &self.selection else {
            return;
        };
        let (start, end) = selection.bounds();
        if (start.0..=end.0).contains(&index)
            && let Some((_, old)) = selection.terminal_lines.get(&index)
            && self.rows[index]
                .terminal
                .as_ref()
                .and_then(|row| row.selection_text(views))
                .map(|(_, text)| text)
                != Some(old.as_str())
        {
            self.clear_selection();
        }
    }

    pub(super) fn validate_selection(&mut self, previous: &[Arc<ChatRow>]) {
        let Some(selection) = &self.selection else {
            return;
        };
        let (start, end) = selection.bounds();
        let stable = (start.0..=end.0).all(|i| {
            let Some((old, new)) = previous.get(i).zip(self.rows.get(i)) else {
                return false;
            };
            if Arc::ptr_eq(old, new) {
                return true;
            }
            if old.terminal.is_some() || new.terminal.is_some() {
                return false;
            }
            let old_text = old.line.to_string();
            let new_text = new.line.to_string();
            let length = if i == end.0 { end.1 } else { old_text.len() };
            old.flow.prefix == new.flow.prefix
                && old.flow.continuation == new.flow.continuation
                && (i == end.0 || old_text.len() == new_text.len())
                && old_text
                    .get(..length)
                    .is_some_and(|prefix| new_text.starts_with(prefix))
        });
        if !stable {
            self.clear_selection();
        }
    }

    fn selected_part(
        &self,
        index: usize,
        start: Point,
        end: Point,
    ) -> Option<(u16, Cow<'_, str>, std::ops::Range<usize>)> {
        let flow = self.rows.get(index)?.flow;
        let (inset, text) = self.text_at(index)?;
        let from = if index == start.0 { start.1 } else { 0 };
        let to = if index == end.0 {
            end.1
        } else {
            text.len().saturating_sub(flow.padding)
        };
        let bytes = from.max(flow.prefix).min(to)..to;
        Some((inset, text, bytes))
    }

    fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection.as_ref()?.bounds();
        if start == end {
            return None;
        }
        let mut result = String::new();
        let mut first = true;
        for i in start.0..=end.0 {
            let Some((_, text, bytes)) = self.selected_part(i, start, end) else {
                continue;
            };
            if !first {
                match self.rows[i].flow.continuation {
                    None => result.push('\n'),
                    Some(true) => result.push(' '),
                    Some(false) => {}
                }
            }
            result.push_str(text.get(bytes)?);
            first = false;
        }
        (!result.is_empty()).then_some(result)
    }

    pub(super) fn paint_selection(
        &self,
        frame: &mut Frame,
        index: usize,
        area: Rect,
        style: Style,
    ) {
        let Some(selection) = &self.selection else {
            return;
        };
        let (start, end) = selection.bounds();
        if start == end || !(start.0..=end.0).contains(&index) {
            return;
        }
        let Some((inset, text, bytes)) = self.selected_part(index, start, end) else {
            return;
        };
        let width = usize::from(area.width.saturating_sub(inset));
        let left = text[..bytes.start].width().min(width) as u16;
        let right = text[..bytes.end].width().min(width) as u16;
        frame.buffer_mut().set_style(
            Rect::new(area.x + inset + left, area.y, right.saturating_sub(left), 1),
            style,
        );
    }
}

impl App {
    pub(crate) fn begin_chat_selection(
        &mut self,
        mouse: MouseEvent,
        action: Option<&ChatAction>,
    ) -> bool {
        if self.chat.picker.is_some()
            || self.chat.loading_conversation()
            || self.chat.session().is_none()
            || !matches!(
                action,
                None | Some(
                    ChatAction::Picker(Picker::Message(..))
                        | ChatAction::Copy(_)
                        | ChatAction::FocusTerminal(_)
                )
            )
        {
            return false;
        }
        let Some(area) = self
            .chat
            .transcript_area
            .filter(|r| r.contains((mouse.column, mouse.row).into()))
        else {
            return false;
        };
        let state = &mut self.chat.connection;
        let Some(index) = state.cache.row_at(area, state.scroll, mouse) else {
            return false;
        };
        let row = &state.cache.rows[index];
        if row.separator
            || row.flow.decoration
            || index != state.scroll + usize::from(mouse.row - area.y)
            || row
                .terminal
                .as_ref()
                .is_some_and(|t| t.selection_text(&state.terminal_views).is_none())
        {
            return false;
        }
        state.focus = None;
        state.anchor = None;
        state.cache.selection = Some(TranscriptSelection {
            anchor: (index, 0),
            end: (index, 0),
            press: Some((mouse.column, mouse.row)),
            click: action.cloned(),
            terminal_lines: HashMap::new(),
        });
        state
            .cache
            .capture_terminals(index, index, &state.terminal_views);
        let point = state.cache.point(area, index, mouse);
        let selection = state.cache.selection.as_mut().unwrap();
        selection.anchor = point;
        selection.end = point;
        true
    }

    pub(crate) fn drag_chat_selection(&mut self, mouse: MouseEvent) -> bool {
        let release = match mouse.kind {
            MouseEventKind::Up(MouseButton::Left) => true,
            MouseEventKind::Drag(MouseButton::Left) => false,
            _ => return false,
        };
        let Some(origin) = self.chat.cache.selection.as_ref().and_then(|s| s.press) else {
            return false;
        };
        let Some(area) = self.chat.transcript_area.filter(|r| r.height > 0) else {
            self.chat.cache.clear_selection();
            return false;
        };
        let moved = origin != (mouse.column, mouse.row);
        if moved && !release {
            self.chat.follow = false;
            if mouse.row < area.y {
                self.chat.scroll = self.chat.scroll.saturating_sub(1);
            } else if mouse.row >= area.bottom() {
                self.chat.scroll = (self.chat.scroll + 1).min(self.chat.max_scroll);
            }
        }
        let state = &mut self.chat.connection;
        let Some(index) = state.cache.row_at(area, state.scroll, mouse) else {
            return false;
        };
        let previous = state.cache.selection.as_ref().unwrap().end.0;
        state
            .cache
            .capture_terminals(previous, index, &state.terminal_views);
        let point = state.cache.point(area, index, mouse);
        let selection = state.cache.selection.as_mut().unwrap();
        selection.end = point;
        if moved {
            selection.click = None;
        }
        if release {
            selection.press = None;
            if let Some(action) = selection.click.take() {
                self.chat.cache.clear_selection();
                self.chat_action(action);
            }
        }
        true
    }

    pub(crate) fn chat_transcript_focused(&self) -> bool {
        self.active_pane == ActivePane::Chat
            && self.chat.visible
            && self.chat.picker.is_none()
            && !self.chat.loading_conversation()
            && self.chat.cache.selection.is_some()
    }

    pub(crate) fn chat_transcript_has_selection(&self) -> bool {
        self.chat_transcript_focused() && self.chat.cache.selecting_text()
    }

    pub(crate) fn copy_chat_selection(&mut self) -> bool {
        if !self.chat_transcript_focused() {
            return false;
        }
        if let Some(text) = self.chat.cache.selected_text() {
            self.copy_chat_text(&text, "Copied selection");
        }
        true
    }

    pub(crate) fn select_all_chat_text(&mut self) -> bool {
        if !self.chat_transcript_focused() {
            return false;
        }
        let state = &mut self.chat.connection;
        let cache = &mut state.cache;
        if let Some(last) = cache.rows.len().checked_sub(1) {
            let selection = cache.selection.as_mut().unwrap();
            selection.anchor = (0, 0);
            selection.press = None;
            selection.click = None;
            cache.capture_terminals(0, last, &state.terminal_views);
            let len = cache.text_at(last).map_or(0, |(_, text)| {
                text.len().saturating_sub(cache.rows[last].flow.padding)
            });
            cache.selection.as_mut().unwrap().end = (last, len);
        }
        true
    }

    pub(crate) fn chat_selection_key(&mut self, key: KeyEvent) -> bool {
        if self.chat.picker.is_some() || self.chat.cache.selection.is_none() {
            return false;
        }
        let command = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER)
            && !key.modifiers.contains(KeyModifiers::ALT);
        if (command && matches!(key.code, KeyCode::Char('c' | 'C') | KeyCode::Insert)
            || self.lookup_keybinding(key.modifiers, key.code) == Some("copy"))
            && self.copy_chat_selection()
        {
            return true;
        }
        if command && matches!(key.code, KeyCode::Char('a' | 'A')) {
            return self.select_all_chat_text();
        }
        if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
            return false;
        }
        let dismiss = key.code == KeyCode::Esc && self.chat.cache.selecting_text();
        self.chat.cache.clear_selection();
        dismiss
    }
}
