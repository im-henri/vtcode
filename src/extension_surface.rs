//! Serializable, theme-aware terminal surfaces contributed by extensions.
use serde::Deserialize;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ViewFrame {
    #[serde(default)]
    pub width: u16,
    #[serde(default)]
    pub height: u16,
    #[serde(default)]
    pub lines: Vec<Vec<ViewSpan>>,
    pub cursor: Option<(u16, u16)>,
    pub document: Option<u32>,
    pub title: Option<String>,
    #[serde(default)]
    pub pointer_buttons: Vec<String>,
    #[serde(default)]
    pub key_capture: Vec<String>,
    #[serde(default)]
    pub dirty: bool,
    pub path: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ViewSpan {
    pub text: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub background: String,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub underline: bool,
    /// Color the text as code from a file with this name.
    #[serde(default)]
    pub syntax: String,
    /// Draw the icon of a file with this name over the span.
    #[serde(default)]
    pub icon: String,
}

/// What the editor adds to a span, by its line and position.
enum Extra {
    Syntax(std::rc::Rc<crate::highlight::HighlightSpans>),
    Icon(&'static str, ratatui::style::Color),
}
type Extras = rustc_hash::FxHashMap<(usize, usize), Extra>;

/// Frames choose the names and text, so each limit bounds work, not layout.
const MAX_CODE_SPANS: usize = 512;
const MAX_NAME: usize = 1024;

/// Code whose colors are being computed.
#[derive(Default)]
pub(crate) struct Syntax {
    pending: rustc_hash::FxHashSet<(std::path::PathBuf, Option<String>, u64, String, u64)>,
}

/// Finished colors, with what they were computed for.
#[derive(Debug)]
pub(crate) struct Colored {
    file: std::path::PathBuf,
    language: Option<String>,
    generation: u64,
    theme: String,
    lines: Vec<(u64, crate::highlight::HighlightSpans)>,
}

/// The language that a file association gives to a name.
fn associated<'a>(app: &'a crate::app::App, file: &std::path::Path) -> Option<&'a str> {
    crate::file_associations::resolve(&app.language_associations, file).map(|(_, name)| name)
}

/// Draw a view's frame, including what only the editor can add to it.
pub(crate) fn draw(
    f: &mut ratatui::Frame,
    app: &mut crate::app::App,
    area: ratatui::layout::Rect,
    frame: &ViewFrame,
) {
    use crate::highlight::{Highlighter, MAX_SYNTAX_LINE_CHARS};
    let mut extras = Extras::default();
    let mut missing: Vec<(&str, Vec<(u64, String)>)> = Vec::new();
    let generation = app.highlighter.registry_generation();
    let theme = app.syntax_theme.as_str();
    let spans = frame
        .lines
        .iter()
        .take(usize::from(area.height))
        .enumerate()
        .flat_map(|(row, line)| {
            let spans = line.iter().enumerate();
            spans.map(move |(index, span)| ((row, index), span))
        });
    let mut code = 0;
    for (place, span) in spans {
        if !span.icon.is_empty() && span.icon.len() <= MAX_NAME {
            let path = std::path::Path::new(&span.icon);
            let (icon, color) = crate::file_icons::for_path(path, &app.language_associations);
            extras.insert(place, Extra::Icon(icon.trim_end(), color));
        } else if !span.syntax.is_empty()
            && span.syntax.len() <= MAX_NAME
            && span.text.len() <= MAX_SYNTAX_LINE_CHARS
            && code < MAX_CODE_SPANS
        {
            code += 1;
            let file = std::path::Path::new(&span.syntax);
            let language = associated(app, file);
            let hash = Highlighter::line_hash(&span.text);
            if let Some(colors) = app.highlighter.highlighted_fragment_by_hash_if_cached(
                hash,
                0,
                Some(file),
                language,
                theme,
            ) {
                extras.insert(place, Extra::Syntax(colors));
                continue;
            }
            let key = (
                file.to_path_buf(),
                language.map(str::to_owned),
                hash,
                theme.to_owned(),
                generation,
            );
            if app.extension_syntax.pending.insert(key) {
                let line = (hash, span.text.clone());
                match missing.iter_mut().find(|(name, _)| *name == span.syntax) {
                    Some((_, lines)) => lines.push(line),
                    None => missing.push((&span.syntax, vec![line])),
                }
            }
        }
    }
    for (name, lines) in missing {
        let file = std::path::PathBuf::from(name);
        let language = associated(app, &file).map(str::to_owned);
        let theme = theme.to_owned();
        let (syntaxes, themes) = app.highlighter.shared_sets();
        let sender = app.background.sender.clone();
        app.background.submit_interactive(move |_| {
            let first = lines.first().map_or("", |line| line.1.as_str());
            let highlighter = crate::highlight::FragmentHighlighter::new(
                first,
                Some(&file),
                language.as_deref(),
                &theme,
                &syntaxes,
                &themes,
            );
            let lines = lines
                .into_iter()
                .map(|(hash, mut text)| {
                    Highlighter::normalize_line_for_highlighting(&mut text);
                    (hash, highlighter.highlight_line(&text))
                })
                .collect();
            let colored = Box::new(Colored {
                file,
                language,
                generation,
                theme,
                lines,
            });
            let _ = sender.send(crate::background::BackgroundResult::ExtensionSyntax(
                colored,
            ));
        });
    }
    paint(f.buffer_mut(), area, frame, &app.colors, &extras);
}

