//! Trusted dialogs for extension accounts and confirmed requests.
//!
//! Only the editor draws these, above everything else, and it takes all input
//! while one is open. The token stays in a wiped buffer: no undo history, no
//! copying, no shared text-input code, and no extension callbacks.
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    app::App,
    extension_comments::Event,
    extension_service_policy as policy,
    extension_service_vault::{Secret, store_name},
    extension_services::{Context, Prepared, Prompt, State, Verified, clean_line, clean_text},
};

/// A dialog that opens mid-sentence must not take the next key or click as an
/// answer, so its buttons start working a moment later.
const ARM_DELAY: Duration = Duration::from_millis(700);
const MAX_FIELD: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Control {
    Server,
    Username,
    Token,
    Remember,
    Accept,
    SignOut,
    Cancel,
}

enum Kind {
    SignIn {
        server: String,
        username: String,
        token: Secret,
        remember: bool,
    },
    Approve {
        server: String,
        username: String,
    },
    Manage {
        server: String,
        username: String,
    },
    Confirm(Option<Prepared>),
}

pub(crate) struct Dialog {
    id: u64,
    context: Arc<Context>,
    service: usize,
    kind: Kind,
    focus: Control,
    opened: Instant,
    busy: bool,
    error: Option<String>,
    scroll: usize,
    max_scroll: usize,
    /// The last frame had room for the dialog.
    readable: bool,
    /// The end of the details has been on screen. The extension chooses what
    /// comes first, so it could push the part that matters out of sight.
    read: bool,
    hits: Vec<(Rect, Control)>,
}

impl Dialog {
    fn new(context: Arc<Context>, service: usize, kind: Kind) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let focus = match kind {
            Kind::SignIn { .. } => Control::Server,
            // Accidental Enter must never grant or send anything.
            _ => Control::Cancel,
        };
        Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            context,
            service,
            kind,
            focus,
            opened: Instant::now(),
            busy: false,
            error: None,
            scroll: 0,
            max_scroll: 0,
            readable: false,
            read: false,
            hits: Vec::new(),
        }
    }

    fn controls(&self) -> &'static [Control] {
        use Control::*;
        match self.kind {
            Kind::SignIn { .. } if store_name().is_some() || cfg!(test) => {
                &[Server, Username, Token, Remember, Accept, Cancel]
            }
            Kind::SignIn { .. } => &[Server, Username, Token, Accept, Cancel],
            Kind::Approve { .. } => &[Accept, SignOut, Cancel],
            Kind::Manage { .. } => &[SignOut, Cancel],
            Kind::Confirm(_) => &[Accept, Cancel],
        }
    }

    fn label(&self, control: Control) -> &'static str {
        match (control, &self.kind) {
            (Control::Accept, Kind::SignIn { .. }) if self.busy => "Checking…",
            (Control::Accept, Kind::SignIn { .. }) => "Sign in",
            (Control::Accept, Kind::Approve { .. }) => "Allow",
            (Control::Accept, _) => "Send",
            (Control::SignOut, _) => "Sign out",
            (_, Kind::Manage { .. }) => "Close",
            _ => "Cancel",
        }
    }

    fn enabled(&self, control: Control) -> bool {
        match control {
            Control::Cancel => true,
            Control::Accept => !self.busy && self.readable && self.read,
            _ => !self.busy,
        }
    }

    fn step(&mut self, back: bool) {
        let controls = self.controls();
        let current = controls.iter().position(|&c| c == self.focus).unwrap_or(0);
        for offset in 1..=controls.len() {
            let index = if back {
                (current + controls.len() - offset) % controls.len()
            } else {
                (current + offset) % controls.len()
            };
            if self.enabled(controls[index]) {
                self.focus = controls[index];
                return;
            }
        }
    }

    fn insert(&mut self, text: &str) {
        if self.busy {
            return;
        }
        let focus = self.focus;
        let Kind::SignIn {
            server,
            username,
            token,
            ..
        } = &mut self.kind
        else {
            return;
        };
        let field = match focus {
            Control::Server => server,
            Control::Username => username,
            Control::Token => {
                token.push(text);
                self.error = None;
                return;
            }
            _ => return,
        };
        for ch in clean_line(text.trim()).chars() {
            if field.len() + ch.len_utf8() <= MAX_FIELD {
                field.push(ch);
            }
        }
        self.error = None;
    }

    fn erase(&mut self, all: bool) {
        if self.busy {
            return;
        }
        let focus = self.focus;
        if let Kind::SignIn {
            server,
            username,
            token,
            ..
        } = &mut self.kind
        {
            match (focus, all) {
                (Control::Server, false) => drop(server.pop()),
                (Control::Server, true) => server.clear(),
                (Control::Username, false) => drop(username.pop()),
                (Control::Username, true) => username.clear(),
                (Control::Token, false) => token.pop(),
                (Control::Token, true) => token.clear(),
                _ => {}
            }
        }
    }
}

