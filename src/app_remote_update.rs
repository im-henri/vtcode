//! Offer to update an SSH server's VTCode, and run the update in a tab.
//!
//! The offer comes when a connected server reports an older version, or when
//! a connection fails because the server speaks an older protocol. The update
//! first runs `vtcode --update` on the server. If that fails, the tab offers
//! to download the release here and send it over SSH. See docs/remote.md.
use crate::{
    app::{App, NotifyLevel},
    install,
    remote::{
        Hello,
        launch::{Launch, Script},
        update::{Facts, Progress, Server},
    },
    ui_side_notice::{Action, Notice},
};
use ratatui::layout::Size;
use std::{
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};

/// The tab of the running update. Connection attempts count up from 1.
pub(crate) const TAB: u64 = u64::MAX;
const NOTICE: &str = "remote-update";
const OFFER: &[Action] = &[
    Action {
        label: "Update Server",
        command: "remote_update_server",
    },
    Action {
        label: "Not Now",
        command: "remote_update_dismiss",
    },
];
const SIZE: Size = Size::new(80, 24);

/// Servers and versions the user said "Not Now" to, while VTCode runs.
static DECLINED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// Connections already offered an update. Folders on one connection share
/// it, so only the first one asks.
static OFFERED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Which command [`App::spawn_remote_script`] starts.
enum Upload {
    /// Run `vtcode --update`, keeping what the server reports.
    No(Arc<Mutex<Option<Facts>>>),
    Yes(Arc<Progress>, Option<Facts>),
}

/// What to do once the server is updated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum After {
    /// The connection works; the next one uses the new version.
    Nothing,
    /// Retry the Remote Explorer connection that failed.
    RetryTarget,
    /// Reconnect this folder's workspace.
    Reconnect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// `vtcode --update` runs on the server.
    Updating,
    /// That failed with this message. Send the release from here?
    AskSend(String),
    /// Downloading here, sending, or installing on the server.
    Sending,
    Done(String),
    Failed(String),
}

pub(crate) struct Job {
    pub server: Server,
    pub stage: Stage,
    after: After,
    starting: Option<mpsc::Receiver<Result<Script, String>>>,
    script: Option<Script>,
    pub progress: Arc<Progress>,
    /// What the server reported during the update attempt.
    facts: Arc<Mutex<Option<Facts>>>,
    pub grid: crate::terminal::TermGrid,
    pub rows: crate::ui_terminal_rows::RowCache,
    parser: vte::Parser,
    pending_output: Option<Vec<u8>>,
    pub input_sent: bool,
    pub input_error: Option<String>,
    pub focus: usize,
    /// The connection log of the last finished command.
    log: String,
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(script) = &self.script {
            script.terminate();
        }
    }
}

impl Job {
    pub(crate) fn running(&self) -> bool {
        matches!(self.stage, Stage::Updating | Stage::Sending)
    }

    /// Accepting keys for an SSH sign-in.
    pub(crate) fn signing_in(&self) -> bool {
        self.running() && self.script.is_some()
    }

    pub(crate) fn send_key(&mut self, key: crossterm::event::KeyEvent) {
        if let Some(script) = &self.script {
            match script.send_key(key, &self.grid) {
                Ok(()) => {
                    self.input_sent = true;
                    self.input_error = None;
                }
                Err(error) => self.input_error = Some(format!("Could not send input: {error}")),
            }
        }
    }

    pub(crate) fn send_paste(&mut self, text: &str) {
        if let Some(script) = &self.script {
            match script.send_paste(text, self.grid.bracketed_paste) {
                Ok(()) => {
                    self.input_sent = true;
                    self.input_error = None;
                }
                Err(error) => self.input_error = Some(format!("Could not send input: {error}")),
            }
        }
    }

    pub(crate) fn resize(&mut self, width: u16, height: u16) {
        let (width, height) = (width.max(2), height.max(2));
        if self.grid.width != width as usize || self.grid.height != height as usize {
            if let Some(script) = &self.script {
                let _ = script.resize(width, height);
            }
            self.grid.resize(width as usize, height as usize);
        }
    }

    pub(crate) fn log(&self) -> String {
        self.script
            .as_ref()
            .map_or_else(|| self.log.clone(), Script::log)
    }

    fn start(&mut self, script: Result<Script, String>) {
        match script {
            Ok(script) => {
                let _ = script.resize(self.grid.width as u16, self.grid.height as u16);
                self.script = Some(script);
            }
            Err(error) => self.finish(Err(error)),
        }
    }

    /// Record a result and stop the SSH session.
    fn finish(&mut self, result: Result<String, String>) {
        if let Some(script) = self.script.take() {
            self.log = script.log();
            script.terminate();
        }
        self.focus = 0;
        self.input_sent = false;
        self.input_error = None;
        self.stage = match (&self.stage, result) {
            (_, Ok(message)) => Stage::Done(message),
            (Stage::Updating, Err(error)) => Stage::AskSend(error),
            (_, Err(error)) => Stage::Failed(error),
        };
    }
}