pub(crate) fn colored(app: &mut crate::app::App, done: Colored) {
    let current = done.generation == app.highlighter.registry_generation();
    for (hash, spans) in done.lines {
        let key = (
            done.file.clone(),
            done.language.clone(),
            hash,
            done.theme.clone(),
            done.generation,
        );
        app.extension_syntax.pending.remove(&key);
        if current {
            let language = done.language.as_deref();
            app.highlighter.insert_fragment_cached(
                &done.file,
                &done.theme,
                language,
                0,
                hash,
                spans,
            );
        }
    }
}

/// Lists, headers and badges as the workbench's own panels draw them.
fn panel_style(
    colors: &crate::app_theme::ThemeColors,
    background: &str,
) -> Option<ratatui::style::Style> {
    use ratatui::style::{Modifier, Style};
    let ui = &colors.ui;
    let surface = colors.bg_sidebar;
    let row = |selected, active, hovered| {
        ui.list_row_style(ui.sidebar_foreground, surface, selected, active, hovered)
    };
    Some(match background {
        "section" => {
            let style = Style::default().bg(ui.bg_section).fg(ui.fg_section);
            match ui.border_section {
                Some(border) => style
                    .add_modifier(Modifier::UNDERLINED)
                    .underline_color(border),
                None => style,
            }
        }
        "listHover" => row(false, false, true),
        "listActive" => row(true, true, false),
        "listInactive" => row(true, false, false),
        "badge" => ui.badge_style(surface),
        _ => return None,
    })
}

/// Controls take the workbench's own button and input colors, drawn over the
/// panel surface they normally sit on. Many themes give secondary buttons
/// almost the panel's color (they rely on hover or borders), so a fill that
/// would vanish is tinted toward the text color to still read as a button.
fn control_style(
    colors: &crate::app_theme::ThemeColors,
    background: &str,
) -> Option<ratatui::style::Style> {
    let ui = &colors.ui;
    let surface = colors.bg_sidebar;
    let (primary, hovered) = match background {
        "button" => (false, false),
        "buttonHover" => (false, true),
        "buttonPrimary" => (true, false),
        "buttonPrimaryHover" => (true, true),
        "input" => return Some(ui.input_style(surface)),
        _ => return None,
    };
    let style = crate::ui_widgets::filled_button_style(colors, surface, primary, hovered, true);
    Some(style)
}

