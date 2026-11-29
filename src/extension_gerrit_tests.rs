//! The shipped Gerrit Wasm in the real workbench, against a loopback Gerrit.
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

use crate::app::App;
use crate::extension_services::{
    Context,
    tests::{Server, answer, sign_in},
};
use crate::ui_service_prompt::tests::dump;

const WASM: &[u8] = include_bytes!("../tests/fixtures/gerrit/gerrit.wasm");
const MANIFEST: &str = include_str!("../tests/fixtures/gerrit/extension.json");
const CODE: &str = "fn a() {\n    open();\n    read();\n    close();\n}\n";

/// Enough of Gerrit's REST API, with drafts that can really be saved.
fn gerrit(commit: &str) -> Server {
    let change = json!({
        "_number": 12, "project": "team/app", "branch": "main", "status": "NEW",
        "subject": "Read the file safely", "owner": {"name": "Ann Example"},
        "current_revision": commit, "unresolved_comment_count": 1,
        "revisions": {(commit): {"_number": 3,
            "commit": {"message": "Read the file safely\n\nCheck each step."},
            "files": {"src/a.rs": {"lines_inserted": 2, "lines_deleted": 1}}}},
        "labels": {"Code-Review": {"all": [{"name": "Bo Example", "value": 1}], "value": 1}},
        "permitted_labels": {"Code-Review": ["-1", " 0", "+1"]}
    });
    let drafts = Mutex::new(Vec::<serde_json::Value>::new());
    let commit = commit.to_owned();
    Server::start(move |request| {
        let mut words = request.split(' ');
        let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let path = target.split('?').next().unwrap_or("");
        let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
        let base = "/a/changes/team%2Fapp~12";
        let mut drafts = drafts.lock().unwrap();
        let reply = match (method, path.strip_prefix(base).unwrap_or(path)) {
            ("GET", "/a/accounts/self") => json!({"name": "Alice"}),
            ("GET", "/a/changes/") => json!([[change], [change]]),
            ("GET", "/detail") => change.clone(),
            ("GET", "/comments") => json!({"src/a.rs": [
                {"id": "c1", "patch_set": 3, "line": 2, "unresolved": true,
                 "message": "Should this be checked?\u{1b}[31m", "author": {"name": "Bo Example"},
                 "updated": "2026-11-29 10:15:02.0"}]}),
            ("GET", "/drafts") => json!({"src/a.rs": *drafts}),
            ("GET", end) if end.ends_with("_comments") || end.ends_with("_drafts") => json!({}),
            ("GET", end) if end.ends_with("/files/src%2Fa.rs/diff") => {
                // Large enough to show whether a key press stays within fuel.
                let many: Vec<_> = (0..2900)
                    .map(|line| format!("    let value_{line} = compute({line});"))
                    .collect();
                json!({"content": [
                    {"ab": ["fn a() {"]}, {"a": ["    start();"], "b": ["    open();"]},
                    {"ab": many}]})
            }
            ("PUT", end) if end.contains("/drafts") => {
                let mut draft: serde_json::Value = serde_json::from_str(body).unwrap();
                draft["id"] = "d1".into();
                draft["patch_set"] = 3.into();
                draft["updated"] = "2026-11-29 11:00:00.0".into();
                *drafts = vec![draft.clone()];
                draft
            }
            ("POST", end) if end == format!("/revisions/{commit}/review") => json!({}),
            _ => return answer("404 Not Found", "Not found"),
        };
        answer("200 OK", &format!(")]}}'\n{reply}"))
    })
}

struct Rig {
    _root: tempfile::TempDir,
    _install: tempfile::TempDir,
    app: App,
    server: Server,
    context: Arc<Context>,
    terminal: Terminal<TestBackend>,
}

