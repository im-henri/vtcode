//! Remote target editor with responsive sections and a fixed action bar.
use super::*;
use ratatui::{layout::Margin, widgets::Borders};

const COLUMN_GAP: u16 = 5;
const TWO_COLUMN_WIDTH: u16 = 78;

enum Row {
    Section(&'static str),
    Label(usize, &'static str),
    Input(usize, &'static str),
    Hint(String),
    Mode(LaunchMode),
    Advanced,
    Toggle(usize, bool, &'static str, Action),
    Gap,
}

type Rows = Vec<[Row; 2]>;
type Field = (usize, &'static str, &'static str, &'static str);

fn field_rows((id, label, placeholder, hint): Field, width: u16) -> Vec<Row> {
    let mut rows = vec![Row::Label(id, label), Row::Input(id, placeholder)];
    rows.extend(
        App::wrap_setting_text_for_width(hint, width.max(1) as usize)
            .into_iter()
            .map(Row::Hint),
    );
    rows.push(Row::Gap);
    rows
}

fn append_sections(
    rows: &mut Rows,
    [(left_title, left), (right_title, right)]: [(&'static str, &[Field]); 2],
    [left_width, right_width]: [u16; 2],
) {
    if right_width == 0 {
        for (title, fields) in [(left_title, left), (right_title, right)] {
            if fields.is_empty() {
                continue;
            }
            rows.extend([[Row::Section(title), Row::Gap], [Row::Gap, Row::Gap]]);
            for field in fields {
                rows.extend(
                    field_rows(*field, left_width)
                        .into_iter()
                        .map(|row| [row, Row::Gap]),
                );
            }
        }
        return;
    }
    rows.extend([
        [
            Row::Section(left_title),
            if right.is_empty() {
                Row::Gap
            } else {
                Row::Section(right_title)
            },
        ],
        [Row::Gap, Row::Gap],
    ]);
    for index in 0..left.len().max(right.len()) {
        let mut left = left
            .get(index)
            .map_or_else(Vec::new, |field| field_rows(*field, left_width))
            .into_iter();
        let mut right = right
            .get(index)
            .map_or_else(Vec::new, |field| field_rows(*field, right_width))
            .into_iter();
        rows.extend((0..left.len().max(right.len())).map(|_| {
            [
                left.next().unwrap_or(Row::Gap),
                right.next().unwrap_or(Row::Gap),
            ]
        }));
    }
}

fn columns(width: u16, wide: bool) -> [u16; 2] {
    if wide {
        let remaining = width - COLUMN_GAP;
        [remaining / 2, remaining - remaining / 2]
    } else {
        [width, 0]
    }
}

fn mode_label(mode: LaunchMode) -> &'static str {
    match mode {
        LaunchMode::Generated => "VTCode settings",
        LaunchMode::FullCommand => "Full remote command",
    }
}

fn mode_width(mode: LaunchMode) -> u16 {
    mode_label(mode).width() as u16 + 6
}

fn rows(form: &Form, widths: [u16; 2], inline_modes: bool) -> Rows {
    use LaunchMode::{FullCommand, Generated};
    let mut rows = vec![[Row::Section("Launch mode"), Row::Gap]];
    if inline_modes {
        rows.push([Row::Mode(Generated), Row::Mode(FullCommand)]);
    } else {
        rows.extend([
            [Row::Mode(Generated), Row::Gap],
            [Row::Mode(FullCommand), Row::Gap],
        ]);
    }
    rows.push([Row::Gap, Row::Gap]);
    let connection: &[Field] = &[
        (
            field::NAME,
            "Target name",
            "Development",
            "The name shown in Remote Explorer.",
        ),
        (
            field::HOST,
            "SSH host",
            "user@hostname or SSH alias",
            "Uses your SSH config, keys and agent.",
        ),
    ];
    let launch: (&str, &[Field]) = match form.launch_mode {
        Generated => (
            "Remote workspace",
            &[
                (
                    field::FOLDER,
                    "Project folder (optional)",
                    "~/project",
                    "Blank opens the remote working directory.",
                ),
                (
                    field::INSTALL_DIR,
                    "VTCode install directory",
                    "/opt/vtcode/bin",
                    "Directory containing vtcode. Blank uses the remote PATH.",
                ),
            ],
        ),
        FullCommand => (
            "Remote command",
            &[(
                field::REMOTE_COMMAND,
                "Command on remote host",
                "vtcode --headless /work/project",
                "Include vtcode --headless and any project folder in the command.",
            )],
        ),
    };
    append_sections(&mut rows, [("SSH connection", connection), launch], widths);
    rows.push([Row::Advanced, Row::Gap]);
    if form.advanced {
        rows.push([Row::Gap, Row::Gap]);
        let ssh: (&str, &[Field]) = (
            "SSH transport",
            &[(
                field::SSH_COMMAND,
                "Local SSH command",
                "ssh -e none -tt -p 2222",
                "Overrides the local SSH executable and flags.",
            )],
        );
        let sections = match form.launch_mode {
            Generated => [
                (
                    "Scheduler and shell",
                    &[
                        (
                            field::LAUNCH_PREFIX,
                            "Remote launch prefix",
                            "submitcmd --queue dev",
                            "Enter the scheduler command and flags. VTCode appends the headless launch.",
                        ),
                        (
                            field::SHELL,
                            "Remote startup shell",
                            "bash -ic",
                            "Runs the entire launch, including the prefix, after loading shell startup files.",
                        ),
                    ][..],
                ),
                ssh,
            ],
            FullCommand => [ssh, ("", &[])],
        };
        append_sections(&mut rows, sections, widths);
        rows.push([
            Row::Toggle(
                Form::GUI,
                form.gui.enabled(),
                "Show remote X11 windows locally",
                Action::ToggleGui,
            ),
            Row::Gap,
        ]);
        if form.gui.enabled() {
            rows.push([
                Row::Toggle(
                    Form::CLIPBOARD,
                    form.gui == crate::gui::Mode::Clipboard,
                    "Share text clipboard with remote apps",
                    Action::ToggleClipboard,
                ),
                Row::Gap,
            ]);
        }
    }
    rows
}

fn actions(form: &Form) -> [(&'static str, Action, usize, bool); 3] {
    let cancel = ("Cancel", Action::CloseForm, Form::CANCEL, false);
    if form.conflict {
        [
            ("Reload Saved", Action::ReloadForm, Form::RELOAD, false),
            ("Save a Copy", Action::SaveCopy, Form::SAVE_COPY, true),
            cancel,
        ]
    } else {
        [
            ("Save & Connect", Action::Save(true), Form::CONNECT, true),
            ("Save", Action::Save(false), Form::SAVE, false),
            cancel,
        ]
    }
}

fn form_button(
    f: &mut Frame,
    app: &mut App,
    area: Rect,
    label: &str,
    action: Action,
    primary: bool,
    focused: bool,
) {
    if area.is_empty() {
        return;
    }
    let interactive = !app.rendering_inactive_editor && !app.rendering_background_window;
    draw_dialog_button_with_hover(
        f,
        area,
        label,
        &app.colors,
        primary,
        interactive && focused,
        interactive && area.contains((app.mouse_col, app.mouse_row).into()),
        false,
        enabled(app, action),
    );
    if interactive {
        app.remote_targets.form_hits.push((area, action));
    }
}

pub(crate) fn draw_form_tab(f: &mut Frame, app: &mut App, area: Rect) {
    app.code_area = None;
    app.gutter_area = None;
    app.minimap_area = None;
    app.scrollbar_area = None;
    app.h_scrollbar_area = None;
    let Some(form) = &app.remote_targets.form else {
        return;
    };
    let interactive = !app.rendering_inactive_editor && !app.rendering_background_window;
    if interactive {
        app.remote_targets.form_area = area;
    }
    let style = Style::default()
        .fg(app.colors.fg_text)
        .bg(app.colors.bg_editor);
    f.render_widget(Paragraph::new("").style(style), area);
    let bg = app.colors.bg_editor;
    let dim = style.fg(app.colors.ui.description_color(bg));
    let accent = style.fg(app
        .colors
        .ui
        .readable_foreground(app.colors.fg_accent_blue, bg, 4.5));
    let padded = area.inner(Margin::new(
        if area.width >= 32 { 2 } else { 0 },
        u16::from(area.height >= 22),
    ));
    let width = padded.width.min(108);
    let content = Rect::new(
        padded.x + (padded.width - width) / 2,
        padded.y,
        width,
        padded.height,
    );
    if content.is_empty() {
        return;
    }

    let focus = form.focus;
    let launch_mode = form.launch_mode;
    let focused = form_has_focus(app);
    let conflict = form.conflict;
    let advanced_label = match (form.advanced, content.width >= 35) {
        (true, true) => "▾ Advanced connection options",
        (false, true) => "▸ Advanced connection options",
        (true, false) => "▾ Advanced options",
        (false, false) => "▸ Advanced options",
    };
    let controls = actions(form);
    let mut buttons = Vec::new();
    let mut x = 0;
    let mut y = 0;
    for (label, action, id, primary) in controls {
        let width = (label.width() as u16 + 4).min(content.width);
        if x > 0 && x + width > content.width {
            x = 0;
            y += 1;
        }
        buttons.push((Rect::new(x, y, width, 1), label, action, id, primary));
        x += width + 1;
    }
    let button_rows = y + 1;
    let header_rows = if content.height >= 15 && content.width >= 67 {
        3
    } else if content.height >= button_rows + 3 {
        1
    } else {
        0
    };
    let help_rows = u16::from(content.height >= button_rows + header_rows + 8);
    let footer_gap = u16::from(content.height >= button_rows + header_rows + 4);
    let errors = form.error.as_ref().map_or_else(Vec::new, |error| {
        App::wrap_setting_text_for_width(error, content.width.max(1) as usize)
    });
    let error_rows = (errors.len().min(3) as u16).min(
        content
            .height
            .saturating_sub(header_rows + button_rows + help_rows + footer_gap + 2),
    );
    let footer_rows = (button_rows + help_rows + error_rows + footer_gap).min(content.height);

    if header_rows > 0 {
        line(
            f,
            content,
            content.y,
            form.title(),
            style.add_modifier(Modifier::BOLD),
        );
    }
    if header_rows == 3 {
        line(
            f,
            content,
            content.y + 1,
            "Open a workspace over SSH. Authentication appears in a sign-in tab.",
            dim,
        );
    }

    let mut body = Rect::new(
        content.x,
        content.y + header_rows,
        content.width,
        content.height.saturating_sub(header_rows + footer_rows),
    );
    let wide = body.width >= TWO_COLUMN_WIDTH;
    let generated_width = mode_width(LaunchMode::Generated);
    let inline_modes =
        body.width.saturating_sub(2) >= generated_width + 1 + mode_width(LaunchMode::FullCommand);
    let mut widths = columns(body.width, wide);
    let mut layout = rows(form, widths, inline_modes);
    let scrollbar = layout.len() > body.height as usize && body.width > 8 && body.height > 0;
    if scrollbar {
        body.width -= 2;
        widths = columns(body.width, wide);
        layout = rows(form, widths, inline_modes);
    }
    let maximum = layout.len().saturating_sub(body.height as usize);
    let mut scroll = form.scroll.min(maximum);
    if interactive && form.reveal && body.height > 0 {
        if let Some(position) = layout.iter().position(|row| {
            row.iter().any(|cell| match cell {
                Row::Input(id, _) => *id == focus,
                Row::Mode(mode) => focus == Form::LAUNCH_MODE && *mode == launch_mode,
                Row::Advanced => focus == Form::ADVANCED,
                Row::Toggle(id, ..) => focus == *id,
                _ => false,
            })
        }) {
            let top = position.saturating_sub(usize::from(focus < field::COUNT && body.height > 1));
            let bottom = position + 1;
            if top < scroll {
                scroll = top;
            } else if bottom > scroll + body.height as usize {
                scroll = bottom.saturating_sub(body.height as usize);
            }
        }
    }
    if interactive {
        let form = app.remote_targets.form.as_mut().unwrap();
        form.scroll = scroll;
        form.reveal = body.height == 0;
        app.remote_targets.form_body = body;
        app.remote_targets.form_max_scroll = maximum;
    }

    let [left, right] = widths;
    for (offset, cells) in layout
        .iter()
        .skip(scroll)
        .take(body.height as usize)
        .enumerate()
    {
        let y = body.y + offset as u16;
        for (cell, column) in cells.iter().zip([
            Rect::new(body.x, y, left, 1),
            Rect::new(body.x + left + COLUMN_GAP, y, right, 1),
        ]) {
            match cell {
                Row::Section(label) => {
                    line(f, column, y, *label, accent.add_modifier(Modifier::BOLD))
                }
                Row::Label(id, label) => {
                    let label_style = if focused && *id == focus {
                        accent
                    } else {
                        style
                    };
                    line(
                        f,
                        column,
                        y,
                        *label,
                        label_style.add_modifier(Modifier::BOLD),
                    );
                }
                Row::Hint(hint) => line(f, column, y, hint.as_str(), dim),
                Row::Input(id, placeholder) => {
                    input(f, app, column, TextInputId::RemoteTarget(*id), placeholder)
                }
                Row::Mode(mode) => {
                    let selected = *mode == launch_mode;
                    let label =
                        format!("{} {}", if selected { '●' } else { '○' }, mode_label(*mode));
                    let offset = if inline_modes && *mode == LaunchMode::FullCommand {
                        generated_width + 1
                    } else {
                        0
                    };
                    form_button(
                        f,
                        app,
                        Rect::new(
                            body.x + offset,
                            y,
                            mode_width(*mode).min(body.width.saturating_sub(offset)),
                            1,
                        ),
                        &label,
                        Action::LaunchMode(*mode),
                        false,
                        focused && selected && focus == Form::LAUNCH_MODE,
                    );
                }
                Row::Advanced => form_button(
                    f,
                    app,
                    Rect::new(body.x, y, body.width.min(37), 1),
                    advanced_label,
                    Action::Advanced,
                    false,
                    focused && focus == Form::ADVANCED,
                ),
                Row::Toggle(id, checked, text, action) => form_button(
                    f,
                    app,
                    Rect::new(body.x, y, body.width.min(text.width() as u16 + 8), 1),
                    &format!("[{}] {text}", if *checked { 'x' } else { ' ' }),
                    *action,
                    false,
                    focused && focus == *id,
                ),
                Row::Gap => {}
            }
        }
    }
    if scrollbar {
        let (track, thumb) = app.colors.ui.scrollbar_colors(bg, false, false);
        crate::ui_widgets::VerticalScrollbar::new(
            content.right() - 1,
            body.y,
            body.height,
            layout.len(),
            scroll,
        )
        .symbols('█', '│')
        .colors(thumb, track, bg)
        .render(f);
    }

    if footer_gap > 0 {
        f.render_widget(
            Block::new()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(app.colors.ui.description_color(bg))),
            Rect::new(content.x, body.bottom(), content.width, 1),
        );
    }
    for (offset, error) in errors.iter().take(error_rows as usize).enumerate() {
        line(
            f,
            content,
            body.bottom() + footer_gap + offset as u16,
            error.as_str(),
            style.fg(app.colors.ui.error_text_color(bg)),
        );
    }
    let button_y = content
        .bottom()
        .saturating_sub(button_rows + help_rows)
        .max(content.y);
    for (relative, label, action, id, primary) in buttons {
        let y = button_y + relative.y;
        if y < content.bottom() - help_rows {
            form_button(
                f,
                app,
                Rect::new(content.x + relative.x, y, relative.width, 1),
                label,
                action,
                primary,
                focused && focus == id,
            );
        }
    }
    if help_rows > 0 {
        let help = if conflict {
            "Reload replaces this draft. Save a Copy keeps both."
        } else if focused && focus == Form::LAUNCH_MODE {
            "←/→ Change mode · Tab Next"
        } else if content.width < 49 {
            "Tab Next · Ctrl+S Save"
        } else {
            "Tab Next · Ctrl+S Save · Ctrl+Enter Connect"
        };
        line(f, content, content.bottom() - 1, help, dim);
    }
}