fn declined(server: &Server) -> bool {
    DECLINED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .any(|(host, version)| *host == server.host() && *version == server.version)
}

fn first_offer(session: u64) -> bool {
    let mut offered = OFFERED.lock().unwrap_or_else(|error| error.into_inner());
    if offered.contains(&session) {
        return false;
    }
    offered.push(session);
    true
}

impl App {
    /// The server of this folder's connection, named as the user saved it.
    fn connected_server(&self, hello: &Hello) -> Option<Server> {
        let recipe = self.remote_workspace.as_ref()?.recipe.as_ref()?;
        Some(self.remote_server(recipe.launch().clone(), hello))
    }

    pub(crate) fn remote_server(&self, launch: Launch, hello: &Hello) -> Server {
        let name = self
            .remote_targets
            .store
            .iter()
            .flat_map(|store| store.targets.iter())
            .find(|target| target.launch().is_ok_and(|candidate| candidate == launch))
            .map(|target| target.name.clone())
            .or_else(|| launch.host())
            .unwrap_or_else(|| "the server".into());
        Server::new(name, launch, hello)
    }

    /// Once per connection: offer an update if the server is older.
    pub(crate) fn check_remote_version(&mut self) {
        let Some(remote) = &self.remote_workspace else {
            return;
        };
        if !remote.client.connected()
            || self.remote_update_checked == Some(remote.client.hello().session)
        {
            return;
        }
        let hello = remote.client.hello().clone();
        self.remote_update_checked = Some(hello.session);
        // An offer from a failed reconnect no longer applies.
        self.remote_update_offer = None;
        if let Some(server) = self.connected_server(&hello)
            && server.is_older()
            && !declined(&server)
            && first_offer(hello.session)
        {
            self.offer_remote_update(server, After::Nothing);
        }
    }

    /// The connection failed because the server speaks another protocol.
    /// Returns the server if updating it could help.
    pub(crate) fn mismatched_server(&self, launch: Launch, hello: &Hello) -> Option<Server> {
        let server = self.remote_server(launch, hello);
        server.is_older().then_some(server)
    }

    fn offer_remote_update(&mut self, server: Server, after: After) {
        let version = if server.version.is_empty() {
            "an older VTCode".to_string()
        } else {
            format!("VTCode {}", server.version)
        };
        self.side_notice.show(
            NOTICE,
            Notice {
                title: "Update the server?",
                message: format!(
                    "{} has {version}. This computer has {}.",
                    server.name,
                    install::VERSION
                ),
                level: NotifyLevel::Info,
                actions: OFFER,
            },
        );
        self.remote_update_offer = Some((server, after));
    }

    /// For a reconnect that stopped on a protocol mismatch.
    pub(crate) fn set_remote_update_offer(&mut self, server: Option<Server>, after: After) {
        self.remote_update_offer = server.map(|server| (server, after));
    }

    pub(crate) fn has_remote_update_offer(&self) -> bool {
        self.remote_update_offer.is_some()
    }