fn surface_colors(
    colors: &crate::app_theme::ThemeColors,
    span: &ViewSpan,
) -> (ratatui::style::Color, ratatui::style::Color) {
    let ui = &colors.ui;
    let control =
        control_style(colors, &span.background).or_else(|| panel_style(colors, &span.background));
    let bg = match span.background.as_str() {
        "panel" | "header" => colors.bg_sidebar,
        "selection" => colors.bg_selection,
        "cursor" => colors.bg_cursor,
        "match" => colors.bg_search_match,
        "hover" => colors.bg_hover,
        "added" => colors.bg_diff_added,
        "removed" => colors.bg_diff_removed,
        "scrollbar" => ui.scrollbar_colors(colors.bg_editor, false, false).0,
        "scrollbarThumb" => ui.scrollbar_colors(colors.bg_editor, false, false).1,
        "scrollbarThumbHover" => ui.scrollbar_colors(colors.bg_editor, true, false).1,
        "scrollbarThumbActive" => ui.scrollbar_colors(colors.bg_editor, false, true).1,
        _ => control
            .and_then(|style| style.bg)
            .unwrap_or(colors.bg_editor),
    };
    // Selected rows use one readable text color, as the workbench's lists do.
    // Status colors are chosen for the panel and can vanish on a strong fill.
    let plain = match span.background.as_str() {
        "listActive" => true,
        "listInactive" => matches!(span.role.as_str(), "" | "text" | "muted"),
        _ => matches!(span.role.as_str(), "" | "text"),
    };
    if let Some(style) = control
        && plain
    {
        return (style.fg.unwrap_or(colors.fg_text), bg);
    }
    let selection_foreground = (span.background == "selection" || span.role == "selection")
        .then(|| colors.ui.editor_selection_foreground.over(bg))
        .flatten();
    let fg = if span.background == "cursor" || span.role == "cursor" {
        colors.fg_cursor
    } else if let Some(foreground) = selection_foreground {
        foreground
    } else if span.background == "match" && colors.ui.fg_find_other.is_some() {
        colors.ui.fg_find_other.unwrap()
    } else {
        match span.role.as_str() {
            "chart1" => colors.ui.chart_color(0, bg),
            "chart2" => colors.ui.chart_color(1, bg),
            "chart3" => colors.ui.chart_color(2, bg),
            "chart4" => colors.ui.chart_color(3, bg),
            "chart5" => colors.ui.chart_color(4, bg),
            "chart6" => colors.ui.chart_color(5, bg),
            "chart7" => colors.ui.chart_color(6, bg),
            "chart8" => colors.ui.chart_color(7, bg),
            "muted" => colors.ui.description_color(bg),
            "accent" | "offset" => colors.ui.focus_border.over(bg).unwrap_or(colors.fg_accent),
            "changed" | "warning" => colors.ui.warning_text_color(bg),
            "error" => colors.ui.error_text_color(bg),
            "success" => colors.fg_success,
            "inputBorder" => ui.input_colors.border.border(bg).unwrap_or(bg),
            "border" => ui.sidebar_border.border(bg).unwrap_or(colors.fg_dim),
            "gitAdded" => ui.git_status_color('A', bg),
            "gitModified" => ui.git_status_color('M', bg),
            "gitDeleted" => ui.git_status_color('D', bg),
            "gitRenamed" => ui.git_status_color('R', bg),
            "placeholder" => ui.input_placeholder_color(bg),
            "scrollbar" => ui.scrollbar_colors(bg, false, false).0,
            "scrollbarThumb" => ui.scrollbar_colors(bg, false, false).1,
            "scrollbarThumbHover" => ui.scrollbar_colors(bg, true, false).1,
            "scrollbarThumbActive" => ui.scrollbar_colors(bg, false, true).1,
            _ => colors.ui.editor_text_color(bg),
        }
    };
    (fg, bg)
}

/// Structured terminal surfaces are already laid out. Paint their spans without
/// constructing Paragraph/Line trees or remeasuring every plot character.
#[cfg(test)]
pub(crate) fn render_frame(
    buffer: &mut ratatui::buffer::Buffer,
    area: ratatui::layout::Rect,
    frame: &ViewFrame,
    colors: &crate::app_theme::ThemeColors,
) {
    paint(buffer, area, frame, colors, &Extras::default());
}

