//! Update commands, notices and "Restart to Update" in the workbench.
use crate::{
    app::{App, NotifyLevel},
    install,
    last_workspaces::Entry,
    relaunch::{self, Restart},
    ui_side_notice::{Action, Notice},
    update::{self, Mode, Phase, Status},
    workspace_sets::Scope,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::{ffi::OsString, path::PathBuf, time::Instant};

const NOTICE: &str = "update";
const AVAILABLE: &[Action] = &[
    Action {
        label: "Update",
        command: "update_download",
    },
    Action {
        label: "Release Notes",
        command: "update_notes",
    },
];
const READY: &[Action] = &[
    Action {
        label: "Restart Now",
        command: "update_restart",
    },
    Action {
        label: "Release Notes",
        command: "update_notes",
    },
];
const FAILED: &[Action] = &[
    Action {
        label: "Try Again",
        command: "update_check",
    },
    Action {
        label: "Open Releases Page",
        command: "update_releases",
    },
];
const DOWNLOADING: &[Action] = &[Action {
    label: "Cancel Download",
    command: "update_cancel",
}];

/// A restart that is waiting for every folder to be saved. It belongs to the
/// window, not to one folder: closing the folders switches between them.
pub(crate) struct PendingRestart {
    restart: Restart,
    /// Set once the new version is in place and VTCode may close.
    pub record: Option<PathBuf>,
}

/// The status bar label, if there is something to do or to wait for.
pub(crate) fn status_label(status: &Status) -> Option<String> {
    Some(match &status.phase {
        Phase::Checking => "Checking for updates…".into(),
        Phase::Downloading { percent } => format!("Updating {percent}%"),
        Phase::Cancelling => "Cancelling update…".into(),
        Phase::Preparing => "Checking update…".into(),
        Phase::Ready => "Restart to Update".into(),
        Phase::Available => "↑ Update".into(),
        Phase::Failed(_) if status.release.is_some() => "↑ Update".into(),
        Phase::Idle | Phase::UpToDate | Phase::Failed(_) => return None,
    })
}

/// The Help menu entry for the current state, and its command.
pub(crate) fn menu_entry() -> (&'static str, &'static str) {
    match update::phase() {
        Phase::Available => ("Download Update", "update_download"),
        Phase::Downloading { .. } | Phase::Cancelling | Phase::Preparing => {
            ("Updating…", "update_action")
        }
        Phase::Ready => ("Restart to Update…", "update_restart"),
        _ => ("Check for Updates…", "update_check"),
    }
}

fn notice(status: &Status) -> Option<Notice> {
    let current = install::VERSION;
    let version = status.version();
    let info = |title, message, actions| Notice {
        title,
        message,
        level: NotifyLevel::Info,
        actions,
    };
    Some(match &status.phase {
        Phase::Checking => info(
            "Checking for updates…",
            format!("You have VTCode {current}."),
            &[],
        ),
        Phase::UpToDate => info(
            "No updates available",
            format!("VTCode {current} is up to date."),
            &[],
        ),
        Phase::Downloading { percent } => info(
            "Downloading update",
            format!("VTCode {version} · {percent}%"),
            DOWNLOADING,
        ),
        Phase::Cancelling => info("Cancelling download…", format!("VTCode {version}"), &[]),
        Phase::Preparing => info(
            "Checking update",
            format!("Making sure VTCode {version} works here…"),
            &[],
        ),
        Phase::Available => Notice {
            title: "Update available",
            message: format!("VTCode {version} is out. You have {current}."),
            level: NotifyLevel::Info,
            actions: AVAILABLE,
        },
        Phase::Ready => Notice {
            title: "Update ready",
            message: if version.is_empty() {
                "Another window updated VTCode. Restart to use it.".into()
            } else {
                format!("Restart to use VTCode {version}.")
            },
            level: NotifyLevel::Info,
            actions: READY,
        },
        Phase::Failed(error) => Notice {
            title: "Update failed",
            message: error.clone(),
            level: NotifyLevel::Error,
            actions: FAILED,
        },
        Phase::Idle => return None,
    })
}

/// Reopen the command line of a remote session, or a saved target for a
/// connection made inside VTCode.
fn remote_args(launch: &[OsString], saved_target: Option<&str>) -> Option<Vec<OsString>> {
    let launched_remote = launch.iter().any(|arg| {
        arg.to_str().is_some_and(|arg| {
            let flag = arg.split('=').next().unwrap_or_default();
            flag == "--remote" || flag == "--remote-target"
        })
    });
    match saved_target {
        Some(name) => Some(vec![format!("--remote-target={name}").into()]),
        None if launched_remote => Some(launch.to_vec()),
        None => None,
    }
}

impl App {
    /// Called for each pass of the event loop. Returns whether to redraw.
    pub(crate) fn poll_updates(&mut self) -> bool {
        update::poll(self.update_mode);
        let generation = update::generation();
        if self.workspaces.update_generation == generation {
            return false;
        }
        self.workspaces.update_generation = generation;
        self.show_update_status(update::take_announcement());
        true
    }

    pub(crate) fn show_restarted_notice(&mut self) {
        self.show_update_message(
            "VTCode restarted",
            format!("You are now using VTCode {}.", install::VERSION),
            NotifyLevel::Info,
        );
    }

    fn show_update_message(&mut self, title: &'static str, message: String, level: NotifyLevel) {
        self.workspaces.notice.show_details(
            NOTICE,
            Notice {
                title,
                message,
                level,
                actions: &[],
            },
        );
    }

    fn show_update_status(&mut self, status: Status) {
        if let Some(message) = &status.message {
            self.notify_warn(message.clone());
            self.show_update_message("VTCode update", message.clone(), NotifyLevel::Warning);
            // An update on offer stays in the status bar.
            return;
        }
        let Some(content) = notice(&status) else {
            return;
        };
        let notice = &mut self.workspaces.notice;
        match &status.phase {
            Phase::Failed(_) if status.announce => notice.show_details(NOTICE, content),
            _ if status.announce => notice.show(NOTICE, content),
            // Closing the notice hides progress, but not the result.
            phase if phase.busy() => notice.publish(NOTICE, content),
            _ => return,
        }
        match status.phase {
            Phase::Downloading { percent } => notice.set_progress(percent),
            // Keep the size of the notice.
            Phase::Preparing => notice.set_progress(100),
            _ => {}
        }
    }

    pub(crate) fn execute_update_command(&mut self, command: &str) -> bool {
        if !matches!(
            command,
            "update_action"
                | "update_check"
                | "update_download"
                | "update_cancel"
                | "update_restart"
                | "update_notes"
                | "update_releases"
        ) {
            return false;
        }
        if self.update_mode == Mode::None
            && !matches!(
                command,
                "update_notes" | "update_releases" | "update_cancel"
            )
        {
            self.show_update_message(
                "Updates are turned off",
                "Change Update Mode in Settings to use them.".into(),
                NotifyLevel::Info,
            );
            return true;
        }
        let status = update::status();
        match command {
            // Bring back the progress if its notice was closed.
            "update_action" | "update_check" | "update_download" if status.phase.busy() => {
                self.show_update_status(Status {
                    announce: true,
                    message: None,
                    ..status
                });
            }
            "update_action" => match status.phase {
                Phase::Ready => self.ask_update_restart(),
                _ if status.release.is_some() => update::download(),
                _ => update::check(true),
            },
            "update_check" if status.phase == Phase::Ready => {
                self.show_update_status(Status {
                    announce: true,
                    ..status
                });
            }
            "update_check" => update::check(true),
            "update_download" if status.phase == Phase::Ready => self.ask_update_restart(),
            "update_download" if status.release.is_some() => update::download(),
            // Checking shows the download button, but starts no download.
            "update_download" => update::check(true),
            "update_cancel" => update::cancel_download(),
            "update_restart" if status.phase == Phase::Ready => self.ask_update_restart(),
            "update_restart" => self.show_update_message(
                "No update to install",
                "Download an update before restarting.".into(),
                NotifyLevel::Info,
            ),
            "update_notes" => self.show_release_notes(&status),
            "update_releases" => self.open_external(crate::external_open::Request::Url(
                update::RELEASES_URL.into(),
            )),
            _ => {}
        }
        true
    }

    fn show_release_notes(&mut self, status: &Status) {
        let version = match status.version() {
            "" => install::VERSION,
            version => version,
        };
        let notes = status
            .release
            .as_ref()
            .map(|release| release.notes.as_str())
            .filter(|notes| !notes.trim().is_empty());
        // The notes work offline and without a desktop, but a window on a
        // remote folder cannot open a local file.
        if let Some(notes) = notes
            && self.remote_workspace.is_none()
        {
            let store = update::store::Store::current();
            let name = "Release Notes.md";
            let text = format!("# VTCode {version}\n\n{notes}\n");
            if store
                .create()
                .and_then(|()| store.write_atomic(name, text.as_bytes()))
                .is_ok()
            {
                self.open_file(&store.folder.join(name));
                return;
            }
        }
        self.open_external(crate::external_open::Request::Url(format!(
            "{}/tag/v{version}",
            update::RELEASES_URL
        )));
    }

    /// Say what a restart ends before anything closes.
    fn ask_update_restart(&mut self) {
        let status = update::status();
        self.workspaces.notice.remove(NOTICE);
        self.update_prompt = Some(self.restart_effects(&status));
    }

    fn restart_effects(&self, status: &Status) -> Vec<String> {
        let apps = || self.ordered_workspaces().into_iter().map(|(_, app)| app);
        let mut effects = Vec::new();
        // As when closing a terminal, only count live shells. Every folder
        // has an empty terminal slot, even when no terminal is open.
        let live = apps()
            .flat_map(|app| &app.terminals)
            .filter(|terminal| terminal.terminal_pty.is_some())
            .count();
        match live {
            0 => {}
            1 => effects.push("1 terminal will close, with anything running in it".into()),
            count => effects.push(format!(
                "{count} terminals will close, with anything running in them"
            )),
        }
        if apps().any(|app| app.chat.busy()) {
            effects.push("The agent's current task will stop".into());
        }
        if apps().any(|app| app.remote_workspace.is_some()) {
            effects.push("SSH connections will close and may ask you to sign in again".into());
        }
        if status.changes_remote_protocol() {
            effects.push(
                "SSH servers need this version too. VTCode offers to update them when you connect."
                    .into(),
            );
            let targets: Vec<_> = self
                .remote_targets
                .store
                .iter()
                .flat_map(|store| store.targets.iter())
                .map(|target| target.name.as_str())
                .take(5)
                .collect();
            if !targets.is_empty() {
                effects.push(format!("Saved servers: {}", targets.join(", ")));
            }
        }
        effects
    }

    /// Close every folder as "Keep unsaved & quit" does, then restart.
    pub(crate) fn confirm_update_restart(&mut self) {
        self.update_prompt = None;
        self.workspaces.restart = Some(PendingRestart {
            restart: self.restart_record(),
            record: None,
        });
        self.exit_confirm_active = true;
        let quit = crate::input_dialogs::handle_exit_confirm_key(
            self,
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
        );
        if quit == Some(true) {
            self.exit_confirm_active = false;
            self.begin_update_restart();
        }
    }

    /// Every way to quit leads through the event loop's restart step.
    pub(crate) fn begin_update_restart(&mut self) {
        self.shutdown_anim_active = true;
        self.shutdown_anim_start = Instant::now();
    }

    fn restart_record(&self) -> Restart {
        let launch = update::launch_args();
        if let Some(remote) = &self.remote_workspace {
            let target = remote.recipe.as_ref().and_then(|recipe| {
                let store = self.remote_targets.store.as_ref()?;
                store
                    .targets
                    .iter()
                    .find(|target| target.launch().is_ok_and(|launch| recipe.matches(&launch)))
                    .map(|target| target.name.clone())
            });
            if let Some(args) = remote_args(&launch, target.as_deref()) {
                return Restart {
                    args,
                    ..Default::default()
                };
            }
        }
        // Folders opened later matter more than the original path, which
        // would also move the caret again.
        Restart {
            args: Vec::new(),
            folders: self.restart_folders(&Scope::Local),
            restore_window: true,
        }
    }

    fn restart_folders(&self, scope: &Scope) -> Option<Entry> {
        self.open_folders_entry(scope)
            .filter(|entry| !entry.roots.is_empty())
    }

    /// Put the update in place once everything is saved. On failure the
    /// editor stays open, with nothing lost.
    pub(crate) fn finish_update_restart(&mut self) -> bool {
        let Some(pending) = &mut self.workspaces.restart else {
            return false;
        };
        let store = update::store::Store::current();
        let result = relaunch::prepare(&store.folder, &pending.restart)
            .map_err(|error| format!("Could not prepare the restart: {error}"))
            .and_then(|record| {
                update::apply::install_ready(&store, &update::source::Source::new().keys)
                    .inspect_err(|_| {
                        let _ = std::fs::remove_file(&record); // Error OK: cleaned up later
                    })
                    .map(|_| record)
            });
        match result {
            Ok(record) => {
                pending.record = Some(record);
                true
            }
            Err(error) => {
                self.reset_workspace_exit();
                update::edit_status(|status| {
                    status.phase = Phase::Failed(error);
                    status.announce = true;
                });
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ui_modal, update::manifest::tests::release};

    fn set(phase: Phase, version: Option<&str>, announce: bool) {
        update::edit_status(|status| {
            *status = Status {
                phase,
                release: version.map(|version| release(version, "x86_64-pc-windows-msvc")),
                announce,
                message: None,
            };
        });
    }

    fn draw(app: &mut App) -> String {
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(110, 32)).unwrap();
        terminal
            .draw(|frame| crate::ui_side_notice::draw(frame, app))
            .unwrap();
        let cells = &terminal.backend().buffer().content;
        cells.iter().map(|cell| cell.symbol()).collect()
    }

    #[test]
    fn an_update_is_announced_but_never_downloads_by_itself() {
        let mut app = App::test_new();
        set(Phase::Available, Some("99.0.0"), true);
        assert!(app.poll_updates());
        assert!(app.workspaces.notice.visible());
        assert_eq!(update::phase(), Phase::Available);
        assert_eq!(status_label(&update::status()).as_deref(), Some("↑ Update"));
        assert_eq!(menu_entry().1, "update_download");
        assert!(!app.poll_updates(), "Nothing changed");
        // The same state again, for example after another quiet check.
        app.workspaces.notice.dismiss(NOTICE);
        set(Phase::Available, Some("99.0.0"), false);
        assert!(app.poll_updates());
        assert!(!app.workspaces.notice.visible());
        assert_eq!(update::phase(), Phase::Available);
    }

    #[test]
    fn an_update_notice_does_not_cover_another_problem() {
        let mut app = App::test_new();
        app.side_notice.show(
            "other",
            Notice {
                title: "Other",
                message: String::new(),
                level: NotifyLevel::Error,
                actions: &[],
            },
        );
        set(Phase::Available, Some("99.0.0"), true);
        app.poll_updates();
        let screen = draw(&mut app);
        assert!(screen.contains("Other") && screen.contains("Update available"));
        let other = app.side_notice.area.unwrap();
        assert_eq!(app.workspaces.notice.area.unwrap().bottom(), other.y);
    }

    #[test]
    fn a_check_shows_that_it_runs_and_then_its_result() {
        let mut app = App::test_new();
        set(Phase::Checking, None, true);
        app.poll_updates();
        assert!(draw(&mut app).contains("You have VTCode"));
        set(Phase::UpToDate, None, true);
        app.poll_updates();
        let screen = draw(&mut app);
        assert!(screen.contains("No updates available"));
        assert!(!screen.contains("You have VTCode"));
        // Automatic checks that find nothing stay quiet.
        app.workspaces.notice.dismiss(NOTICE);
        set(Phase::UpToDate, None, false);
        app.poll_updates();
        assert!(!app.workspaces.notice.visible());
    }

    #[test]
    fn progress_stays_closed_until_asked_for_or_finished() {
        let mut app = App::test_new();
        set(Phase::Downloading { percent: 0 }, Some("99.0.0"), true);
        app.poll_updates();
        assert!(draw(&mut app).contains("Cancel Download"));
        set(Phase::Downloading { percent: 50 }, Some("99.0.0"), false);
        app.poll_updates();
        let screen = draw(&mut app);
        assert!(screen.contains("VTCode 99.0.0 · 50%"));
        assert!(screen.contains("━─"));

        app.workspaces.notice.dismiss(NOTICE);
        set(Phase::Downloading { percent: 51 }, Some("99.0.0"), false);
        app.poll_updates();
        assert!(!app.workspaces.notice.visible());
        for command in ["update_action", "update_check", "update_download"] {
            app.workspaces.notice.dismiss(NOTICE);
            app.execute_palette_command(command);
            assert!(draw(&mut app).contains("51%"), "{command}");
        }
        app.execute_palette_command("update_cancel");
        app.poll_updates();
        let screen = draw(&mut app);
        assert!(screen.contains("Cancelling download"));
        assert!(!screen.contains("Cancel Download"));

        set(Phase::Preparing, Some("99.0.0"), false);
        app.workspaces.notice.dismiss(NOTICE);
        app.poll_updates();
        assert!(!app.workspaces.notice.visible());
        set(Phase::Ready, Some("99.0.0"), true);
        app.poll_updates();
        assert!(draw(&mut app).contains("Restart Now"));
    }

    #[test]
    fn only_live_terminals_are_reported_before_a_restart() {
        use crate::terminal::TerminalEmulator;
        let mut app = App::test_new();
        let warned = |app: &App| {
            let effects = app.restart_effects(&Status::default());
            effects
                .into_iter()
                .find(|effect| effect.contains("terminal"))
        };
        assert_eq!(app.terminals.len(), 1, "The empty slot");
        assert_eq!(warned(&app), None);
        // A hidden terminal can still be running something.
        app.terminals[0].terminal_pty = Some(TerminalEmulator::test_with_output(20, 3, ""));
        assert!(!app.show_terminal_sidebar);
        assert!(warned(&app).unwrap().starts_with("1 terminal will close"));
    }

    #[test]
    fn restarting_is_confirmed_and_lists_its_effects() {
        let mut app = App::test_new();
        set(Phase::Available, Some("99.0.0"), false);
        app.execute_palette_command("update_restart");
        assert_eq!(app.update_prompt, None, "Nothing is downloaded yet");

        set(Phase::Ready, Some("99.0.0"), false);
        update::edit_status(|status| {
            status.release.as_mut().unwrap().remote_protocol = crate::remote::VERSION + 1;
        });
        for command in ["update_restart", "update_action", "update_download"] {
            app.execute_palette_command(command);
            assert_eq!(ui_modal::active(&app), Some(ui_modal::Kind::UpdateRestart));
            let effects = app.update_prompt.take().unwrap();
            assert!(effects.iter().any(|effect| effect.contains("SSH servers")));
        }
        assert!(app.workspaces.restart.is_none());
    }

    #[test]
    fn cancelling_the_exit_also_cancels_the_restart() {
        let mut app = App::test_new();
        app.workspaces.restart = Some(PendingRestart {
            restart: Restart::default(),
            record: None,
        });
        app.exit_confirm_active = true;
        app.reset_workspace_exit();
        assert!(app.workspaces.restart.is_none());
        assert!(!app.shutdown_anim_active);
    }

    #[test]
    fn a_failed_installation_keeps_the_editor_open() {
        let mut app = App::test_new();
        set(Phase::Ready, Some("99.0.0"), false);
        app.confirm_update_restart();
        // The event loop saves recovery data next, then starts the exit.
        assert!(app.exit_keep_unsaved_quit);
        assert!(!app.exit_confirm_active);
        app.begin_update_restart();
        // Test builds are not release packages, so they refuse to update.
        assert!(!app.finish_update_restart());
        assert!(!app.shutdown_anim_active);
        assert!(app.workspaces.restart.is_none());
        assert!(matches!(update::phase(), Phase::Failed(_)));
        app.poll_updates();
        assert!(app.workspaces.notice.visible());
        // The update stays within reach.
        assert!(status_label(&update::status()).is_some());
    }

    #[test]
    fn turning_updates_off_blocks_the_commands() {
        let mut app = App::test_new();
        app.update_mode = Mode::None;
        set(Phase::Ready, Some("99.0.0"), false);
        app.execute_palette_command("update_restart");
        assert_eq!(app.update_prompt, None);
    }

    #[test]
    fn remote_restarts_prefer_the_saved_target_of_the_current_connection() {
        let args = |values: &[&str]| -> Vec<OsString> {
            values.iter().map(|value| (*value).into()).collect()
        };
        let host = args(&["--remote", "user@host"]);
        assert_eq!(remote_args(&host, None), Some(host.clone()));
        assert_eq!(
            remote_args(&host, Some("My server")),
            Some(args(&["--remote-target=My server"]))
        );
        assert_eq!(
            remote_args(&args(&["--remote-target=x"]), None),
            Some(args(&["--remote-target=x"]))
        );
        assert_eq!(remote_args(&args(&["folder"]), None), None);
    }
}
