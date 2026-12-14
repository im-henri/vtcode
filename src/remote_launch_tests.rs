use super::*;
use ratatui::{Terminal, backend::TestBackend};

#[test]
fn remote_gui_sidebar_tracks_the_live_display_and_warns_when_reusing_a_workspace() {
    use crate::{app::App, app_remote_targets::Action, gui::Mode};
    let root = tempfile::tempdir().unwrap();
    let mut remote = workspace::Workspace::new(super::super::tests::connection(
        root.path(),
        Arc::default(),
        Arc::default(),
    ));
    let recipe = |gui| {
        Arc::new(Recipe {
            launch: crate::remote_targets::Target {
                host: "dev".into(),
                name: "dev".into(),
                gui,
                ..Default::default()
            }
            .launch()
            .unwrap(),
            cwd: root.path().to_owned(),
            diagnostics: Default::default(),
        })
    };
    remote.recipe = Some(recipe(Mode::Clipboard));
    let mut app = App::new_deferred(remote.view_root.clone());
    app.remote_workspace = Some(remote.clone());
    app.remote_targets.path = Some(root.path().join("remote-targets.json"));
    app.open_remote_sidebar();
    app.explorer_width = 38;
    let sidebar = |app: &mut App| {
        let mut terminal = Terminal::new(TestBackend::new(120, 35)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
    };
    assert!(sidebar(&mut app).contains("GUI stopped"));
    remote.client.set_gui_session(Some("test".into()));
    assert!(sidebar(&mut app).contains("GUI ready · Manual clipboard"));
    assert!(
        app.remote_targets
            .hits
            .iter()
            .any(|(_, action)| *action == Action::NewTerminal)
    );
    let mut requested = remote.clone();
    requested.recipe = Some(recipe(Mode::Off));
    app.workspaces.remote_ready.push_back((requested, true));
    app.poll_workspace_requests();
    assert!(
        app.notification_history
            .iter()
            .any(|n| n.0.contains("manual clipboard shortcuts enabled"))
    );
    let target = remote.recipe.as_ref().unwrap().target().unwrap();
    app.begin_remote_target_form(target.clone(), Some(target));
    crate::ui_remote_targets::activate(&mut app, Action::ToggleGui);
    assert!(sidebar(&mut app).contains("Save, then close and reopen"));
    app.close_remote_target_form();
    remote.client.set_gui_session(None);
    assert!(!sidebar(&mut app).contains("GUI ready"));
    assert!(
        !app.remote_targets
            .hits
            .iter()
            .any(|(_, action)| *action == Action::NewTerminal)
    );
    remote.disconnect();
}

#[test]
fn remote_gui_input_mode_follows_ssh_tty_options() {
    let launch = |args: &[&str]| {
        Launch::parse(args.iter().map(OsString::from))
            .unwrap()
            .unwrap()
    };
    let direct = ["--remote", "test", "--remote-gui"];
    assert!(!launch(&direct).requests_pty());
    for (flags, pty) in [
        ("ssh -tt", true),
        ("ssh -t -T", false),
        ("ssh -T -tt", true),
    ] {
        let args = [&direct[..], &["--ssh-command", flags]].concat();
        assert_eq!(launch(&args).requests_pty(), pty);
    }
}

#[cfg(unix)]
#[test]
fn remote_gui_login_pty_stops_echoing_protocol_bytes() {
    let pair = portable_pty::native_pty_system()
        .openpty(portable_pty::PtySize::default())
        .unwrap();
    let master = &*pair.master;
    let flags = || {
        let mut mode = std::mem::MaybeUninit::uninit();
        // SAFETY: the pair keeps the fd open and tcgetattr succeeds
        // before any field of the result is read.
        unsafe {
            assert_eq!(
                libc::tcgetattr(master.as_raw_fd().unwrap(), mode.as_mut_ptr()),
                0
            );
            mode.assume_init().c_lflag
        }
    };
    let before = flags();
    stop_protocol_echo(master).unwrap();
    assert_eq!(flags(), before & !(libc::ECHO | libc::ECHONL));
    stop_protocol_echo(master).unwrap();
    assert_eq!(flags() & (libc::ECHO | libc::ECHONL), 0);
}

fn palette() -> crate::app_theme::ThemeColors {
    crate::app_theme_loader::builtin_theme("dark")
        .unwrap()
        .to_theme_colors()
}

#[derive(Debug)]
struct NoChild;

impl portable_pty::ChildKiller for NoChild {
    fn kill(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
        Box::new(Self)
    }
}

/// A burst queued before the first poll must drain without requiring a new
/// keystroke to wake the connection screen. Esc is deliberately past the input
/// budget; the watchdog only makes a regression fail instead of hanging CI.
#[test]
fn queued_login_input_does_not_wait_for_another_notification() {
    let wake = UiWake::default();
    let pair = portable_pty::native_pty_system()
        .openpty(portable_pty::PtySize::default())
        .unwrap();
    let (_output, incoming) = mpsc::sync_channel(32);
    let (_ready, endpoint) = mpsc::sync_channel(1);
    let (keys, _outgoing) = mpsc::sync_channel(32);
    let setup = Setup {
        owned: Arc::new(Process {
            killer: Mutex::new(Box::new(NoChild)),
            master: Mutex::new(pair.master),
            trace: super::super::diagnostics::Log::default().begin("test transport".as_ref()),
            termination: Arc::new(AtomicBool::new(false)),
            #[cfg(windows)]
            job: None,
        }),
        incoming,
        endpoint,
        keys,
        wake: wake.clone(),
        recipe: None,
    };
    let (sender, receiver) = mpsc::channel();
    for _ in 0..64 {
        sender.send(Ok(Event::FocusGained)).unwrap();
    }
    sender
        .send(Ok(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        ))))
        .unwrap();
    let (done, finished) = mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        let expired = finished
            .recv_timeout(std::time::Duration::from_secs(3))
            .is_err();
        if expired {
            wake.notify();
        }
        expired
    });
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    let mut events = TerminalEventPump::from_receiver(receiver);
    let result = setup.wait(&mut terminal, &mut events, &palette());
    let _ = done.send(());
    assert!(
        !watchdog.join().unwrap(),
        "Queued input required a new wake"
    );
    assert!(result.unwrap().is_none());
}

