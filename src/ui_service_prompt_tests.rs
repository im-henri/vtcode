use super::*;
use crate::extension_services::tests::{Server, answer, context, record, sign_in};
use ratatui::{Terminal, backend::TestBackend};

const TOKEN: &str = "sk_fake_dialog_token_42";

/// The event loop's own route, where macros and the screencast record keys.
fn route(app: &mut App, key: KeyEvent) {
    let (_sender, receiver) = std::sync::mpsc::channel();
    let mut pump = crate::app_event_loop::TerminalEventPump::from_receiver(receiver);
    crate::app_event_loop::handle_keyboard_input(app, &mut pump, key);
}

fn key(app: &mut App, code: KeyCode) {
    route(app, KeyEvent::new(code, KeyModifiers::NONE));
}

fn text(app: &mut App, value: &str) {
    for ch in value.chars() {
        key(app, KeyCode::Char(ch));
    }
}

fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| draw(f, app)).unwrap();
    dump(&terminal, "dialog");
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                + "\n"
        })
        .collect()
}

/// Themed cells for a visual check, as the other extension tests write them.
pub(crate) fn dump(terminal: &Terminal<TestBackend>, name: &str) {
    let Some(directory) = std::env::var_os("VTCODE_REVIEW_VISUAL_DIR") else {
        return;
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let buffer = terminal.backend().buffer();
    let cells: Vec<_> = buffer
        .content
        .iter()
        .map(|cell| {
            serde_json::json!({"text": cell.symbol(), "fg": format!("{:?}", cell.fg),
                "bg": format!("{:?}", cell.bg)})
        })
        .collect();
    let path = std::path::PathBuf::from(directory).join(format!(
        "{name}-{}.json",
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let data = serde_json::json!({"width": buffer.area.width, "height": buffer.area.height,
        "cells": cells});
    std::fs::write(path, data.to_string()).unwrap();
}

fn armed(app: &mut App) {
    let past = Instant::now().checked_sub(ARM_DELAY * 2).unwrap();
    app.service_prompt.as_mut().unwrap().opened = past;
}

fn app_with(context: &Arc<Context>) -> App {
    let mut app = App::test_new();
    let id = context.extension_id.clone();
    app.extension_manager.records = vec![record(Some(context.clone()), None, &id)];
    app.extension_manager.rebuild_index();
    app
}

fn publish(context: &Arc<Context>, message: &str) -> Arc<crate::extension_services::Pending> {
    let request = serde_json::from_value(serde_json::json!({
        "service": "review", "method": "POST", "path": "/publish", "body": {"message": message}
    }))
    .unwrap();
    context.request(request, true).unwrap()
}

fn posts(server: &Server) -> usize {
    let seen = server.seen.lock().unwrap();
    seen.iter()
        .filter(|request| request.starts_with("POST "))
        .count()
}

#[test]
fn typed_tokens_are_masked_and_never_recorded() {
    let context = context("dialog.masked", "code");
    let mut app = app_with(&context);
    app.macro_recording = true;
    app.screencast_mode = true;
    key(&mut app, KeyCode::Down);
    assert!(app.macro_buffer.len() == 1 && app.screencast_keys.len() == 1);
    app.macro_buffer.clear();
    app.screencast_keys.clear();
    context.manage("review", true).unwrap();
    assert!(poll(&mut app));
    text(&mut app, "review.example");
    key(&mut app, KeyCode::Tab);
    text(&mut app, "alice");
    key(&mut app, KeyCode::Tab);
    text(&mut app, "sk_fake_");
    paste(&mut app, "dialog_token_42\r\n");
    let Kind::SignIn { token, .. } = &app.service_prompt.as_ref().unwrap().kind else {
        panic!("expected sign-in");
    };
    assert_eq!(token.expose(), TOKEN);
    let view = screen(&mut app, 100, 36);
    assert!(
        !view.contains("sk_fake") && !view.contains("dialog_token"),
        "{view}"
    );
    assert!(view.contains(&"•".repeat(TOKEN.len())), "{view}");
    assert!(view.contains("only to https://review.example"), "{view}");
    assert!(
        view.contains("POST   /publish  (asks you every time)"),
        "{view}"
    );
    assert!(app.macro_buffer.is_empty() && app.screencast_keys.is_empty());
    assert!(app.clipboard_history.is_empty());

    // Copy shortcuts do nothing, and the dialog forgets everything on close.
    for code in ['a', 'c', 'x', 'z'] {
        route(
            &mut app,
            KeyEvent::new(KeyCode::Char(code), KeyModifiers::CONTROL),
        );
    }
    assert!(!screen(&mut app, 100, 36).contains("sk_fake"));
    assert!(app.macro_buffer.is_empty() && app.screencast_keys.is_empty());
    key(&mut app, KeyCode::Esc);
    assert!(app.service_prompt.is_none() && app.macro_buffer.is_empty());
    assert!(!handle_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)
    ));
}

#[test]
fn lookalike_and_insecure_servers_are_visible_before_signing_in() {
    let context = context("dialog.server", "code");
    let mut app = app_with(&context);
    context.manage("review", true).unwrap();
    poll(&mut app);
    for (typed, shown) in [
        ("revi\u{435}w.example", "xn--"),
        ("http://review.example", "Only https://"),
        ("https://good.example@evil.example", "Leave the user name"),
    ] {
        handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
        );
        text(&mut app, typed);
        let view = screen(&mut app, 100, 36);
        assert!(view.contains(shown), "{typed}: {view}");
    }
}

