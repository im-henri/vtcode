use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};

fn fixture(entry: ChatEntry) -> (App, Terminal<TestBackend>) {
    let mut app = tests::seeded();
    let session = app.chat.session_mut().unwrap();
    *session = Session::new(session.id.clone());
    session.push(entry);
    let mut terminal = Terminal::new(TestBackend::new(32, 45)).unwrap();
    paint(&mut app, &mut terminal);
    (app, terminal)
}

fn paint(app: &mut App, terminal: &mut Terminal<TestBackend>) {
    app.text_input_regions.clear();
    terminal
        .draw(|frame| draw(frame, app, frame.area()))
        .unwrap();
}

fn position(app: &App, needle: &str, after: bool) -> (u16, u16) {
    let area = app.chat.transcript_area.unwrap();
    for (n, row) in app
        .chat
        .cache
        .rows
        .iter()
        .skip(app.chat.scroll)
        .take(area.height.into())
        .enumerate()
    {
        let text = row.line.to_string();
        if let Some(byte) = text.find(needle) {
            let prefix = &text[..byte + if after { needle.len() } else { 0 }];
            return (area.x + prefix.width() as u16, area.y + n as u16);
        }
    }
    panic!("missing visible text {needle}");
}

fn mouse(app: &mut App, kind: MouseEventKind, (column, row): (u16, u16)) {
    crate::mouse::handle_mouse(
        app,
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        },
    );
}
fn drag(app: &mut App, from: (u16, u16), to: (u16, u16)) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), from);
    mouse(app, MouseEventKind::Drag(MouseButton::Left), to);
    mouse(app, MouseEventKind::Up(MouseButton::Left), to);
}
fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    crate::input_keyboard::handle_keyboard_event(app, KeyEvent::new(code, modifiers));
}

#[test]
fn copies_wrapped_styled_transcript_and_preserves_a_composer_draft() {
    let _clipboard = crate::clipboard::test_terminal_clipboard();
    let message = "Start **界e\u{301}** with enough extra words to wrap the first paragraph.\n\nSecond paragraph ends here.";
    let (mut app, mut terminal) = fixture(ChatEntry::Agent(message.into()));
    app.chat.input = "draft stays".into();
    app.chat.cursor = app.chat.input.len();
    paint(&mut app, &mut terminal);
    let first = position(&app, "界", false);
    let last = position(&app, "Second", true);
    drag(&mut app, last, (first.0 + 1, first.1)); // second cell of a wide glyph
    paint(&mut app, &mut terminal);
    let selected_bg = app
        .colors
        .ui
        .input_selection_style(app.colors.bg_sidebar)
        .bg
        .unwrap();
    assert_eq!(terminal.backend().buffer()[first].bg, selected_bg);
    assert!(!app.is_menu_cmd_disabled("copy"));
    key(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    let expected = "界e\u{301} with enough extra words to wrap the first paragraph.\n\nSecond";
    assert_eq!(crate::clipboard::get_text().unwrap(), expected);
    assert_eq!(app.clipboard_history.back().unwrap(), expected);
    assert_eq!(app.chat.input, "draft stays");
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.chat_transcript_has_selection());
    assert_eq!(app.active_pane, ActivePane::Chat);
}

#[test]
fn dragging_a_user_request_copies_code_without_padding_or_soft_breaks() {
    let _clipboard = crate::clipboard::test_terminal_clipboard();
    let code = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let (mut app, mut terminal) = fixture(ChatEntry::User(format!("```text\n{code}\n  tail\n```")));
    let from = position(&app, "012345", false);
    let to = position(&app, "tail", true);
    drag(&mut app, from, to);
    assert!(app.chat.picker.is_none());
    mouse(&mut app, MouseEventKind::Down(MouseButton::Right), to);
    assert!(app.context_menu_active);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(!app.context_menu_active);
    assert_eq!(
        crate::clipboard::get_text().unwrap(),
        format!("{code}\n  tail")
    );
    let input = "composer text";
    app.chat.input = input.into();
    paint(&mut app, &mut terminal);
    let region = app.text_input_area(TextInputId::Chat).unwrap();
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        (region.x, region.y),
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        (region.x, region.y),
    );
    key(&mut app, KeyCode::Char('a'), KeyModifiers::CONTROL);
    key(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(crate::clipboard::get_text().unwrap(), input);
}

#[test]
fn editor_tab_selection_survives_scrolling_and_new_agent_output() {
    let _clipboard = crate::clipboard::test_terminal_clipboard();
    let (mut app, _) = fixture(ChatEntry::Agent("Selecting here".into()));
    let id = app.chat.selected.clone().unwrap();
    app.place_chat_in_editor(id, 0, None);
    let mut terminal = Terminal::new(TestBackend::new(120, 35)).unwrap();
    let draw = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    };
    draw(&mut app, &mut terminal);
    let from = position(&app, "Selecting", false);
    let to = position(&app, "Selecting", true);
    drag(&mut app, from, to);
    for n in 0..15 {
        app.chat
            .session_mut()
            .unwrap()
            .push(ChatEntry::Agent(format!("New reply {n}")));
    }
    draw(&mut app, &mut terminal);
    mouse(&mut app, MouseEventKind::ScrollDown, from);
    draw(&mut app, &mut terminal);
    assert!(app.chat.scroll > 0);
    key(&mut app, KeyCode::Char('c'), KeyModifiers::SUPER);
    assert_eq!(crate::clipboard::get_text().unwrap(), "Selecting");
}