fn screen(terminal: &Terminal<TestBackend>) -> String {
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

#[test]
fn connection_screen_explains_waiting_and_preserves_authentication_prompts() {
    let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
    let mut grid = crate::terminal::TermGrid::new(100, 10);
    terminal
        .draw(|frame| draw_setup(frame, &grid, false, &palette(), &mut Default::default()))
        .unwrap();
    let waiting = screen(&terminal);
    assert!(waiting.contains("Waiting for connection output"));
    assert!(waiting.contains("no second terminal is needed"));
    assert!(!waiting.contains("On the allocated node"));

    let mut parser = vte::Parser::new();
    for &byte in b"Enter passphrase for key: " {
        parser.advance(&mut grid, byte);
    }
    terminal
        .draw(|frame| draw_setup(frame, &grid, true, &palette(), &mut Default::default()))
        .unwrap();
    let prompt = screen(&terminal);
    assert!(prompt.contains("Enter passphrase for key:"));
    assert!(!prompt.contains("Waiting for connection output"));
    assert!(prompt.contains("Use this window for SSH authentication"));
}

#[test]
fn connection_screen_fits_small_terminals() {
    for width in [0, 1, 20, 80] {
        for height in [0, 1, 2, 3, 8] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let grid = crate::terminal::TermGrid::new(width.max(2) as usize, 2);
            terminal
                .draw(|frame| draw_setup(frame, &grid, false, &palette(), &mut Default::default()))
                .unwrap();
        }
    }
}

#[test]
fn connection_screen_applies_every_bundled_theme_and_preserves_application_colors() {
    use ratatui::style::Color;
    let mut grid = crate::terminal::TermGrid::new(32, 4);
    let mut parser = vte::Parser::new();
    for &byte in b"P\x1b[31mR\x1b[0;38;2;1;2;3mT\x1b[0;7mI\x1b[0m" {
        parser.advance(&mut grid, byte);
    }
    let mut rows = crate::ui_terminal_rows::RowCache::default();
    let mut terminal = Terminal::new(TestBackend::new(90, 8)).unwrap();
    for theme in crate::app_theme_loader::load_builtin_themes() {
        let colors = theme.to_theme_colors();
        terminal
            .draw(|frame| draw_setup(frame, &grid, true, &colors, &mut rows))
            .unwrap();
        let buffer = terminal.backend().buffer();
        assert_eq!(
            (buffer[(0, 0)].fg, buffer[(0, 0)].bg),
            (colors.ui.fg_title, colors.ui.bg_title),
            "{}",
            theme.name
        );
        assert_eq!(
            (buffer[(0, 1)].fg, buffer[(0, 1)].bg),
            (colors.ui.fg_terminal, colors.ui.bg_terminal),
            "{}",
            theme.name
        );
        assert_eq!(buffer[(1, 1)].fg, colors.ui.ansi[1], "{}", theme.name);
        assert_eq!(buffer[(2, 1)].fg, Color::Rgb(1, 2, 3), "{}", theme.name);
        assert_eq!(
            (buffer[(3, 1)].fg, buffer[(3, 1)].bg),
            (colors.ui.bg_terminal, colors.ui.fg_terminal),
            "{}",
            theme.name
        );
        assert_eq!(
            (buffer[(0, 7)].fg, buffer[(0, 7)].bg),
            (colors.fg_statusbar, colors.bg_statusbar),
            "{}",
            theme.name
        );
        crate::ui_control_visibility_tests::snapshot(
            buffer,
            &format!("coverage ssh {}", theme.config_key),
        );
    }
}