impl Rig {
    /// `id` keeps parallel tests from sharing one saved account.
    fn new(id: &str) -> Self {
        let (root, commit) = crate::extension_comments::tests::repository(CODE);
        git2::Repository::open(root.path())
            .unwrap()
            .remote("origin", "ssh://alice:pw@127.0.0.1:29418/team/app")
            .unwrap();
        let install = tempfile::tempdir().unwrap();
        let directory = install.path().join("extensions").join("gerrit");
        std::fs::create_dir_all(&directory).unwrap();
        let manifest = MANIFEST.replace("\"vtcode.gerrit\"", &format!("\"{id}\""));
        std::fs::write(directory.join("extension.json"), manifest).unwrap();
        std::fs::write(directory.join("gerrit.wasm"), WASM).unwrap();

        let mut app = App::new(root.path().to_path_buf());
        app.extension_manager.search_roots = vec![install.path().join("extensions")];
        app.extension_manager.scan_and_sync();
        let record = &mut app.extension_manager.records[0];
        assert!(record.last_error.is_none(), "{:?}", record.last_error);
        let code = {
            use sha2::Digest;
            crate::extension_service_policy::hex(&sha2::Sha256::digest(WASM))
        };
        // Loaded from outside the user's folder, it had no access at all.
        assert!(record.services.as_ref().unwrap().status("gerrit").is_err());
        let context = Context::new(
            &record.manifest,
            &record.manifest_path,
            code,
            &install.path().join("extensions"),
        )
        .unwrap();
        record.services = Some(context.clone());
        record.runtime.as_mut().unwrap().store.data_mut().services = Some(context.clone());
        app.open_file(&root.path().join("src/a.rs"));
        let server = gerrit(&commit);
        Self {
            _root: root,
            _install: install,
            app,
            server,
            context,
            terminal: Terminal::new(TestBackend::new(130, 36)).unwrap(),
        }
    }

    fn turn(&mut self) {
        let app = &mut self.app;
        app.poll_background_results();
        self.terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
        crate::extension_scheduler::dispatch(app);
        crate::extension_comments::poll(app);
        crate::ui_service_prompt::poll(app);
    }

    fn wait(&mut self, what: &str, ready: impl Fn(&App, &str) -> bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.turn();
            let screen = self.screen();
            if ready(&self.app, &screen) {
                dump(&self.terminal, "gerrit");
                return screen;
            }
            assert!(
                Instant::now() < deadline,
                "waiting for {what}: {:?}\nrequests: {:#?}\ncomments: {:?}\n{screen}",
                self.app.notification_history,
                self.requests("")
                    .iter()
                    .filter_map(|request| request.lines().next())
                    .collect::<Vec<_>>(),
                self.app
                    .extension_manager
                    .comment_sets()
                    .collect::<Vec<_>>()
            );
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    fn screen(&self) -> String {
        let buffer = self.terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        buffer
            .content
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
            .collect()
    }

    fn key(&mut self, code: KeyCode) {
        self.press(code, KeyModifiers::NONE);
    }

    fn press(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let (_sender, receiver) = std::sync::mpsc::channel();
        let mut pump = crate::app_event_loop::TerminalEventPump::from_receiver(receiver);
        let key = KeyEvent::new(code, modifiers);
        crate::app_event_loop::handle_keyboard_input(&mut self.app, &mut pump, key);
    }

    fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.key(KeyCode::Char(ch));
        }
    }

    fn command(&mut self, command: &str) {
        self.wait("idle guest", |app, _| {
            !app.extension_manager.has_busy_runtimes()
        });
        let id = self.context.extension_id.clone();
        assert!(
            self.app
                .run_extension_command_with_optional_context(&id, command, None)
        );
    }

    fn requests(&self, start: &str) -> Vec<String> {
        let seen = self.server.seen.lock().unwrap();
        seen.iter()
            .filter(|request| request.starts_with(start))
            .cloned()
            .collect()
    }

    /// Move the view's focus until `label` is highlighted, then choose it.
    fn choose(&mut self, label: &str) {
        self.wait(label, |_, screen| screen.contains(label));
        for _ in 0..40 {
            self.wait("idle input", |app, _| {
                !app.extension_manager.has_busy_runtimes()
                    && app.extension_manager.pending_view_events.is_empty()
            });
            let view = self.app.active_extension_view().unwrap().clone();
            let view = self
                .app
                .extension_manager
                .get_view(&view.extension_id, &view.view_id)
                .unwrap();
            let focused = view.frame.unwrap().lines.iter().any(|line| {
                // Text boxes light up their border, buttons get brackets and
                // rows, which have several parts, change color.
                let lit = line
                    .iter()
                    .any(|span| span.role == "accent" && span.background == "input");
                line.iter().any(|span| {
                    (lit || span.background == "listActive" || span.text.contains("[ "))
                        && span.text.contains(label)
                })
            });
            if focused {
                return self.key(KeyCode::Enter);
            }
            self.key(KeyCode::Tab);
        }
        panic!("could not reach {label}\n{}", self.screen());
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = crate::extension_services::forget_extension(&self.context.extension_id);
    }
}