    pub(crate) fn execute_remote_update_command(&mut self, command: &str) -> bool {
        match command {
            "remote_update_server" => {
                self.side_notice.remove(NOTICE);
                match self.remote_update_offer.take() {
                    Some((server, after)) => self.start_remote_update(server, after),
                    None => self.notify("There is no server to update"),
                }
            }
            "remote_update_dismiss" => {
                self.side_notice.remove(NOTICE);
                if let Some((server, _)) = self.remote_update_offer.take() {
                    DECLINED
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push((server.host(), server.version));
                }
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn start_remote_update(&mut self, server: Server, after: After) {
        if self.remote_update.as_ref().is_some_and(Job::running) {
            self.open_remote_connection_tab(TAB);
            self.notify("A server update is already running");
            return;
        }
        let facts = Arc::new(Mutex::new(None));
        let starting = self.spawn_remote_script(server.clone(), Upload::No(facts.clone()));
        self.remote_update = Some(Job {
            server,
            stage: Stage::Updating,
            after,
            starting: Some(starting),
            script: None,
            progress: Arc::default(),
            facts,
            grid: crate::terminal::TermGrid::new(SIZE.width as usize, SIZE.height as usize),
            rows: Default::default(),
            parser: vte::Parser::new(),
            pending_output: None,
            input_sent: false,
            input_error: None,
            focus: 0,
            log: String::new(),
        });
        self.open_remote_connection_tab(TAB);
    }

    /// Start a remote command without blocking: SSH may take a moment to
    /// start, and sending may first download the release.
    fn spawn_remote_script(
        &mut self,
        server: Server,
        upload: Upload,
    ) -> mpsc::Receiver<Result<Script, String>> {
        let wake = self.background.wake_handle();
        let (sender, receiver) = mpsc::channel();
        self.background.spawn("remote-update-start", move || {
            let result = match upload {
                Upload::Yes(progress, facts) => {
                    server.start_upload(SIZE, wake.clone(), progress, facts)
                }
                Upload::No(facts) => server.start_update(SIZE, wake.clone(), facts),
            }
            .map_err(|error| error.to_string());
            if let Err(mpsc::SendError(Ok(script))) = sender.send(result) {
                script.terminate();
            }
            wake.notify();
        });
        receiver
    }

    /// Download the release here and send it, after the user agreed.
    pub(crate) fn send_remote_update(&mut self) {
        let Some((server, facts)) = self
            .remote_update
            .as_ref()
            .filter(|job| matches!(job.stage, Stage::AskSend(_)))
            .map(|job| {
                let facts = job.facts.lock().unwrap_or_else(|error| error.into_inner());
                (job.server.clone(), facts.clone())
            })
        else {
            return;
        };
        let progress = Arc::new(Progress::default());
        let starting = self.spawn_remote_script(server, Upload::Yes(progress.clone(), facts));
        if let Some(job) = &mut self.remote_update {
            job.stage = Stage::Sending;
            job.progress = progress;
            job.starting = Some(starting);
            job.grid = crate::terminal::TermGrid::new(job.grid.width, job.grid.height);
            job.parser = vte::Parser::new();
            job.rows = Default::default();
            job.focus = 0;
        }
    }

    pub(crate) fn retry_remote_update(&mut self) {
        if let Some(job) = self.remote_update.take() {
            let (server, after) = (job.server.clone(), job.after);
            drop(job);
            self.start_remote_update(server, after);
        }
    }

    pub(crate) fn close_remote_update(&mut self) {
        self.remote_update = None;
        self.close_remote_connection_tabs(TAB);
    }

    pub(crate) fn copy_remote_update_log(&mut self) {
        let Some(log) = self.remote_update.as_ref().map(Job::log) else {
            return;
        };
        match crate::clipboard::set_text(log) {
            Ok(()) => self.notify("Server update log copied"),
            Err(error) => self.notify_warn(format!("Could not copy the log: {error}")),
        }
    }

    pub(crate) fn poll_remote_update(&mut self, deadline: Instant) -> bool {
        let Some(job) = &mut self.remote_update else {
            return false;
        };
        let mut changed = false;
        if let Some(receiver) = &job.starting {
            let result = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("SSH did not start".into())),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                job.starting = None;
                job.start(result);
                changed = true;
            }
        }
        // Progress changes without output while downloading or sending.
        changed |= job.stage == Stage::Sending;
        let Some(script) = &job.script else {
            return changed;
        };
        for _ in 0..32 {
            let Some(bytes) = job.pending_output.take().or_else(|| script.take_output()) else {
                break;
            };
            if Instant::now() >= deadline {
                job.pending_output = Some(bytes);
                self.background.wake_handle().notify();
                break;
            }
            for byte in bytes {
                job.parser.advance(&mut job.grid, byte);
            }
            changed = true;
        }
        let Some(result) = script.poll_result() else {
            return changed;
        };
        // Show the last output before the result.
        while let Some(bytes) = script.take_output() {
            for byte in bytes {
                job.parser.advance(&mut job.grid, byte);
            }
        }
        job.finish(result);
        let after = job.after;
        match job.stage.clone() {
            Stage::Done(message) => self.remote_update_done(message, after),
            Stage::AskSend(_) | Stage::Failed(_) => {
                self.notify_warn("The server update did not finish");
            }
            Stage::Updating | Stage::Sending => {}
        }
        true
    }

    fn remote_update_done(&mut self, message: String, after: After) {
        match after {
            After::Nothing => {
                self.notify(format!("{message} Reconnect to use it."));
                if let Some(job) = &mut self.remote_update {
                    job.stage = Stage::Done(format!(
                        "{message} This connection keeps the old version. Reconnect to use the new one."
                    ));
                }
            }
            After::RetryTarget => {
                self.notify(message);
                self.close_remote_update();
                if self
                    .remote_targets
                    .attempt
                    .as_ref()
                    .is_some_and(|attempt| attempt.error.is_some())
                {
                    crate::ui_remote_targets::activate(
                        self,
                        crate::app_remote_targets::Action::Retry,
                    );
                }
            }
            After::Reconnect => {
                self.notify(message);
                self.close_remote_update();
                self.retry_remote_connection();
            }
        }
    }
}

#[cfg(test)]
#[path = "app_remote_update_tests.rs"]
mod tests;
