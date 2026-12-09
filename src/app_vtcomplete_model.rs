//! The optional model is local to the portable install, even in SSH workspaces.
use crate::{
    app::{App, NotifyLevel},
    app_vtcomplete_inline::Target,
    background::{BackgroundResult, CancellationToken},
    ui_side_notice::{Action, Notice},
    update::{
        manifest::{MAX_MODEL_BYTES, MODEL_FILE},
        source::{self, Source},
    },
    vtcomplete_inline::model::Network,
};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};
use vtcode::file_source::FileLock;

const NOTICE: &str = "vtcomplete-model";
const DOWNLOAD: &[Action] = &[
    Action {
        label: "Download",
        command: "gptcomplete_model_download",
    },
    Action {
        label: "Cancel",
        command: "gptcomplete_model_cancel",
    },
];
const CANCEL: &[Action] = &[Action {
    label: "Cancel Download",
    command: "gptcomplete_model_cancel",
}];

#[derive(Default)]
enum Work {
    #[default]
    Idle,
    Loading,
    Downloading(CancellationToken),
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) network: Option<Arc<Network>>,
    pub(crate) prediction: Option<(Target, bool)>,
    checked: bool,
    work: Work,
    #[cfg(test)]
    test_path: Option<PathBuf>,
    #[cfg(test)]
    test_source: Option<Source>,
}

impl State {
    #[cfg(test)]
    pub(crate) fn set_test_path(&mut self, path: PathBuf) {
        self.test_path = Some(path);
    }

    fn path(&self) -> PathBuf {
        #[cfg(test)]
        if let Some(path) = &self.test_path {
            return path.clone();
        }
        crate::portable::data_dir().join("models").join(MODEL_FILE)
    }

    pub(crate) fn ready(&self) -> bool {
        // Most editor tests exercise the fast pattern predictor by itself.
        #[cfg(test)]
        if self.test_path.is_none() {
            return true;
        }
        self.network.is_some()
    }

    pub(crate) fn missing(&self) -> bool {
        self.checked && !self.ready() && matches!(self.work, Work::Idle)
    }

    pub(crate) fn loading(&self) -> bool {
        matches!(self.work, Work::Loading)
    }

    pub(crate) fn menu_label(&self) -> &'static str {
        if self.network.is_some() {
            "Update VTComplete Model…"
        } else {
            "Download VTComplete Model…"
        }
    }
}

pub(crate) enum ModelResult {
    Loaded(io::Result<Network>),
    Downloaded(Result<(Network, bool), String>),
}

fn read_weights(path: &Path) -> io::Result<Vec<u8>> {
    let (file, metadata) = crate::fs_ops::open_document_source(path, false)?;
    let too_large = || io::Error::new(io::ErrorKind::InvalidData, "The model file is too large");
    if metadata.len() > MAX_MODEL_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize + 1);
    file.take(MAX_MODEL_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MODEL_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

fn decode(bytes: Vec<u8>) -> io::Result<Network> {
    Network::decode(bytes).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "The model is damaged or needs a newer version of VTCode",
        )
    })
}

const CANCELLED: &str = "VTComplete model download cancelled";

fn install_model(
    path: &Path,
    source: &Source,
    cancel: &CancellationToken,
) -> Result<(Network, bool), String> {
    let directory = path.parent().expect("model directory");
    let write_error = |error| format!("Could not save the VTComplete model ({error})");
    fs::create_dir_all(directory).map_err(write_error)?;
    let lock = crate::fs_ops::open_lock_file(&directory.join("model.lock")).map_err(write_error)?;
    let _lock = FileLock::try_acquire(lock).map_err(|error| match error {
        fs::TryLockError::WouldBlock => "Another VTCode window is downloading the model".into(),
        fs::TryLockError::Error(error) => write_error(error),
    })?;

    let check_cancel = || {
        if cancel.is_cancelled() {
            Err(CANCELLED.to_owned())
        } else {
            Ok(())
        }
    };
    check_cancel()?;
    let (release, _) = source.latest()?;
    let model = release
        .vtcomplete_model
        .as_ref()
        .ok_or("The latest VTCode release has no VTComplete model")?;
    check_cancel()?;
    if let Ok(bytes) = read_weights(path)
        && bytes.len() as u64 == model.size
        && source::hash(&mut bytes.as_slice()).is_ok_and(|hash| hash == model.sha256)
    {
        let network = decode(bytes).map_err(|error| error.to_string())?;
        check_cancel()?;
        return Ok((network, false));
    }

    let staging = tempfile::Builder::new()
        .prefix(".download-")
        .tempdir_in(directory)
        .map_err(write_error)?;
    let temporary = staging.path().join(MODEL_FILE);
    source.download_model(&release, &temporary, &mut |_| !cancel.is_cancelled())?;
    check_cancel()?;
    let network = read_weights(&temporary)
        .and_then(decode)
        .map_err(|error| error.to_string())?;
    check_cancel()?;
    fs::rename(temporary, path).map_err(write_error)?;
    Ok((network, true))
}