fn account_changed(rig: &mut Rig) {
    let event = crate::extension_comments::Event::AccountChanged {
        service: "gerrit".into(),
    };
    let snapshot = rig.app.extension_editor_context_snapshot();
    let id = rig.context.extension_id.clone();
    rig.app
        .extension_manager
        .queue_comment_event(&id, &event, snapshot)
        .unwrap();
}

#[test]
fn gerrit_wasm_shows_comments_and_publishes_only_confirmed_reviews() {
    let mut rig = Rig::new("test.gerrit-review");
    rig.command("gerrit.open");
    rig.wait("the sign-in page", |_, screen| {
        screen.contains("never sees your token")
    });
    assert!(
        rig.server.seen.lock().unwrap().is_empty(),
        "nothing before signing in"
    );

    // The extension's button opens the editor's dialog, not its own.
    rig.choose("Sign in…");
    rig.wait("the dialog", |app, screen| {
        app.service_prompt.is_some() && screen.contains("POST   /a/changes/{}/revisions/{}/review")
    });
    let address = rig.server.address.clone();
    rig.type_text(&address);
    rig.key(KeyCode::Tab);
    rig.type_text("alice");
    rig.key(KeyCode::Tab);
    rig.type_text("fake-gerrit-token-1234567");
    let screen = rig.wait("the masked token", |_, screen| screen.contains("••••••"));
    assert!(!screen.contains("fake-gerrit-token"), "{screen}");
    std::thread::sleep(Duration::from_millis(750));
    rig.key(KeyCode::Enter);
    rig.wait("the dashboard", |app, screen| {
        app.service_prompt.is_none() && screen.contains("Read the file safely")
    });

    // This repository's remote is the signed-in server, so its comments are
    // beside the code without asking for them.
    let path = rig.app.explorer.root.join("src/a.rs");
    rig.app.open_file(&path);
    let screen = rig.wait("the inline comment", |_, screen| {
        screen.contains("open(); ◆ Bo Example: Should this be checked?")
    });
    assert!(!screen.contains('\u{1b}'));
    rig.app.editor_mut().unwrap().set_cursor(1, 0);
    rig.app.execute_palette_command("comments_open");
    rig.wait("the thread", |_, screen| {
        screen.contains("Gerrit 12, patch set 3") && screen.contains("[ Reply ]")
    });
    rig.key(KeyCode::Char('r'));
    rig.type_text("Yes, fixed");
    rig.press(KeyCode::Char('s'), KeyModifiers::CONTROL);
    rig.wait("the saved draft", |_, screen| {
        screen.contains("Draft, only you can see it") && screen.contains("Edit draft")
    });
    let saved = rig.requests("PUT ");
    assert_eq!(saved.len(), 1);
    assert!(saved[0].contains("\"in_reply_to\":\"c1\"") && saved[0].contains("Yes, fixed"));
    rig.key(KeyCode::Esc);

    // Publishing stops at the editor's dialog, which shows the exact request.
    rig.command("gerrit.open");
    rig.choose("Read the file safely");
    rig.wait("the change", |_, screen| {
        screen.contains("Check each step.")
    });
    rig.choose("Review…");
    rig.wait("the review", |_, screen| {
        screen.contains("Drafts to publish (1)")
    });
    rig.choose("+1");
    rig.choose("Send review…");
    let confirm = |app: &App, screen: &str| {
        app.service_prompt.is_some()
            && screen.contains("\"Code-Review\": 1")
            && screen.contains("PUBLISH_ALL_REVISIONS")
    };
    rig.wait("the confirmation", confirm);
    rig.key(KeyCode::Enter);
    assert!(rig.app.service_prompt.is_none(), "Enter cancels by default");
    rig.wait("the cancelled review", |_, screen| {
        screen.contains("Nothing was sent")
    });
    assert!(rig.requests("POST ").is_empty());

    rig.choose("Send review…");
    rig.wait("the second confirmation", confirm);
    std::thread::sleep(Duration::from_millis(750));
    rig.key(KeyCode::Tab);
    rig.key(KeyCode::Enter);
    rig.wait("the sent review", |_, screen| {
        screen.contains("Check each step.")
    });
    assert_eq!(rig.requests("POST ").len(), 1);

    // Nothing left this editor except the declared requests, always signed in.
    let seen = rig.server.seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .all(|request| request.contains("uthorization: Basic "))
    );
    let runtime = rig.app.extension_manager.records[0].runtime.as_mut();
    if let Some(runtime) = runtime {
        let memory = runtime
            .instance
            .get_memory(&mut runtime.store, "memory")
            .unwrap();
        let bytes = memory.data(&runtime.store);
        for secret in ["fake-gerrit-token", "YWxpY2U6ZmFrZS1nZXJyaXQ", "alice:pw"] {
            assert!(
                memchr::memmem::find(bytes, secret.as_bytes()).is_none(),
                "{secret} reached guest memory"
            );
        }
    }
}

