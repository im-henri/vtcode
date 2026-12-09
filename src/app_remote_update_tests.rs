use super::*;
use crate::{
    app::{Tab, TabKind},
    app_remote_targets::{Action as TargetAction, Attempt},
    editor::Editor,
    remote_targets::Target,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};

fn hello(version: &str) -> Hello {
    Hello {
        version: 0,
        app_version: version.into(),
        root: "/".into(),
        root_uri: "file:///".into(),
        session: 1,
        git_file_stats: false,
        git_untracked_folders: false,
        git_sources_limit: false,
        default_root: false,
    }
}

fn server(version: &str) -> Server {
    let launch = Launch::new(
        "ssh".into(),
        vec!["devbox".into(), "vtcode --headless".into()],
    );
    Server::new("Development".into(), launch, &hello(version))
}

fn app() -> App {
    let mut app = App::test_new();
    app.tabs = vec![Tab::new_file(Editor::test_with_text("local work"))];
    app
}

fn draw(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(120, 32)).unwrap();
    terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn job(app: &mut App, stage: Stage) {
    app.remote_update = Some(Job {
        server: server("0.0.1"),
        stage,
        after: After::Nothing,
        starting: None,
        script: None,
        progress: Arc::default(),
        facts: Arc::default(),
        grid: crate::terminal::TermGrid::new(80, 24),
        rows: Default::default(),
        parser: vte::Parser::new(),
        pending_output: None,
        input_sent: false,
        input_error: None,
        focus: 0,
        log: "connection log".into(),
    });
    app.open_remote_connection_tab(TAB);
}

#[test]
fn only_an_older_server_gets_an_offer_and_not_now_lasts_for_this_run() {
    assert!(server("0.0.1").is_older());
    assert!(server("").is_older());
    assert!(!server(install::VERSION).is_older());
    assert!(!server("999.0.0").is_older());

    let mut app = app();
    app.offer_remote_update(server("0.0.2"), After::Nothing);
    assert!(app.side_notice.visible());
    let screen = draw(&mut app);
    assert!(screen.contains("Update the server?"), "{screen}");
    assert!(screen.contains("Development has VTCode 0.0.2"), "{screen}");
    assert!(app.execute_remote_update_command("remote_update_dismiss"));
    assert!(app.remote_update_offer.is_none());
    assert!(declined(&server("0.0.2")));
    // Another version is a new question.
    assert!(!declined(&server("0.0.3")));
}

#[test]
fn the_update_tab_asks_before_sending_the_release_from_this_computer() {
    let mut app = app();
    job(
        &mut app,
        Stage::AskSend("The server could not update itself (exit status 1).".into()),
    );
    assert_eq!(
        app.tabs[app.active_tab].kind,
        TabKind::RemoteConnection(TAB)
    );
    let screen = draw(&mut app);
    assert!(screen.contains("SSH: Update Development"), "{screen}");
    assert!(screen.contains("exit status 1"), "{screen}");
    assert!(
        screen.contains("The server may not reach GitHub"),
        "{screen}"
    );
    assert!(screen.contains("Send From This Computer"), "{screen}");
    assert!(screen.contains("Try Again"), "{screen}");
    // Nothing is sent until the user chooses it.
    assert!(matches!(
        app.remote_update.as_ref().unwrap().stage,
        Stage::AskSend(_)
    ));

    // The keyboard reaches every choice; Close ends the update and its tab.
    crate::input_keyboard::handle_keyboard_event(
        &mut app,
        KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
    );
    assert_eq!(app.remote_update.as_ref().unwrap().focus, 3);
    crate::input_keyboard::handle_keyboard_event(
        &mut app,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
    );
    assert!(app.remote_update.is_none());
    assert!(
        !app.tabs
            .iter()
            .any(|tab| tab.kind == TabKind::RemoteConnection(TAB))
    );
}

#[test]
fn progress_and_results_are_shown_in_words() {
    let mut app = app();
    job(&mut app, Stage::Sending);
    let progress = app.remote_update.as_ref().unwrap().progress.clone();
    progress.set(crate::remote::update::Step::Sending, 42);
    let screen = draw(&mut app);
    assert!(
        screen.contains("Sending the release to the server · 42%"),
        "{screen}"
    );
    assert!(screen.contains("Cancel"), "{screen}");

    app.remote_update_done("The server now has VTCode 9.9.9.".into(), After::Nothing);
    let screen = draw(&mut app);
    assert!(
        screen.contains("connection keeps the old version"),
        "{screen}"
    );
}

#[test]
fn closing_the_tab_cancels_the_update() {
    let mut app = app();
    job(&mut app, Stage::Updating);
    let index = app.active_tab;
    app.close_tab(index);
    assert!(app.remote_update.is_none());
}

#[test]
fn a_connection_refused_by_an_older_server_offers_to_update_it() {
    let mut app = app();
    let target = Target {
        name: "Development".into(),
        host: "devbox".into(),
        ..Default::default()
    };
    let mut attempt = Attempt::failed_for_test(
        3,
        target.clone(),
        "VTCode version mismatch: local 2 (protocol 34), headless 1 (protocol 33).",
    );
    attempt.update = app.mismatched_server(target.launch().unwrap(), &hello("0.0.1"));
    app.remote_targets.attempt = Some(attempt);
    app.open_remote_connection_tab(3);
    let screen = draw(&mut app);
    assert!(screen.contains("Update Server"), "{screen}");
    // A newer server cannot be fixed by updating it.
    assert!(
        app.mismatched_server(target.launch().unwrap(), &hello("999.0.0"))
            .is_none()
    );
    // The first choice is the update; it opens the update tab.
    crate::ui_remote_targets::activate(&mut app, TargetAction::UpdateServer);
    let job = app.remote_update.as_ref().unwrap();
    assert_eq!(job.stage, Stage::Updating);
    assert_eq!(job.after, After::RetryTarget);
    assert_eq!(
        app.tabs[app.active_tab].kind,
        TabKind::RemoteConnection(TAB)
    );
    app.close_remote_update();
}