#[test]
fn requests_need_a_deliberate_answer_to_the_exact_content() {
    let server = Server::start(|_| answer("200 OK", "{}"));
    let context = context("dialog.confirm", "code");
    sign_in(&context, &server);
    let mut app = app_with(&context);
    let pending = publish(&context, "Looks\u{202e} good");
    assert!(poll(&mut app));
    let view = screen(&mut app, 100, 30);
    assert!(
        view.contains("POST") && view.contains("/publish") && view.contains("alice"),
        "{view}"
    );
    assert!(view.contains("Looks\u{fffd} good"), "{view}");

    // Typing that was already under way: Enter, clicks and Space do nothing.
    app.service_prompt.as_mut().unwrap().focus = Control::Accept;
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Char(' '));
    let hits = app.service_prompt.as_ref().unwrap().hits.clone();
    let (button, _) = hits.iter().find(|(_, c)| *c == Control::Accept).unwrap();
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: button.x,
        row: button.y,
        modifiers: KeyModifiers::NONE,
    };
    assert!(handle_mouse(&mut app, click));
    assert!(app.service_prompt.is_some());

    // Replayed macro keys never arrive, even once the buttons work.
    armed(&mut app);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    crate::input_keyboard::handle_keyboard_event(&mut app, enter);
    assert!(app.service_prompt.is_some());

    // A key held down since before the dialog opened is not an answer either.
    let held = KeyEvent::new_with_kind(KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Repeat);
    handle_key(&mut app, held);
    assert!(app.service_prompt.is_some());

    // Content that does not fit cannot be approved.
    let small = screen(&mut app, 60, 6);
    assert!(small.contains("larger"), "{small}");
    key(&mut app, KeyCode::Enter);
    assert!(app.service_prompt.is_some() && posts(&server) == 0);

    screen(&mut app, 100, 30);
    assert!(handle_mouse(&mut app, click));
    assert!(app.service_prompt.is_none());
    let deadline = Instant::now() + Duration::from_secs(20);
    while pending.peek(|result| result.is_none()) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(posts(&server), 1);

    // Cancel is the default answer.
    let pending = publish(&context, "Again");
    poll(&mut app);
    armed(&mut app);
    screen(&mut app, 100, 30);
    key(&mut app, KeyCode::Enter);
    assert!(app.service_prompt.is_none());
    assert!(pending.peek(|result| matches!(result, Some(Err(error)) if error == "Cancelled")));
    assert_eq!(posts(&server), 1);
    context.sign_out(0).unwrap();
}