#[test]
fn gerrit_wasm_stays_within_fuel_and_forgets_everything_on_sign_out() {
    let mut rig = Rig::new("test.gerrit-large");
    let (context, server) = (rig.context.clone(), &rig.server);
    sign_in(&context, server);
    rig.command("gerrit.open");
    account_changed(&mut rig);
    rig.choose("Read the file safely");
    rig.wait("the change", |_, screen| {
        screen.contains("Check each step.")
    });
    rig.choose("a.rs");
    rig.wait("the large diff", |_, screen| {
        screen.contains("let value_5 = compute(5);")
    });
    let mut lowest = u64::MAX;
    for code in [
        KeyCode::Down,
        KeyCode::PageDown,
        KeyCode::End,
        KeyCode::Home,
        KeyCode::Char('n'),
        KeyCode::Char('r'),
        KeyCode::Tab,
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Char('x'),
        KeyCode::Char('y'),
    ] {
        rig.key(code);
        rig.wait("the key", |app, _| {
            !app.extension_manager.has_busy_runtimes()
                && app.extension_manager.pending_view_events.is_empty()
        });
        let runtime = rig.app.extension_manager.records[0]
            .runtime
            .as_ref()
            .unwrap();
        lowest = lowest.min(runtime.store.get_fuel().unwrap());
    }
    let errors: Vec<_> = rig
        .app
        .notification_history
        .iter()
        .filter(|(_, level, _)| *level == crate::app::NotifyLevel::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
    println!("lowest fuel left after a call: {lowest}");
    assert!(lowest > 2_000_000, "close to the fuel limit: {lowest}");

    assert!(rig.app.extension_manager.comment_sets().next().is_some());
    context.sign_out(0).unwrap();
    account_changed(&mut rig);
    rig.wait("the signed-out view", |app, screen| {
        screen.contains("Sign in…")
            && !screen.contains("compute(")
            && app.extension_manager.comment_sets().next().is_none()
    });
}

#[test]
fn gerrit_manifest_grants_nothing_beyond_reviews() {
    let manifest: crate::extension_manifest::ExtensionManifest =
        serde_json::from_str(MANIFEST).unwrap();
    crate::extension_install::validate_local_manifest(&manifest).unwrap();
    let service = &manifest.services[0];
    for rule in &service.requests {
        // Only changes: never accounts, projects, groups or configuration.
        assert!(rule.path.starts_with("/a/changes/"), "{}", rule.path);
        let draft = rule.path.contains("/drafts");
        let reads = rule.method == crate::extension_service_policy::Method::Get;
        assert!(reads || draft || rule.confirm, "{}", rule.path);
        for forbidden in ["submit", "abandon", "delete", "edit", "reviewers", "topic"] {
            assert!(!rule.path.contains(forbidden));
        }
    }
    let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/gerrit");
    assert!(shipped.join("LICENSE").is_file());
}