/// Open the next requested dialog, and close one whose extension has gone.
pub(crate) fn poll(app: &mut App) -> bool {
    if let Some(dialog) = &app.service_prompt {
        let gone = !app.extension_manager.owns_services(&dialog.context)
            || matches!(&dialog.kind, Kind::Confirm(Some(request)) if request.abandoned());
        if gone {
            close(app);
        }
        return gone;
    }
    let Some((context, prompt)) = app.extension_manager.take_service_prompt() else {
        return false;
    };
    let dialog = match prompt {
        Prompt::Confirm(request) => {
            let service = request.service;
            Dialog::new(context, service, Kind::Confirm(Some(request)))
        }
        Prompt::Account(service) => {
            let (status, error) = match context.account(service) {
                Ok(status) => (Some(status), None),
                // A damaged entry is replaced by signing in again.
                Err(error) => (None, Some(error)),
            };
            let (state, server, username) = status.map_or_else(
                || (State::SignedOut, None, None),
                |status| (status.state, status.server, status.username),
            );
            let server = server.unwrap_or_default();
            let username = username.unwrap_or_default();
            let kind = match state {
                State::SignedOut => Kind::SignIn {
                    server,
                    username,
                    token: Secret::default(),
                    remember: true,
                },
                State::NeedsApproval => Kind::Approve { server, username },
                State::Ready => Kind::Manage { server, username },
            };
            let mut dialog = Dialog::new(context, service, kind);
            dialog.error = error;
            dialog
        }
    };
    // An interrupted gesture or shortcut must not resume underneath.
    app.clear_drag_states();
    app.text_input_drag = None;
    app.chord_pending = false;
    app.cancel_extension_pointer_capture();
    app.service_prompt = Some(Box::new(dialog));
    true
}

pub(crate) fn open_id(app: &App) -> Option<u64> {
    app.service_prompt.as_ref().map(|dialog| dialog.id)
}

fn close(app: &mut App) {
    if let Some(mut dialog) = app.service_prompt.take()
        && let Kind::Confirm(request) = &mut dialog.kind
        && let Some(request) = request.take()
    {
        Context::decline(&request);
    }
}

fn account_changed(app: &mut App, context: &Context, service: usize) {
    let event = Event::AccountChanged {
        service: context.services[service].id.clone(),
    };
    let snapshot = app.extension_editor_context_snapshot();
    // Error OK: the extension may have unloaded; the account itself is updated
    let _ = app
        .extension_manager
        .queue_comment_event(&context.extension_id, &event, snapshot);
}

/// After signing out of everything, so no extension keeps showing data.
pub(crate) fn tell_all_accounts_changed(app: &mut App) {
    let contexts: Vec<_> = app
        .extension_manager
        .records
        .iter()
        .filter_map(|record| record.services.clone())
        .collect();
    for context in contexts {
        for service in 0..context.services.len() {
            account_changed(app, &context, service);
        }
    }
}