/// Recolor text that is already painted. Colors never change the text itself.
fn paint_code(
    cells: &mut [ratatui::buffer::Cell],
    code: &crate::highlight::HighlightSpans,
    colors: &crate::app_theme::ThemeColors,
) {
    let mut cells = cells.iter_mut();
    for (style, text) in code {
        for symbol in unicode_segmentation::UnicodeSegmentation::graphemes(text.as_str(), true) {
            let width = unicode_width::UnicodeWidthStr::width(symbol);
            if width == 0 || symbol.chars().any(char::is_control) {
                continue;
            }
            let Some(cell) = cells.next().filter(|cell| cell.symbol() == symbol) else {
                return;
            };
            let color = crate::ui_colors::syntax_color(style.foreground, cell.bg);
            cell.set_fg(colors.ui.readable_foreground(color, cell.bg, 4.5));
            cell.modifier |= crate::ui_colors::syntax_font_modifiers(style.font_style);
            for _ in 1..width {
                cells.next();
            }
        }
    }
}

fn paint(
    buffer: &mut ratatui::buffer::Buffer,
    area: ratatui::layout::Rect,
    frame: &ViewFrame,
    colors: &crate::app_theme::ThemeColors,
    extras: &Extras,
) {
    use ratatui::style::{Modifier, Style};
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;
    let area = area.intersection(buffer.area);
    if area.is_empty() {
        return;
    }
    buffer.set_style(
        area,
        Style::default().fg(colors.fg_text).bg(colors.bg_editor),
    );
    let mut styles = rustc_hash::FxHashMap::default();
    for (row, line) in frame
        .lines
        .iter()
        .take(usize::from(area.height))
        .enumerate()
    {
        let y = area.y + row as u16;
        let mut x = area.x;
        'spans: for (index, span) in line.iter().enumerate() {
            if x >= area.right() {
                break;
            }
            let start = x;
            let (fg, bg) = surface_colors(colors, span);
            // Lines and scrollbars are decoration. Text contrast would make
            // them louder than what they surround.
            let contrast = if matches!(span.role.as_str(), "border" | "inputBorder")
                || span.role.starts_with("scrollbar")
            {
                1.0
            } else {
                4.5
            };
            // Themes that outline buttons (high contrast) draw the border as
            // an underline, as the workbench's own buttons do.
            let border = control_style(colors, &span.background)
                .or_else(|| panel_style(colors, &span.background))
                .filter(|style| style.add_modifier.contains(Modifier::UNDERLINED))
                .map(|style| style.underline_color);
            let style = *styles
                .entry((fg, bg, span.bold, span.underline, border, contrast > 1.0))
                .or_insert_with(|| {
                    let mut style = Style::default()
                        .fg(colors.ui.readable_foreground(fg, bg, contrast))
                        .bg(bg);
                    if span.bold {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    if span.underline || border.is_some() {
                        style = style.add_modifier(Modifier::UNDERLINED);
                    }
                    if let Some(Some(color)) = border {
                        style = style.underline_color(color);
                    }
                    style
                });
            let remaining = usize::from(area.right() - x);
            // ASCII and box/plot glyphs have exactly one column per character.
            // General text follows Paragraph's grapheme and clipping rules.
            if span.text.is_ascii()
                || span
                    .text
                    .chars()
                    .all(|ch| ch.is_ascii() || ('\u{2500}'..='\u{259f}').contains(&ch))
            {
                let start = buffer.index_of(x, y);
                let cells = &mut buffer.content[start..start + remaining];
                for (cell, ch) in cells.iter_mut().zip(span.text.chars()) {
                    cell.set_char(ch).set_style(style);
                    x += 1;
                }
            } else {
                for symbol in span.text.graphemes(true) {
                    let width = symbol.width();
                    if width == 0 || width > usize::from(area.width) {
                        continue;
                    }
                    if width > usize::from(area.right() - x) {
                        break 'spans;
                    }
                    buffer[(x, y)].set_symbol(symbol).set_style(style);
                    x += width as u16;
                }
            }
            match extras.get(&(row, index)) {
                Some(Extra::Syntax(code)) => {
                    let first = buffer.index_of(start, y);
                    let cells = &mut buffer.content[first..first + usize::from(x - start)];
                    paint_code(cells, code, colors);
                }
                Some(Extra::Icon(icon, color)) if icon.width() <= usize::from(x - start) => {
                    let color = colors.ui.readable_foreground(*color, bg, 3.0);
                    buffer.set_string(start, y, icon, style.fg(color));
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend, layout::Rect};

    fn span(text: &str, role: &str, background: &str) -> ViewSpan {
        ViewSpan {
            text: text.into(),
            role: role.into(),
            background: background.into(),
            ..ViewSpan::default()
        }
    }

    #[test]
    fn panels_use_the_colors_of_the_workbenchs_own_lists() {
        let mut app = crate::app::App::test_new();
        app.install_external_themes(crate::app_theme::load_builtin_themes());
        for theme in ["dark", "light"] {
            assert!(app.set_theme_by_key(theme));
            let (colors, ui) = (&app.colors, &app.colors.ui);
            let row = |selected, active, hovered| {
                let text = ui.sidebar_foreground;
                ui.list_row_style(text, colors.bg_sidebar, selected, active, hovered)
            };
            for (background, style) in [
                ("listHover", row(false, false, true)),
                ("listActive", row(true, true, false)),
                ("listInactive", row(true, false, false)),
                ("badge", ui.badge_style(colors.bg_sidebar)),
            ] {
                let found = surface_colors(colors, &span("x", "text", background));
                assert_eq!((Some(found.0), Some(found.1)), (style.fg, style.bg));
            }
            // Every status color stays readable on a strong selection.
            let selected = row(true, true, false);
            for role in ["muted", "accent", "warning", "error", "gitDeleted"] {
                let found = surface_colors(colors, &span("x", role, "listActive"));
                assert_eq!(Some(found.0), selected.fg, "{role}");
            }
            for (status, role) in [
                ('A', "gitAdded"),
                ('M', "gitModified"),
                ('D', "gitDeleted"),
                ('R', "gitRenamed"),
            ] {
                let (fg, bg) = surface_colors(colors, &span("x", role, "panel"));
                assert_eq!(fg, ui.git_status_color(status, bg));
            }
            let background = |name| surface_colors(colors, &span("x", "", name)).1;
            assert_eq!(background("section"), ui.bg_section);
            assert_eq!(background("added"), colors.bg_diff_added);
            assert_eq!(background("removed"), colors.bg_diff_removed);
        }
    }

    #[test]
    fn code_gets_colors_and_icons_without_changing_any_text() {
        let mut app = crate::app::App::test_new();
        app.highlighter = crate::highlight::Highlighter::new();
        app.install_external_themes(crate::app_theme::load_builtin_themes());
        assert!(app.set_theme_by_key("dark"));
        let code = |text: &str, file: &str| ViewSpan {
            syntax: file.into(),
            ..span(text, "text", "added")
        };
        let icon = |text: &str, file: &str| ViewSpan {
            icon: file.into(),
            ..span(text, "text", "panel")
        };
        let text = "fn main() { let a = \"世界 e\u{301}\"; }";
        let frame = ViewFrame {
            lines: vec![
                vec![span("12 ", "muted", "added"), code(text, "src/a.rs")],
                vec![code(text, "no-such-language.zzz")],
                vec![code(text, &"x".repeat(MAX_NAME + 1))],
                vec![icon("  ", "a.rs"), span("name", "text", "panel")],
                vec![icon(" ", "a.rs"), span("name", "text", "panel")],
            ],
            ..ViewFrame::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(44, 6)).unwrap();
        let mut show = |app: &mut crate::app::App, width| {
            let area = Rect::new(1, 0, width, 6);
            terminal.draw(|f| draw(f, app, area, &frame)).unwrap();
            terminal.backend().buffer().clone()
        };
        let symbols = |buffer: &ratatui::buffer::Buffer| -> Vec<String> {
            let cells = buffer.content.iter();
            cells.map(|cell| cell.symbol().to_owned()).collect()
        };
        let before = show(&mut app, 43);
        let waiting = app.extension_syntax.pending.len();
        assert_eq!(waiting, 2, "names that are too long are ignored");
        show(&mut app, 43);
        assert_eq!(app.extension_syntax.pending.len(), waiting, "asked once");
        app.wait_for_background(std::time::Duration::from_secs(20), |app| {
            app.extension_syntax.pending.is_empty()
        });
        assert!(app.extension_syntax.pending.is_empty());

        let after = show(&mut app, 43);
        assert_eq!(symbols(&before), symbols(&after));
        let keyword = &after[(4, 0)];
        assert_eq!(keyword.symbol(), "f");
        assert_ne!(keyword.fg, before[(4, 0)].fg);
        assert_eq!(keyword.bg, app.colors.bg_diff_added);
        assert_ne!(keyword.fg, after[(11, 0)].fg, "not all in one color");
        assert_eq!(after[(1, 0)].fg, before[(1, 0)].fg, "only the code");
        // Cut off anywhere, also in the middle of a wide character.
        for width in 0..43 {
            show(&mut app, width);
        }
        let row = |y| -> String { (1..8).map(|x| after[(x, y)].symbol()).collect() };
        let path = std::path::Path::new("a.rs");
        let (name, _) = crate::file_icons::for_path(path, &app.language_associations);
        assert!(row(3).starts_with(name.trim_end()) && row(3).contains("name"));
        assert!(row(4).starts_with(" name"), "no room for the icon");

        // File associations apply to code as they do to icons, at once.
        let unknown = show(&mut app, 43);
        assert_eq!(unknown[(1, 1)].fg, unknown[(8, 1)].fg);
        app.language_associations
            .insert("*.zzz".into(), "Rust".into());
        show(&mut app, 43);
        app.wait_for_background(std::time::Duration::from_secs(20), |app| {
            app.extension_syntax.pending.is_empty()
        });
        let known = show(&mut app, 43);
        for x in 1..40 {
            assert_eq!(known[(x, 1)].symbol(), unknown[(x, 1)].symbol());
        }
        assert_eq!(known[(1, 1)].fg, keyword.fg);
        assert_ne!(known[(1, 1)].fg, known[(8, 1)].fg);
    }

    #[test]
    fn direct_surface_paint_matches_paragraph_for_offsets_styles_unicode_and_clipping() {
        use ratatui::{
            buffer::Buffer,
            layout::Rect,
            style::{Modifier, Style},
            text::{Line, Span},
            widgets::{Paragraph, Widget},
        };
        let root = tempfile::tempdir().unwrap();
        let colors = crate::app::App::new(root.path().to_path_buf()).colors;
        let frame = ViewFrame {
            lines: vec![
                vec![
                    ViewSpan {
                        text: "clock ──╱──▁▁   ".into(),
                        role: "chart1".into(),
                        ..ViewSpan::default()
                    },
                    ViewSpan {
                        text: "ABCD".into(),
                        role: "warning".into(),
                        background: "selection".into(),
                        bold: true,
                        underline: true,
                        ..ViewSpan::default()
                    },
                ],
                vec![ViewSpan {
                    text: "核 e\u{301} 👩‍💻 αβ".into(),
                    role: "accent".into(),
                    background: "header".into(),
                    ..ViewSpan::default()
                }],
                vec![
                    ViewSpan {
                        text: "\u{301}".into(),
                        ..ViewSpan::default()
                    },
                    ViewSpan {
                        text: "界a界b".into(),
                        role: "chart8".into(),
                        ..ViewSpan::default()
                    },
                ],
            ],
            ..ViewFrame::default()
        };
        for width in 1..=30 {
            let area = Rect::new(3, 2, width, 4);
            let mut actual = Buffer::empty(Rect::new(0, 0, 40, 8));
            let mut expected = actual.clone();
            render_frame(&mut actual, area, &frame, &colors);
            let lines: Vec<Line<'_>> = frame
                .lines
                .iter()
                .map(|line| {
                    Line::from(
                        line.iter()
                            .map(|span| {
                                let (fg, bg) = surface_colors(&colors, span);
                                let mut style = Style::default()
                                    .fg(colors.ui.readable_foreground(fg, bg, 4.5))
                                    .bg(bg);
                                if span.bold {
                                    style = style.add_modifier(Modifier::BOLD);
                                }
                                if span.underline {
                                    style = style.add_modifier(Modifier::UNDERLINED);
                                }
                                Span::styled(span.text.as_str(), style)
                            })
                            .collect::<Vec<_>>(),
                    )
                })
                .collect();
            Paragraph::new(lines)
                .style(Style::default().fg(colors.fg_text).bg(colors.bg_editor))
                .render(area, &mut expected);
            assert_eq!(actual, expected, "{width} columns");
        }
    }
}