#[test]
fn reconnect_launch_failures_back_off_stop_retry_and_never_restart_after_quit() {
    use crate::app_remote_connection::Phase;
    let root = tempfile::tempdir().unwrap();
    let mut remote = workspace::Workspace::new(super::super::tests::connection(
        root.path(),
        Arc::default(),
        Arc::default(),
    ));
    remote.recipe = Some(Arc::new(Recipe {
        launch: Launch::new(
            root.path()
                .join("nonexistent-vtcode-test-command")
                .into_os_string(),
            Vec::new(),
        ),
        cwd: root.path().to_owned(),
        diagnostics: Default::default(),
    }));
    let mut app = crate::app::App::new_deferred(remote.view_root.clone());
    app.remote_workspace = Some(remote.clone());
    app.source_control_enabled = false;
    app.new_file();
    app.editor_mut().unwrap().insert_char('x');
    remote.client.call(Command::Shutdown).unwrap();
    // The in-process TCP fixture retains its test reader after Shutdown;
    // explicitly deliver the transport failure that a real SSH exit produces.
    remote.client.disconnect();
    app.wait_for_background(std::time::Duration::from_secs(10), |app| {
        app.remote_connection.phase == Phase::Waiting && app.remote_connection.attempt == 1
    });
    assert!(app.side_notice.visible());
    assert!(app.remote_connection.next_wait().unwrap() > std::time::Duration::ZERO);
    assert_eq!(app.editor().unwrap().rope, "x");
    app.stop_remote_reconnect();
    let stopped_attempt = app.remote_connection.attempt;
    for _ in 0..8 {
        app.poll_background_results();
    }
    assert!(app.remote_connection.phase == Phase::Stopped);
    assert_eq!(app.remote_connection.attempt, stopped_attempt);
    assert!(app.remote_connection.next_wait().is_none());
    app.retry_remote_connection();
    app.wait_for_background(std::time::Duration::from_secs(10), |app| {
        app.remote_connection.phase == Phase::Waiting && app.remote_connection.attempt == 2
    });
    app.exit_keep_unsaved_quit = true;
    app.poll_background_results();
    assert!(app.remote_connection.phase == Phase::Stopped);
    assert!(app.remote_connection.next_wait().is_none());
    assert_eq!(app.editor().unwrap().rope, "x");
}

