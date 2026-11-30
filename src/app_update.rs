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
/// Separate, so that a check for updates does not remove it.
const RESTARTED_NOTICE: &str = "update-restarted";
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
        Phase::Downloading { .. } | Phase::Preparing => ("Updating…", "update_action"),
        Phase::Ready => ("Restart to Update…", "update_restart"),
        _ => ("Check for Updates…", "update_check"),
    }
}

fn notice(status: &Status) -> Option<Notice> {
    let current = install::VERSION;
    let version = status.version();
    Some(match &status.phase {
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
        _ => return None,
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
        let restarted = self.show_restarted();
        let generation = update::generation();
        if self.workspaces.update_generation == generation {
            return restarted;
        }
        self.workspaces.update_generation = generation;
        self.show_update_status(update::take_announcement());
        true
    }

    /// Each folder has its own notice, so wait for the one that stays open.
    fn show_restarted(&mut self) -> bool {
        if !self.workspaces.restarted || self.workspace_opening() || self.workspace_set_switching()
        {
            return false;
        }
        self.workspaces.restarted = false;
        if self.side_notice.visible() {
            return false;
        }
        self.side_notice.show(
            RESTARTED_NOTICE,
            Notice {
                title: "VTCode restarted",
                message: format!("You are now using VTCode {}.", install::VERSION),
                level: NotifyLevel::Info,
                actions: &[],
            },
        );
        true
    }

    fn show_update_status(&mut self, status: Status) {
        if let Some(message) = &status.message {
            self.notify_warn(message.clone());
        }
        if status.phase.busy() {
            self.side_notice.remove(NOTICE);
        }
        if !status.announce {
            return;
        }
        match (&status.phase, notice(&status)) {
            (Phase::UpToDate, _) => {
                self.side_notice.remove(NOTICE);
                self.notify(format!("VTCode {} is up to date", install::VERSION));
            }
            // Don't cover a connection or paste problem. The status bar
            // still shows the update.
            (Phase::Available, Some(_)) if self.side_notice.shows_other(NOTICE) => {}
            (Phase::Failed(_), Some(notice)) => self.side_notice.show_details(NOTICE, notice),
            (_, Some(notice)) => self.side_notice.show(NOTICE, notice),
            (_, None) => {}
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
            self.notify("Updates are turned off. Change Update Mode in Settings to use them.");
            return true;
        }
        let status = update::status();
        match command {
            "update_action" => match status.phase {
                Phase::Ready => self.ask_update_restart(),
                Phase::Downloading { percent } => self.side_notice.show(
                    NOTICE,
                    Notice {
                        title: "Downloading update",
                        message: format!("VTCode {} · {percent}%", status.version()),
                        level: NotifyLevel::Info,
                        actions: DOWNLOADING,
                    },
                ),
                Phase::Checking | Phase::Preparing => {}
                _ if status.release.is_some() => self.download_update(),
                _ => update::check(true),
            },
            "update_check" if status.phase == Phase::Ready => {
                self.show_update_status(Status {
                    announce: true,
                    ..status
                });
            }
            "update_check" if !status.phase.busy() => update::check(true),
            "update_download" if status.phase == Phase::Ready => self.ask_update_restart(),
            "update_download" if status.release.is_some() => self.download_update(),
            // Checking shows the download button, but starts no download.
            "update_download" if !status.phase.busy() => update::check(true),
            "update_cancel" => {
                update::cancel_download();
                self.side_notice.remove(NOTICE);
            }
            "update_restart" if status.phase == Phase::Ready => self.ask_update_restart(),
            "update_restart" => self.notify("There is no downloaded update to restart for"),
            "update_notes" => self.show_release_notes(&status),
            "update_releases" => self.open_external(crate::external_open::Request::Url(
                update::RELEASES_URL.into(),
            )),
            _ => {}
        }
        true
    }

    fn download_update(&mut self) {
        self.side_notice.remove(NOTICE);
        update::download();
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
        self.side_notice.remove(NOTICE);
        self.update_prompt = Some(self.restart_effects(&status));
    }

    fn restart_effects(&self, status: &Status) -> Vec<String> {
        let apps = || self.ordered_workspaces().into_iter().map(|(_, app)| app);
        let mut effects = Vec::new();
        match apps().map(|app| app.terminals.len()).sum() {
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
            effects
                .push("SSH servers need this version too. Run `vtcode --update` on them.".into());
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

    #[test]
    fn an_update_is_announced_but_never_downloads_by_itself() {
        let mut app = App::test_new();
        set(Phase::Available, Some("99.0.0"), true);
        assert!(app.poll_updates());
        assert!(app.side_notice.visible());
        assert_eq!(update::phase(), Phase::Available);
        assert_eq!(status_label(&update::status()).as_deref(), Some("↑ Update"));
        assert_eq!(menu_entry().1, "update_download");
        assert!(!app.poll_updates(), "Nothing changed");
        // The same state again, for example after another quiet check.
        app.side_notice.dismiss(NOTICE);
        set(Phase::Available, Some("99.0.0"), false);
        assert!(app.poll_updates());
        assert!(!app.side_notice.visible());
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
        assert!(app.side_notice.shows_other(NOTICE));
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
        assert!(app.side_notice.visible());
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