fn activate(app: &mut App, control: Control) {
    let Some(dialog) = app.service_prompt.as_mut() else {
        return;
    };
    if !dialog.enabled(control) {
        if control == Control::Accept && !dialog.busy && !dialog.read {
            dialog.error = Some("Read to the end first: scroll or press Page Down".into());
        }
        return;
    }
    dialog.focus = control;
    match control {
        Control::Cancel => return close(app),
        Control::Remember => {
            if let Kind::SignIn { remember, .. } = &mut dialog.kind {
                *remember = !*remember;
            }
            return;
        }
        Control::Server | Control::Username | Control::Token => return,
        Control::Accept | Control::SignOut => {}
    }
    if dialog.opened.elapsed() < ARM_DELAY {
        return;
    }
    let context = dialog.context.clone();
    let service = dialog.service;
    let result = match (&mut dialog.kind, control) {
        (
            Kind::SignIn {
                server,
                username,
                token,
                ..
            },
            Control::Accept,
        ) => {
            let (server, username, token) = (server.clone(), username.clone(), token.clone());
            let prompt = dialog.id;
            let sender = app.background.sender.clone();
            dialog.busy = true;
            dialog.error = None;
            dialog.focus = Control::Cancel;
            let started = std::thread::Builder::new()
                .name("extension-sign-in".into())
                .spawn(move || {
                    let result = context.verify(service, &server, &username, &token);
                    // Error OK: receiver dropped means the editor is closing
                    let _ = sender.send(crate::background::BackgroundResult::ExtensionSignIn {
                        prompt,
                        result,
                    });
                });
            if started.is_err() {
                dialog.busy = false;
                dialog.error = Some("Could not start the sign-in check".into());
            }
            return;
        }
        (Kind::Confirm(request), Control::Accept) => {
            if let Some(request) = request.take() {
                context.send(request);
            }
            app.service_prompt = None;
            return;
        }
        (_, Control::Accept) => context.approve(service),
        (_, Control::SignOut) => context.sign_out(service),
        _ => return,
    };
    match result {
        Ok(()) => {
            app.service_prompt = None;
            account_changed(app, &context, service);
        }
        Err(error) => dialog.error = Some(error),
    }
}

/// Save checked credentials only if their own dialog is still waiting.
pub(crate) fn finish_sign_in(app: &mut App, prompt: u64, result: Result<Verified, String>) {
    let Some(dialog) = app
        .service_prompt
        .as_mut()
        .filter(|dialog| dialog.id == prompt && dialog.busy)
    else {
        return;
    };
    dialog.busy = false;
    let Kind::SignIn { remember, .. } = &dialog.kind else {
        return;
    };
    let remember = *remember && (store_name().is_some() || cfg!(test));
    match result.and_then(|verified| dialog.context.save(&verified, remember)) {
        Ok(()) => {
            let (context, service) = (dialog.context.clone(), dialog.service);
            app.service_prompt = None;
            app.notify(format!("Signed in to {}", context.services[service].title));
            account_changed(app, &context, service);
        }
        Err(error) => {
            dialog.error = Some(error);
            dialog.focus = Control::Token;
        }
    }
}

/// Takes every key while a dialog is open.
pub(crate) fn handle_key(app: &mut App, key: KeyEvent) -> bool {
    let Some(dialog) = app.service_prompt.as_mut() else {
        return false;
    };
    if key.kind == KeyEventKind::Release {
        return true;
    }
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => close(app),
        KeyCode::Tab | KeyCode::Down | KeyCode::Right => dialog.step(false),
        KeyCode::BackTab | KeyCode::Up | KeyCode::Left => dialog.step(true),
        KeyCode::PageDown => dialog.scroll = (dialog.scroll + 5).min(dialog.max_scroll),
        KeyCode::PageUp => dialog.scroll = dialog.scroll.saturating_sub(5),
        KeyCode::Enter if key.kind == KeyEventKind::Press => match dialog.focus {
            Control::Server | Control::Username => dialog.step(false),
            Control::Token => activate(app, Control::Accept),
            focus => activate(app, focus),
        },
        KeyCode::Char(' ')
            if !matches!(
                dialog.focus,
                Control::Server | Control::Username | Control::Token
            ) =>
        {
            if key.kind == KeyEventKind::Press {
                let focus = dialog.focus;
                activate(app, focus);
            }
        }
        KeyCode::Char('v' | 'V') if control && !key.modifiers.contains(KeyModifiers::ALT) => {
            // Terminals that pass Ctrl+V through leave reading to the editor.
            if let Ok(text) = crate::clipboard::get_text() {
                let text = zeroize::Zeroizing::new(text);
                dialog.insert(&text);
            }
        }
        KeyCode::Char('u' | 'U') if control => dialog.erase(true),
        KeyCode::Backspace => dialog.erase(control),
        // AltGr arrives as Ctrl+Alt and types ordinary characters such as @.
        KeyCode::Char(ch) if !control || key.modifiers.contains(KeyModifiers::ALT) => {
            dialog.insert(ch.encode_utf8(&mut [0; 4]));
        }
        _ => {}
    }
    true
}

