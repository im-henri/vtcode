use std::ops::Range;

use super::wrapped_ranges;
use crate::ui_text_selection::{self, Selection};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Position, Rect},
    style::Style,
    text::Line,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Section {
    #[default]
    Header,
    Overview,
    Controls,
    Notice,
    File(usize, FilePart),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum FilePart {
    Header,
    Body,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
struct TextPosition(Section, usize);

struct Row {
    area: Rect,
    bytes: Range<usize>,
}

pub(super) struct TextBlock {
    section: Section,
    source: String,
    rows: Vec<Row>,
}

impl TextBlock {
    pub(super) fn new(section: Section) -> Self {
        Self {
            section,
            source: String::new(),
            rows: Vec::new(),
        }
    }

    fn append(&mut self, text: &str) -> Range<usize> {
        if !self.source.is_empty() {
            self.source.push('\n');
        }
        let start = self.source.len();
        self.source.push_str(text);
        start..self.source.len()
    }

    pub(super) fn wrap(
        &mut self,
        text: &str,
        width: u16,
        style: Style,
        lines: &mut Vec<(Line<'static>, Range<usize>)>,
    ) {
        let start = self.append(text).start;
        lines.extend(
            wrapped_ranges(text, usize::from(width))
                .into_iter()
                .map(|row| {
                    (
                        Line::styled(text[row.clone()].to_owned(), style),
                        start + row.start..start + row.end,
                    )
                }),
        );
    }

    pub(super) fn styled_row(
        &mut self,
        line: Line<'static>,
        lines: &mut Vec<(Line<'static>, Range<usize>)>,
    ) {
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        lines.push((line, self.append(text.trim_end())));
    }

    pub(super) fn row(&mut self, area: Rect, bytes: Range<usize>) {
        if !area.is_empty() {
            self.rows.push(Row { area, bytes });
        }
    }

    /// Read the labels after layout, so compact and truncated labels have the
    /// same hit targets and clipboard text as the visible UI.
    pub(super) fn capture(
        f: &mut Frame,
        section: Section,
        areas: impl IntoIterator<Item = Rect>,
    ) -> Self {
        let mut block = Self::new(section);
        let buffer = f.buffer_mut();
        for area in areas {
            let area = area.intersection(buffer.area);
            for y in area.y..area.bottom() {
                let mut line = String::new();
                let mut x = area.x;
                while x < area.right() {
                    let glyph = buffer[(x, y)].symbol();
                    line.push_str(glyph);
                    x = x.saturating_add(glyph.width().max(1) as u16);
                }
                let label = line.trim();
                if label.is_empty() {
                    continue;
                }
                let left = area.x + line[..line.len() - line.trim_start().len()].width() as u16;
                let width = (label.width() as u16 + 1).min(area.right() - left);
                let bytes = block.append(label);
                block.row(Rect::new(left, y, width, 1), bytes);
            }
        }
        block
    }

    fn selected_bytes(&self, range: &Range<TextPosition>) -> Option<Range<usize>> {
        if !(range.start.0..=range.end.0).contains(&self.section) {
            return None;
        }
        let start = if self.section == range.start.0 {
            range.start.1
        } else {
            0
        };
        let end = if self.section == range.end.0 {
            range.end.1
        } else {
            self.source.len()
        };
        self.source.get(start..end).map(|_| start..end)
    }

    fn selected_text(&self, range: &Range<TextPosition>) -> Option<&str> {
        Some(&self.source[self.selected_bytes(range)?])
    }

    fn paint_selection(&self, buffer: &mut Buffer, selected: Range<usize>, style: Style) {
        for row in &self.rows {
            if row.bytes.end <= selected.start || row.bytes.start >= selected.end {
                continue;
            }
            let mut x = row.area.x;
            for (offset, glyph) in self.source[row.bytes.clone()].grapheme_indices(true) {
                let right = x.saturating_add(glyph.width() as u16);
                if selected.contains(&(row.bytes.start + offset)) {
                    for column in x..right.min(row.area.right()) {
                        if let Some(cell) = buffer.cell_mut((column, row.area.y)) {
                            cell.set_style(style);
                        }
                    }
                }
                x = right;
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct InspectorText {
    blocks: Vec<TextBlock>,
    selection: Selection<TextPosition>,
    pressed: Option<(Position, TextPosition)>,
    clipboard_text: Option<String>,
}

impl InspectorText {
    pub(crate) fn cancel_drag(&mut self) {
        self.selection.dragging = false;
        self.pressed = None;
    }

    pub(super) fn clear_selection(&mut self) {
        self.selection = Selection::default();
        self.pressed = None;
        self.clipboard_text = None;
    }

    pub(super) fn dragging(&self) -> bool {
        self.selection.dragging
    }

    pub(super) fn dragging_overview_edge(&self, mouse: MouseEvent) -> bool {
        self.selection.anchor().0 == Section::Overview && self.hit(mouse, false).is_none()
    }

    pub(super) fn selected_text(&self) -> Option<&str> {
        self.clipboard_text.as_deref()
    }

    fn hit(&self, mouse: MouseEvent, clamp: bool) -> Option<TextPosition> {
        let point = Position::new(mouse.column, mouse.row);
        let mut rows = self
            .blocks
            .iter()
            .flat_map(|block| block.rows.iter().map(move |row| (block, row)));
        let (block, row) = if clamp {
            rows.min_by_key(|(_, row)| {
                let col = point.x.clamp(row.area.x, row.area.right() - 1);
                (point.y.abs_diff(row.area.y), point.x.abs_diff(col))
            })?
        } else {
            rows.find(|(_, row)| row.area.contains(point))?
        };
        Some(TextPosition(
            block.section,
            ui_text_selection::byte_at(&block.source, &row.bytes, row.area, mouse),
        ))
    }

    pub(super) fn press(&mut self, mouse: MouseEvent) -> bool {
        let Some(position) = self.hit(mouse, false) else {
            return false;
        };
        self.selection.start(position);
        self.pressed = Some((Position::new(mouse.column, mouse.row), position));
        true
    }

    /// A press and release on a label still clicks the underlying widget.
    pub(super) fn drag(&mut self, mouse: MouseEvent, edge: Option<u16>) -> Option<Position> {
        let point = Position::new(mouse.column, mouse.row);
        if self.pressed.is_some_and(|(press, _)| press != point) {
            self.pressed = None;
        }
        let hit = MouseEvent {
            row: edge.unwrap_or(mouse.row),
            ..mouse
        };
        if let Some(position) = self.hit(hit, true) {
            self.selection.extend(position);
            self.clipboard_text = self.selection.range().map(|range| {
                self.blocks
                    .iter()
                    .filter_map(|block| block.selected_text(&range))
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
            self.selection.dragging = false;
            let (press, start) = self.pressed.take()?;
            return (self.hit(mouse, false) == Some(start)).then_some(press);
        }
        None
    }

    pub(super) fn draw(&mut self, f: &mut Frame, blocks: Vec<TextBlock>, style: Style) {
        if let Some(range) = self.selection.range() {
            let changed = blocks.iter().any(|block| {
                (range.start.0..=range.end.0).contains(&block.section)
                    && self.blocks.iter().any(|previous| {
                        previous.section == block.section
                            && previous.selected_text(&range) != block.selected_text(&range)
                    })
            });
            if changed {
                self.clear_selection();
            } else {
                for block in &blocks {
                    if let Some(selected) = block.selected_bytes(&range) {
                        block.paint_selection(f.buffer_mut(), selected, style);
                    }
                }
            }
        }
        self.blocks = blocks;
    }
}
