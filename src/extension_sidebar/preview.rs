//! Source peek for the one row under the mouse or keyboard cursor.
//! Never open a file or ask the provider for work from the paint path.
use super::*;
use unicode_width::UnicodeWidthChar;

pub(super) fn height(state: &State, area: Rect) -> usize {
    if !state.grouped() || area.width < 20 {
        return 0;
    }
    match area.height {
        0..=15 => 0,
        16..=19 => 1,
        _ => 2,
    }
}

struct Excerpt {
    text: String,
    start: usize,
    end: usize,
}

fn excerpt(app: &App, row: &Row) -> Option<Excerpt> {
    let loc = row.location.as_ref()?;
    let path = loc.uri.to_file_path().ok()?;
    let pos = loc.range.start;
    let end = if loc.range.end.line == pos.line {
        loc.range.end.character.max(pos.character)
    } else {
        pos.character
    };
    let active = app
        .editor()
        .into_iter()
        .chain(app.tabs.iter().map(|t| &t.editor));
    if let Some(editor) = active
        .filter(|e| !e.bg_loading && e.blame.revision.is_none())
        .find(|e| e.file_path.as_ref() == Some(&path))
    {
        let n = pos.line as usize;
        let line = editor.rope.get_line(n)?;
        let start = crate::lsp_positions::from_utf16(&editor.rope, n, pos.character);
        let last = crate::lsp_positions::from_utf16(&editor.rope, n, end);
        // Generated equations may occupy a whole file on one line.
        let left = start.saturating_sub(160);
        let right = (start + 320).min(line.len_chars());
        let text = line.slice(left..right).to_string();
        return Some(Excerpt {
            text,
            start: start - left,
            end: last - left,
        });
    }
    let text = row.source_line.as_deref()?;
    let mut units = 0;
    let mut range = [0, 0];
    for c in text.chars() {
        range[0] += usize::from(units < pos.character);
        range[1] += usize::from(units < end);
        units += c.len_utf16() as u32;
    }
    Some(Excerpt {
        text: text.to_owned(),
        start: range[0],
        end: range[1],
    })
}

// Fit a contiguous window around the link, keeping useful text on both sides.
// Per-character width accounting also works for wide identifiers and tabs.
fn lines(
    excerpt: Excerpt,
    width: usize,
    count: usize,
    base: Style,
    focus: Style,
) -> Vec<Line<'static>> {
    let chars: Vec<_> = excerpt
        .text
        .chars()
        .enumerate()
        .map(|(i, c)| {
            let c = if c.is_control() { ' ' } else { c };
            (
                c,
                c.width().unwrap_or_default(),
                (excerpt.start..excerpt.end).contains(&i),
            )
        })
        .collect();
    let first = chars
        .iter()
        .position(|(c, ..)| !c.is_whitespace())
        .unwrap_or_default();
    let end = chars
        .iter()
        .rposition(|(c, ..)| !c.is_whitespace())
        .map_or(0, |i| i + 1);
    let mut from = first;
    let before = chars[..excerpt.start.min(end)]
        .iter()
        .skip(first)
        .map(|c| c.1)
        .sum::<usize>();
    let total = chars[first..end].iter().map(|c| c.1).sum::<usize>();
    let spare = width * count;
    let mut trim = total
        .saturating_sub(spare)
        .min(before.saturating_sub(width / 3));
    while from < end && trim > 0 {
        trim = trim.saturating_sub(chars[from].1);
        from += 1;
    }
    // When the whole expression fits, keep identifiers intact across the
    // wrap. Named bindings read naturally with the actual on its own line.
    let mut wrap = end;
    if count == 2 && total > width && total <= spare {
        let mut used = 0;
        for (i, &(c, size, _)) in chars[first..end].iter().enumerate() {
            used += size;
            if used > width {
                break;
            }
            if total - used <= width && (c.is_whitespace() || matches!(c, '(' | ',' | '=')) {
                wrap = first + i + 1;
            }
        }
    }
    let mut result = Vec::new();
    for n in 0..count {
        if from >= end {
            break;
        }
        let mut spans = Vec::new();
        let mut used = 0;
        if n == 0 && from > first {
            spans.push(Span::styled("…", base));
            used += 1;
        }
        let mut run = String::new();
        let mut highlighted = false;
        while from < end && (n != 0 || from < wrap) {
            let (c, size, matched) = chars[from];
            if used + size > width || (n + 1 == count && used + size == width && from + 1 < end) {
                break;
            }
            if highlighted != matched {
                spans.push(Span::styled(
                    std::mem::take(&mut run),
                    if highlighted { focus } else { base },
                ));
                highlighted = matched;
            }
            run.push(c);
            used += size;
            from += 1;
        }
        spans.push(Span::styled(run, if highlighted { focus } else { base }));
        if from < end && n + 1 == count {
            spans.push(Span::styled("…", base));
        }
        result.push(Line::from(spans));
    }
    result
}

pub(super) fn draw(f: &mut Frame, app: &App, area: Rect, idx: usize, count: usize) -> u16 {
    let s = &app.custom_sidebar;
    let row = s.row(idx);
    let ui = &app.colors.ui;
    let bg = app.colors.bg_sidebar;
    let tint = ui.readable_foreground(ui.chart_color(1, bg), bg, 4.5);
    let fill = crate::app_theme::lerp_color(bg, tint, 0.07);
    let base = Style::default().fg(ui.sidebar_text_color(fill)).bg(fill);
    let focus = base
        .fg(ui.readable_foreground(ui.chart_color(5, fill), fill, 4.5))
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let snippet = excerpt(app, row).unwrap_or_else(|| Excerpt {
        text: format!("{}  {}", row.label, row.detail),
        start: 0,
        end: row.label.chars().count(),
    });
    let content = lines(snippet, (area.width - 3) as usize, count, base, focus);
    let height = content.len() as u16;
    if height == 0 {
        return 0;
    }
    let peek = Rect::new(area.x, area.bottom() - 1 - height, area.width, height);
    f.render_widget(Block::default().style(base), peek);
    for y in peek.y..peek.bottom() {
        f.buffer_mut()[(peek.x, y)].set_symbol("│").set_fg(tint);
    }
    f.render_widget(
        Paragraph::new(content).style(base),
        Rect::new(peek.x + 2, peek.y, peek.width - 3, peek.height),
    );
    height
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn peek_wraps_near_target_and_stays_within_the_panel() {
        let text = format!("{} 顶层_abc {}", "x".repeat(145), "y".repeat(195));
        let style = Style::default();
        for width in [18, 25, 42] {
            let rows = lines(
                Excerpt {
                    text: text.clone(),
                    start: 146,
                    end: 152,
                },
                width,
                2,
                style,
                style.add_modifier(Modifier::BOLD),
            );
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|l| l.width() <= width));
            let hit = rows
                .iter()
                .flat_map(|l| &l.spans)
                .filter(|s| s.style.add_modifier.contains(Modifier::BOLD))
                .map(|s| s.content.as_ref())
                .collect::<String>();
            assert_eq!(hit, "顶层_abc");
        }
    }
}