pub(crate) fn paste(app: &mut App, text: &str) {
    if let Some(dialog) = app.service_prompt.as_mut() {
        dialog.insert(text);
    }
}

/// Takes every pointer event while a dialog is open.
pub(crate) fn handle_mouse(app: &mut App, mouse: MouseEvent) -> bool {
    let Some(dialog) = app.service_prompt.as_mut() else {
        return false;
    };
    (app.mouse_col, app.mouse_row) = (mouse.column, mouse.row);
    match mouse.kind {
        MouseEventKind::ScrollDown => dialog.scroll = (dialog.scroll + 2).min(dialog.max_scroll),
        MouseEventKind::ScrollUp => dialog.scroll = dialog.scroll.saturating_sub(2),
        MouseEventKind::Down(MouseButton::Left) => {
            let hit = dialog
                .hits
                .iter()
                .find(|(area, _)| area.contains((mouse.column, mouse.row).into()))
                .map(|&(_, control)| control);
            if let Some(control) = hit {
                activate(app, control);
            }
        }
        _ => {}
    }
    true
}

/// Wrap by display width. Long unbroken text is split, never cut off.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(2);
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for word in line.split_inclusive(' ') {
            if used > 0 && used + word.trim_end().width() > width {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            for ch in word.chars() {
                let size = ch.width().unwrap_or(0);
                if used + size > width {
                    rows.push(std::mem::take(&mut row));
                    used = 0;
                    if ch == ' ' {
                        continue;
                    }
                }
                row.push(ch);
                used += size;
            }
        }
        rows.push(row);
    }
    rows
}

/// The end of a field, where typing happens.
fn tail(text: &str, width: usize) -> String {
    let mut used = 0;
    let mut start = text.len();
    for (index, ch) in text.char_indices().rev() {
        used += ch.width().unwrap_or(0);
        if used > width {
            break;
        }
        start = index;
    }
    text[start..].to_owned()
}

fn origin_note(context: &Context) -> String {
    if context.repository.is_empty() {
        format!("{} {} (local copy)", context.name, context.version)
    } else {
        format!(
            "{} {} from {}",
            context.name, context.version, context.repository
        )
    }
}

fn title(dialog: &Dialog) -> String {
    let service = &dialog.context.services[dialog.service].title;
    match dialog.kind {
        Kind::SignIn { .. } => format!("Sign in to {service}"),
        Kind::Approve { .. } => format!("{} has changed", dialog.context.name),
        Kind::Manage { .. } => format!("{service} account"),
        Kind::Confirm(_) => format!("Send this to {service}?"),
    }
}