impl App {
    /// Attempt a local read when GPTComplete is used. Missing weights are only
    /// offered once for ordinary typing. An explicit request can open the offer again.
    pub(crate) fn require_inline_model(&mut self, explicit: bool) -> bool {
        let model = &mut self.vtcomplete_model;
        if model.ready() {
            return true;
        }
        if (!explicit && model.checked) || !matches!(model.work, Work::Idle) {
            return false;
        }
        model.checked = true;
        model.work = Work::Loading;
        let path = model.path();
        let sender = self.background.sender.clone();
        self.background.spawn("load-vtcomplete-model", move || {
            let result = read_weights(&path).and_then(decode);
            let _ = sender.send(BackgroundResult::VtCompleteModel(ModelResult::Loaded(
                result,
            )));
        });
        false
    }

    fn offer_vtcomplete_model(&mut self, error: Option<String>) {
        let installed = self.vtcomplete_model.network.is_some();
        let level = if error.is_some() {
            NotifyLevel::Warning
        } else {
            NotifyLevel::Info
        };
        self.side_notice.show_details(
            NOTICE,
            Notice {
                title: if installed { "Update VTComplete Model" } else { "Download VTComplete Model" },
                message: error.unwrap_or_else(|| {
                    if installed {
                        "Check for and download the latest weights for GPTComplete.".into()
                    } else {
                        "GPTComplete needs the VTComplete model for inline predictions. Download it to this computer?".into()
                    }
                }),
                level,
                actions: DOWNLOAD,
            },
        );
    }

    pub(crate) fn execute_vtcomplete_model_command(&mut self, command: &str) -> bool {
        match command {
            "gptcomplete_model_offer" => match self.vtcomplete_model.work {
                Work::Idle => self.offer_vtcomplete_model(None),
                Work::Loading => self.notify("Checking for the VTComplete model…"),
                Work::Downloading(_) => self.notify("The VTComplete model is already downloading"),
            },
            "gptcomplete_model_download" => self.download_vtcomplete_model(),
            "gptcomplete_model_cancel" => {
                if let Work::Downloading(token) = &self.vtcomplete_model.work {
                    token.cancel();
                }
                self.vtcomplete_model.prediction = None;
                self.side_notice.dismiss(NOTICE);
            }
            _ => return false,
        }
        true
    }

    fn download_vtcomplete_model(&mut self) {
        if !matches!(self.vtcomplete_model.work, Work::Idle) {
            return;
        }
        let path = self.vtcomplete_model.path();
        let sender = self.background.sender.clone();
        #[cfg(test)]
        let source = self.vtcomplete_model.test_source.take();
        let token = self
            .background
            .spawn_cancellable("download-vtcomplete-model", move |cancel| {
                #[cfg(test)]
                let source = source.unwrap_or_else(Source::new);
                #[cfg(not(test))]
                let source = Source::new();
                let result = install_model(&path, &source, &cancel);
                let _ = sender.send(BackgroundResult::VtCompleteModel(ModelResult::Downloaded(
                    result,
                )));
            });
        self.vtcomplete_model.work = Work::Downloading(token);
        self.side_notice.show(
            NOTICE,
            Notice {
                title: "Downloading VTComplete model",
                message: "Getting the weights for GPTComplete…".into(),
                level: NotifyLevel::Info,
                actions: CANCEL,
            },
        );
        self.side_notice.set_indeterminate_progress();
    }