#[test]
fn connection_diagnostics_explain_initial_transport_failure_and_preserve_exit_status() {
    #[cfg(windows)]
    let launch = Launch::new(
        "cmd.exe".into(),
        vec![
            "/d".into(),
            "/c".into(),
            "echo ssh: diagnostic fixture connection refused 1>&2 & exit /b 42".into(),
        ],
    );
    #[cfg(not(windows))]
    let launch = Launch::new(
        "sh".into(),
        vec![
            "-c".into(),
            "printf 'ssh: diagnostic fixture connection refused\\n' >&2; exit 42".into(),
        ],
    );
    let setup = launch
        .start(ratatui::layout::Size::new(100, 24), UiWake::default())
        .unwrap();
    let log = setup.owned.trace.log.clone();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
    let (_sender, receiver) = mpsc::channel();
    let mut events = TerminalEventPump::from_receiver(receiver);
    let error = match setup.wait(&mut terminal, &mut events, &palette()) {
        Err(error) => error.to_string(),
        Ok(_) => panic!("Failed transport started an editor"),
    };
    assert!(
        error.contains("diagnostic fixture connection refused"),
        "{error}"
    );
    assert!(error.contains("Connection diagnostics started"), "{error}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let report = log.report();
        if report.contains("code 42") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Exit status was lost: {report}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn simplified_remote_cli_preserves_quoted_commands_through_the_transport_and_relaunch() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("SSH launch λ🦀 with spaces");
    std::fs::create_dir(&root).unwrap();
    let executable = std::env::current_exe().unwrap();
    let prefix = shell_words::join([
        executable.to_str().unwrap(),
        "--ignored",
        "--exact",
        "remote::launch::tests::ssh_command_prefix_fixture",
        "--nocapture",
        "--",
    ]);
    let full =
        "submitcmd --queue short '/opt/VT Code/vtcode' --headless '/project λ🦀' ; literal $HOME";
    for (options, command) in [
        (&[][..], "vtcode --headless"),
        (&["--remote-command", full][..], full),
        (
            &[
                "--remote-install-dir",
                "/opt/vtcode/bin",
                "--remote-folder",
                "/work/project",
                "--remote-shell",
                "bash -ic",
                "--remote-launch-prefix",
                "submitcmd --queue dev",
            ][..],
            "bash -ic 'submitcmd --queue dev /opt/vtcode/bin/vtcode --headless -- /work/project'",
        ),
    ] {
        let mut args = vec![
            "--remote".into(),
            "test-alias".into(),
            "--ssh-command".into(),
            prefix.clone().into(),
        ];
        args.extend(options.iter().map(OsString::from));
        let setup = Launch::parse(args)
            .unwrap()
            .unwrap()
            .start_in(
                ratatui::layout::Size::new(100, 24),
                UiWake::default(),
                &root,
            )
            .unwrap();
        let workspace = setup.workspace_for_test().unwrap();
        let recipe = workspace.recipe.clone().unwrap();
        let target = recipe.target().unwrap();
        assert!(recipe.matches(&target.launch().unwrap()));
        if options.contains(&"--remote-install-dir") {
            assert_eq!(target.install_dir, "/opt/vtcode/bin");
            assert_eq!(target.folder, "/work/project");
            assert_eq!(target.shell, "bash -ic");
            assert_eq!(target.launch_prefix, "submitcmd --queue dev");
            assert!(target.remote_command.is_empty());
        }
        let (client, owner) = (workspace.client, workspace.connection.unwrap());
        assert!(matches!(client.call(Command::Ping).unwrap(), Reply::Done));
        let delivered: Vec<String> =
            serde_json::from_slice(&std::fs::read(root.join("ssh-argv.json")).unwrap()).unwrap();
        assert_eq!(delivered, ["test-alias", command]);
        client.call(Command::Shutdown).unwrap();
        owner.terminate();
        let (recovered, next_owner) = recipe
            .start(ratatui::layout::Size::new(100, 24), UiWake::default())
            .unwrap()
            .endpoint_for_test()
            .unwrap();
        let delivered_again: Vec<String> =
            serde_json::from_slice(&std::fs::read(root.join("ssh-argv.json")).unwrap()).unwrap();
        assert_eq!(delivered_again, delivered);
        assert!(matches!(
            recovered.call(Command::Ping).unwrap(),
            Reply::Done
        ));
        recovered.call(Command::Shutdown).unwrap();
        next_owner.terminate();
    }
}

#[test]
fn ssh_host_keeps_workspace_sets_and_recovery_after_launch_options_change() {
    use crate::{last_workspaces, remote_targets::Target, session, workspace_sets};
    use workspace_sets::{Location, Scope};

    let temp = tempfile::tempdir().unwrap();
    let client = |name| {
        let path = temp.path().join(name);
        client::Client::attach(
            io::Cursor::new(Vec::new()),
            io::sink(),
            Hello {
                version: VERSION,
                app_version: env!("CARGO_PKG_VERSION").into(),
                root_uri: url::Url::from_directory_path(&path).unwrap().into(),
                root: path.to_string_lossy().into(),
                session: 42,
                git_file_stats: false,
                git_untracked_folders: false,
                git_sources_limit: false,
                default_root: name == "home",
            },
        )
        .unwrap()
    };
    let target = Target {
        name: "Old target name".into(),
        host: "user@cluster".into(),
        launch_prefix: "submitcmd --cpus 2".into(),
        ..Default::default()
    };
    let old = target.launch().unwrap();
    let legacy =
        workspace::Workspace::with_connection_identity(client("project"), &old.legacy_identity());
    let file = legacy.target_key("notes.txt").unwrap();
    let mut draft = session::Session::default();
    draft.tabs.push(session::SavedTab {
        file_path: Some(file.clone()),
        cursor_line: 3,
        cursor_col: 1,
        scroll_offset: 2,
        horizontal_scroll: 0,
        pinned: true,
        preview: false,
        text_color: None,
        unsaved_file: None,
        pending_unsaved_content: Some("unsaved notes".into()),
        undo_history_file: None,
        untitled_word_wrap: None,
        language_override: None,
        undo_entries: None,
        redo_entries: None,
        bookmarks: vec![],
        folded_ranges: vec![],
    });
    session::save_session(&legacy.view_root, &draft).unwrap();
    let legacy_scope = Scope::Remote(legacy.workspace_sets_scope());
    let location = Location::Remote {
        uri: legacy.client.hello().root_uri.clone(),
    };
    let record = temp.path().join("last.json");
    last_workspaces::record(
        &record,
        &[last_workspaces::Entry {
            scope: legacy_scope.clone(),
            roots: vec![location.clone()],
            active: 0,
        }],
    )
    .unwrap();
    let catalog = temp.path().join("sets.json");
    workspace_sets::mutate(
        &catalog,
        workspace_sets::Mutation::Save {
            name: "Research".into(),
            scope: legacy_scope,
            roots: vec![location.clone()],
            active: 0,
            replace: None,
        },
    )
    .unwrap();

    let startup_record = temp.path().join("startup-last.json");
    std::fs::copy(&record, &startup_record).unwrap();
    let targets = temp.path().join("targets.json");
    crate::remote_targets::Store::load(&targets)
        .unwrap()
        .upsert(None, target.clone())
        .unwrap();
    let mut app = crate::app::App::test_new();
    app.workspaces.last.path = record.clone();
    app.workspaces.sets.path = catalog.clone();
    app.remote_targets.path = Some(targets);
    app.reload_remote_targets();
    let edited = Target {
        name: "New target name".into(),
        ssh_command: "my-ssh -J gateway".into(),
        shell: "bash -lc".into(),
        launch_prefix: "submitcmd --cpus 8".into(),
        install_dir: "/opt/new-release".into(),
        ..target.clone()
    };
    app.begin_remote_target_form(edited.clone(), Some(target.clone()));
    app.save_remote_target(false);
    assert!(app.remote_targets.form.is_none());

    let changed = Launch::parse(
        [
            "--remote",
            "user@cluster",
            "--ssh-command",
            "my-ssh -J gateway",
            "--remote-shell",
            "bash -lc",
            "--remote-launch-prefix",
            "submitcmd --cpus 8",
            "--remote-install-dir",
            "/opt/new-release",
        ]
        .map(OsString::from),
    )
    .unwrap()
    .unwrap();
    assert!(old != changed);
    assert!(edited.launch().unwrap() == changed);
    let home = changed.workspace(client("home"));
    let project = changed.workspace(client("project"));
    let upgraded = old.workspace(client("home"));
    let restored = last_workspaces::load_remote(&startup_record, &upgraded).unwrap();
    assert_eq!(restored.roots, [location]);
    assert_eq!(upgraded.view_root, home.view_root);
    assert_eq!(project.view_root, legacy.view_root);
    assert_eq!(home.workspace_sets_scope(), project.workspace_sets_scope());
    assert_eq!(
        last_workspaces::load_remote(&record, &home),
        Some(restored.clone())
    );
    assert!(last_workspaces::load_remote(&record, &project).is_none());
    let sets = workspace_sets::load(&catalog).unwrap();
    assert_eq!(sets.sets.len(), 1);
    assert_eq!(sets.sets[0].scope, restored.scope);
    assert_eq!(sets.sets[0].name, "Research");

    let mut session = session::load_session(&project.view_root).unwrap();
    let tab = &mut session.tabs[0];
    session::hydrate_saved_tab(&project.view_root, tab);
    assert_eq!(tab.file_path.as_deref(), Some(file.as_path()));
    assert_eq!(
        tab.pending_unsaved_content.as_ref().unwrap(),
        "unsaved notes"
    );
    assert_eq!(tab.cursor_line, 3);

    let different = Target {
        host: "user@other".into(),
        ..target
    }
    .launch()
    .unwrap();
    let other_home = different.workspace(client("home"));
    let other_project = different.workspace(client("project"));
    assert!(last_workspaces::load_remote(&record, &other_home).is_none());
    assert_ne!(other_project.view_root, project.view_root);
    assert!(session::load_session(&other_project.view_root).is_none());
}

#[test]
#[ignore = "Internal SSH command argv fixture, launched only by the CLI transport test"]
fn ssh_command_prefix_fixture() {
    let args: Vec<_> = std::env::args().collect();
    let delivered = &args[args.len() - 2..];
    let root = std::env::current_dir().unwrap();
    std::fs::write(
        root.join("ssh-argv.json"),
        serde_json::to_vec(delivered).unwrap(),
    )
    .unwrap();
    super::super::service::run(Some(&root)).unwrap();
}