/// Text above the fields, which must always fit.
fn intro(dialog: &Dialog) -> String {
    let source = origin_note(&dialog.context);
    match &dialog.kind {
        Kind::SignIn { server, .. } => {
            let destination = if server.trim().is_empty() {
                "VTCode sends the token only to the server you enter.".to_owned()
            } else {
                policy::server(server).map_or_else(
                    |error| format!("{error}."),
                    |server| format!("VTCode sends the token only to {server}"),
                )
            };
            format!(
                "For {source}\nThe extension never sees your token. Create a separate token for VTCode, so you can revoke it on its own.\n{destination}"
            )
        }
        Kind::Approve { server, username } => format!(
            "{source} is not the version you approved. It stays locked until you allow it to use your account.\nAccount: {username} at {server}"
        ),
        Kind::Manage { server, username } => {
            format!("{source}\nSigned in as {username} at {server}")
        }
        Kind::Confirm(request) => request.as_ref().map_or_else(String::new, |request| {
            format!(
                "{source}\nSent as {}. Others may see the result.\n{} {}",
                request.username,
                request.method.as_str(),
                request.address
            )
        }),
    }
}

/// The scrollable part: what the extension may do, or the exact request body.
fn details(dialog: &Dialog) -> String {
    if let Kind::Confirm(request) = &dialog.kind {
        return request
            .as_ref()
            .and_then(|request| request.body.as_ref())
            .and_then(|body| serde_json::to_string_pretty(body).ok())
            .map_or_else(|| "No content".into(), |body| clean_text(&body));
    }
    let service = &dialog.context.services[dialog.service];
    let mut text = String::from("It can only make these requests:");
    let mut rules: Vec<_> = service.requests.iter().collect();
    rules.sort_by_key(|rule| rule.method == policy::Method::Get);
    for rule in rules {
        text.push_str(&format!("\n  {:<6} {}", rule.method.as_str(), rule.path));
        if rule.confirm {
            text.push_str("  (asks you every time)");
        }
    }
    for page in &service.browse {
        text.push_str(&format!("\n  Open in browser {page}"));
    }
    text
}