    pub(crate) fn receive_vtcomplete_model(&mut self, result: ModelResult) {
        let network = match result {
            ModelResult::Loaded(result) => {
                if !matches!(self.vtcomplete_model.work, Work::Loading) {
                    return;
                }
                self.vtcomplete_model.work = Work::Idle;
                match result {
                    Ok(network) => network,
                    Err(error) => {
                        self.offer_vtcomplete_model((error.kind() != io::ErrorKind::NotFound).then(|| {
                            format!("Could not load the VTComplete model ({error}). Download it again?")
                        }));
                        return;
                    }
                }
            }
            ModelResult::Downloaded(result) => {
                let Work::Downloading(token) = std::mem::take(&mut self.vtcomplete_model.work)
                else {
                    return;
                };
                self.side_notice.remove(NOTICE);
                match result {
                    Ok((network, changed)) => {
                        self.notify(if changed {
                            if self.completion_preferences.inline_predictions {
                                "VTComplete model installed"
                            } else {
                                "VTComplete model installed. Turn on GPTComplete to use it."
                            }
                        } else {
                            "VTComplete model is already up to date"
                        });
                        network
                    }
                    Err(_) if token.is_cancelled() => {
                        self.notify(CANCELLED);
                        return;
                    }
                    Err(error) => {
                        self.offer_vtcomplete_model(Some(error));
                        return;
                    }
                }
            }
        };
        self.vtcomplete_model.network = Some(Arc::new(network));
        self.stop_inline_work();
        if let Some((target, explicit)) = self.vtcomplete_model.prediction.take()
            && (explicit || self.quick_suggestions)
            && self.inline_target().as_ref() == Some(&target)
        {
            self.submit_inline(target, explicit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::manifest;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread::JoinHandle,
        time::Duration,
    };

    fn release_with_model(weights: &[u8], body: Option<Vec<u8>>) -> (Source, JoinHandle<()>) {
        let (private, public) = manifest::generate_key().unwrap();
        let mut release = manifest::tests::release("1.2.3", "x86_64-pc-windows-msvc");
        release.vtcomplete_model = Some(manifest::ModelAsset {
            size: weights.len() as u64,
            sha256: source::hash(&mut io::Cursor::new(weights)).unwrap(),
        });
        let signed = manifest::sign(&serde_json::to_vec(&release).unwrap(), &[private]).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let source = Source::for_test(
            format!("http://{}", listener.local_addr().unwrap()),
            manifest::parse_keys(&public),
        );
        let server = std::thread::spawn(move || {
            let responses = [
                ("/latest/download/vtcode-update.json".into(), Some(signed)),
                (format!("/download/v1.2.3/{MODEL_FILE}"), body),
            ];
            for (path, body) in responses {
                let Some(body) = body else { break };
                let (mut client, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(&mut client).lines();
                assert_eq!(
                    lines.next().unwrap().unwrap(),
                    format!("GET {path} HTTP/1.1")
                );
                for line in lines {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                write!(
                    client,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                client.write_all(&body).unwrap();
            }
        });
        (source, server)
    }

    fn click_notice(app: &mut App, label: &str) {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui_side_notice::draw(frame, app))
            .unwrap();
        let area = app.side_notice.area.unwrap();
        let row = area.bottom() - 2;
        let buffer = terminal.backend().buffer();
        let text: String = (area.x..area.right())
            .map(|column| buffer[(column, row)].symbol())
            .collect();
        let offset = text.find(label).unwrap();
        assert!(crate::ui_side_notice::handle_mouse(
            app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: area.x + text[..offset].chars().count() as u16,
                row,
                modifiers: KeyModifiers::NONE,
            }
        ));
        crate::ui_panels::captured_mouse(
            app,
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: area.x,
                row,
                modifiers: KeyModifiers::NONE,
            },
        );
    }

    #[test]
    fn model_download_requires_consent_and_the_saved_file_loads_offline() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("models").join(MODEL_FILE);
        let mut app = App::test_new();
        app.settings_persistence_enabled = false;
        app.vtcomplete_model.set_test_path(path.clone());

        app.execute_palette_command("gptcomplete_enable");
        app.wait_for_background(Duration::from_secs(5), |app| app.vtcomplete_model.missing());
        assert!(app.side_notice.visible());
        click_notice(&mut app, "Cancel");
        assert!(!app.side_notice.visible());
        assert!(!app.require_inline_model(false));
        assert!(!app.vtcomplete_model.loading());
        assert!(!path.parent().unwrap().exists());

        let weights = crate::vtcomplete_inline::model::fixture_bytes();
        let (source, server) = release_with_model(&weights, Some(weights.clone()));
        app.vtcomplete_model.test_source = Some(source);
        app.execute_palette_command("gptcomplete_model_offer");
        assert!(!path.exists());
        click_notice(&mut app, "Download");
        app.wait_for_background(Duration::from_secs(15), |app| app.vtcomplete_model.ready());
        server.join().unwrap();
        assert!(app.vtcomplete_model.ready());
        assert!(fs::read(&path).unwrap() == weights);

        let mut reopened = App::test_new();
        reopened.settings_persistence_enabled = false;
        reopened.vtcomplete_model.set_test_path(path);
        reopened.execute_palette_command("gptcomplete_enable");
        reopened.wait_for_background(Duration::from_secs(5), |app| app.vtcomplete_model.ready());
        assert!(reopened.vtcomplete_model.ready());
        assert!(!reopened.side_notice.visible());
    }

    #[test]
    fn model_updates_skip_unchanged_weights_and_replace_only_with_a_valid_model() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(MODEL_FILE);
        let original = crate::vtcomplete_inline::model::fixture_bytes();
        fs::write(&path, &original).unwrap();
        let (source, server) = release_with_model(&original, None);
        let changed = install_model(&path, &source, &CancellationToken::new())
            .map(|(_, changed)| changed)
            .unwrap();
        assert!(!changed);
        server.join().unwrap();

        for contents in [b"bad bytes?".as_slice(), b"other data".as_slice()] {
            let (source, server) = release_with_model(b"other data", Some(contents.to_vec()));
            assert!(install_model(&path, &source, &CancellationToken::new()).is_err());
            server.join().unwrap();
            assert!(fs::read(&path).unwrap() == original);
        }

        let mut updated = original;
        *updated.last_mut().unwrap() ^= 1;
        let (source, server) = release_with_model(&updated, Some(updated.clone()));
        let changed = install_model(&path, &source, &CancellationToken::new())
            .map(|(_, changed)| changed)
            .unwrap();
        server.join().unwrap();
        assert!(changed);
        assert!(fs::read(&path).unwrap() == updated);
    }
}