#[test]
fn dialogs_close_with_their_extension_and_late_sign_ins_are_dropped() {
    let server = Server::start(|_| answer("200 OK", "{}"));
    let context = context("dialog.gone", "code");
    let mut app = app_with(&context);
    context.manage("review", true).unwrap();
    poll(&mut app);
    let prompt = open_id(&app).unwrap();
    app.service_prompt.as_mut().unwrap().busy = true;
    let mut token = Secret::default();
    token.push(TOKEN);
    let verified = context.verify(0, &server.address, "alice", &token);
    key(&mut app, KeyCode::Esc);
    finish_sign_in(&mut app, prompt, verified);
    assert_eq!(context.status("review").unwrap().state, State::SignedOut);

    context.manage("review", true).unwrap();
    poll(&mut app);
    let verified = context.verify(0, &server.address, "alice", &token);
    finish_sign_in(&mut app, prompt, verified);
    assert!(
        app.service_prompt.is_some(),
        "another dialog's answer is ignored"
    );
    assert_eq!(context.status("review").unwrap().state, State::SignedOut);
    app.extension_manager.records.clear();
    assert!(poll(&mut app));
    assert!(app.service_prompt.is_none());
}

#[test]
fn changed_code_is_explained_and_can_be_allowed() {
    let server = Server::start(|_| answer("200 OK", "{}"));
    let id = "dialog.update";
    sign_in(&context(id, "old"), &server);
    let updated = context(id, "new");
    let mut app = app_with(&updated);
    updated.manage("review", true).unwrap();
    poll(&mut app);
    armed(&mut app);
    let view = screen(&mut app, 100, 30);
    assert!(view.contains("is not the version you approved"), "{view}");
    key(&mut app, KeyCode::Tab);
    key(&mut app, KeyCode::Enter);
    assert!(app.service_prompt.is_none());
    assert_eq!(updated.status("review").unwrap().state, State::Ready);
    assert_eq!(app.extension_manager.pending_comment_events.len(), 1);
    crate::extension_services::forget_extension(id).unwrap();
}

/// The extension picks the order, so what matters could be pushed out of view.
#[test]
fn nothing_can_be_approved_before_all_of_it_was_visible() {
    let server = Server::start(|_| answer("200 OK", "{}"));
    let context = context("dialog.hidden", "code");
    sign_in(&context, &server);
    let mut app = app_with(&context);
    let pending = publish(
        &context,
        &format!("{}HIDDENVOTE", "harmless text ".repeat(400)),
    );
    assert!(poll(&mut app));
    armed(&mut app);
    let view = screen(&mut app, 100, 30);
    assert!(
        !view.contains("HIDDENVOTE") && view.contains("more lines"),
        "{view}"
    );
    activate(&mut app, Control::Accept);
    app.service_prompt.as_mut().unwrap().focus = Control::Accept;
    key(&mut app, KeyCode::Enter);
    let view = screen(&mut app, 100, 30);
    assert!(view.contains("Read to the end first"), "{view}");
    assert!(app.service_prompt.is_some() && posts(&server) == 0);
    for _ in 0..100 {
        key(&mut app, KeyCode::PageDown);
    }
    let view = screen(&mut app, 100, 30);
    assert!(
        view.contains("HIDDENVOTE") && view.contains("End"),
        "{view}"
    );
    key(&mut app, KeyCode::Enter);
    assert!(app.service_prompt.is_none());
    let deadline = Instant::now() + Duration::from_secs(20);
    while pending.peek(|result| result.is_none()) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(posts(&server), 1);
    context.sign_out(0).unwrap();
}

#[test]
fn signing_out_everywhere_tells_every_extension() {
    let context = context("dialog.everywhere", "code");
    let mut app = app_with(&context);
    tell_all_accounts_changed(&mut app);
    let (id, payload, user_action, _) = app
        .extension_manager
        .pending_comment_events
        .pop_front()
        .unwrap();
    assert!(id == "dialog.everywhere" && !user_action);
    assert!(
        String::from_utf8(payload)
            .unwrap()
            .contains("accountChanged")
    );
}