pub(crate) fn draw(f: &mut Frame, app: &mut App) {
    let Some(dialog) = app.service_prompt.as_mut() else {
        return;
    };
    let colors = &app.colors;
    let screen = f.area();
    let bg = colors.ui.bg_widget;
    let text = Style::default().fg(colors.ui.widget_text_color(bg)).bg(bg);
    let muted = text.fg(colors.ui.description_color(bg));
    let width = screen.width.saturating_sub(2).min(84);
    let inner_width = usize::from(width.saturating_sub(4));
    dialog.hits.clear();
    dialog.readable = false;

    let intro = intro(dialog);
    // Where the extension came from is secondary, except when it changed.
    let source = match dialog.kind {
        Kind::Approve { .. } => 0,
        _ => wrap(intro.lines().next().unwrap_or(""), inner_width).len(),
    };
    let intro = wrap(&intro, inner_width);
    let error = dialog
        .error
        .as_ref()
        .map(|error| wrap(&clean_line(error), inner_width))
        .unwrap_or_default();
    let details = wrap(&details(dialog), inner_width.saturating_sub(1));
    let fields = match dialog.kind {
        Kind::SignIn { .. } => dialog.controls().len() - 2 + 1,
        _ => 0,
    };
    // Borders, intro, gap, fields, details, error, gap and buttons.
    let fixed = 2 + intro.len() + 1 + fields + error.len() + 2;
    let room = usize::from(screen.height).saturating_sub(fixed);
    if width < 40 || room < 2 {
        let area = screen.intersection(Rect::new(0, 0, screen.width, 3));
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(
                "Make the window larger to answer this request, or press Escape to cancel.",
            )
            .wrap(ratatui::widgets::Wrap { trim: true })
            .style(text),
            area,
        );
        return;
    }
    dialog.readable = true;
    let detail_rows = details.len().min(room).min(18);
    dialog.max_scroll = details.len() - detail_rows;
    dialog.scroll = dialog.scroll.min(dialog.max_scroll);
    dialog.read |= dialog.scroll == dialog.max_scroll;
    let height = (fixed + detail_rows) as u16;
    let area = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );
    f.render_widget(Clear, area);
    f.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(colors.fg_accent).bg(bg))
            .title(Span::styled(
                format!(" VTCode: {} ", title(dialog)),
                text.add_modifier(Modifier::BOLD),
            ))
            .style(text),
        area,
    );
    let x = area.x + 2;
    let mut y = area.y + 1;
    let row = |y: u16| Rect::new(x, y, inner_width as u16, 1);
    for (index, line) in intro.iter().enumerate() {
        let style = if index < source { muted } else { text };
        f.render_widget(Paragraph::new(line.as_str()).style(style), row(y));
        y += 1;
    }
    y += 1;

    if let Kind::SignIn {
        server,
        username,
        token,
        remember,
    } = &dialog.kind
    {
        let input = colors.ui.input_style(bg);
        let masked = "•".repeat(token.chars());
        for (control, label, value, hint) in [
            (
                Control::Server,
                "Server",
                server.as_str(),
                "review.example.com",
            ),
            (Control::Username, "User name", username.as_str(), ""),
            (
                Control::Token,
                "Token",
                masked.as_str(),
                "From the server's account settings",
            ),
        ] {
            let focused = dialog.focus == control && !dialog.busy;
            f.render_widget(
                Paragraph::new(label).style(if focused {
                    text.add_modifier(Modifier::BOLD)
                } else {
                    text
                }),
                row(y),
            );
            let field = Rect::new(x + 11, y, inner_width as u16 - 11, 1);
            let mut spans = vec![Span::styled(
                tail(value, usize::from(field.width) - 1),
                input,
            )];
            if focused {
                spans.push(Span::styled(" ", input.add_modifier(Modifier::REVERSED)));
            }
            if value.is_empty() {
                let fill = input.bg.unwrap_or(bg);
                spans.push(Span::styled(
                    hint,
                    input.fg(colors.ui.description_color(fill)),
                ));
            }
            f.render_widget(Paragraph::new(Line::from(spans)).style(input), field);
            dialog.hits.push((field, control));
            y += 1;
        }
        if dialog.controls().contains(&Control::Remember) {
            let label = format!(
                "[{}] Keep me signed in ({})",
                if *remember { "x" } else { " " },
                store_name().unwrap_or("system credential store")
            );
            let style = if dialog.focus == Control::Remember {
                text.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                text
            };
            let hit = Rect::new(x, y, (label.width() as u16).min(inner_width as u16), 1);
            f.render_widget(Paragraph::new(label).style(style), hit);
            dialog.hits.push((hit, Control::Remember));
            y += 1;
        }
        y += 1;
    }

    for line in &details[dialog.scroll..dialog.scroll + detail_rows] {
        let style = if matches!(dialog.kind, Kind::Confirm(_)) {
            text
        } else {
            muted
        };
        f.render_widget(Paragraph::new(line.as_str()).style(style), row(y));
        y += 1;
    }
    for line in &error {
        f.render_widget(
            Paragraph::new(line.as_str()).style(text.fg(colors.ui.error_text_color(bg))),
            row(y),
        );
        y += 1;
    }
    y += 1;
    // Beside the buttons, where it cannot cover what it points to.
    if dialog.max_scroll > 0 {
        let marker = match dialog.max_scroll - dialog.scroll {
            0 => "End".to_owned(),
            more => format!("↓ {more} more lines"),
        };
        f.render_widget(
            Paragraph::new(marker).style(text.add_modifier(Modifier::BOLD)),
            row(y),
        );
    }
    let mut right = x + inner_width as u16;
    let buttons = dialog
        .controls()
        .iter()
        .copied()
        .filter(|c| matches!(c, Control::Accept | Control::SignOut | Control::Cancel));
    for control in buttons.rev() {
        let label = dialog.label(control);
        let size = label.width() as u16 + 4;
        right = right.saturating_sub(size);
        let hit = Rect::new(right, y, size, 1);
        crate::ui_widgets::draw_dialog_button(
            f,
            hit,
            label,
            colors,
            control == Control::Accept,
            dialog.focus == control || hit.contains((app.mouse_col, app.mouse_row).into()),
            control == Control::SignOut,
            dialog.enabled(control),
        );
        dialog.hits.push((hit, control));
        right = right.saturating_sub(1);
    }
}

#[cfg(test)]
#[path = "ui_service_prompt_tests.rs"]
pub(crate) mod tests;
