//! One isolated store per language/workspace. Reuse the compiled extension,
//! shared Rope snapshots and pending LSP request IDs. Only the worker touches
//! guest memory or walks the workspace.
use super::*;
use crate::{
    background::CancellationToken,
    remote::{language::Source, workspace::Workspace},
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::sync::atomic::{AtomicU32, Ordering};
use wasmtime::{Instance, Linker, Memory, Module, Store, StoreLimits, TypedFunc};

#[path = "lsp_wasm_projects.rs"]
pub(crate) mod projects;
use projects::Project;
pub(crate) use projects::{Choice, ScopeInfo};
pub(crate) use projects::{allowed_path, source_path_problem, workspace_spelling};

#[derive(Clone)]
pub(crate) struct Selection {
    choice: Choice,
    // The file browser can inspect a different design without opening an
    // arbitrary source or injecting the active document into its index.
    independent: bool,
}

pub(crate) const MAX_SOURCE: usize = 8 << 20;
pub(crate) const MAX_INDEX: usize = 32 << 20;
const MAX_FILES: usize = 8192;
const MAX_RESPONSE: usize = 2 << 20;

#[derive(Clone)]
pub(crate) struct Provider {
    pub module: Arc<Module>,
    pub extension_id: String,
    pub workspace_files: bool,
    pub source_scope: Option<crate::extension_manifest::SourceScope>,
}

impl PartialEq for Provider {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.module, &other.module)
            && self.extension_id == other.extension_id
            && self.workspace_files == other.workspace_files
            && self.source_scope == other.source_scope
    }
}

pub(crate) struct Exports {
    memory: Memory,
    reserve: TypedFunc<u32, u32>,
    handle: TypedFunc<u32, u64>,
}

impl Exports {
    pub(crate) fn bind<T>(store: &mut Store<T>, instance: &Instance) -> Result<Self> {
        Ok(Self {
            memory: instance
                .get_memory(&mut *store, "memory")
                .context("missing memory")?,
            reserve: instance.get_typed_func(&mut *store, "vtcode_language_reserve")?,
            handle: instance.get_typed_func(store, "vtcode_language_handle")?,
        })
    }
}

struct Guest {
    remote: Option<Workspace>,
    store: Store<StoreLimits>,
    exports: Exports,
    pending_parse_bytes: usize,
}

impl Guest {
    fn new(module: &Module, remote: Option<Workspace>) -> Result<Self> {
        let limits = wasmtime::StoreLimitsBuilder::new()
            .memory_size(256 << 20)
            .instances(1)
            .memories(1)
            .tables(4)
            .table_elements(100_000)
            .build();
        let mut store = Store::new(module.engine(), limits);
        store.limiter(|limits| limits);
        store.set_fuel(10_000_000)?;
        // The extension's UI imports are never available to its language worker.
        let mut linker = Linker::new(module.engine());
        linker.define_unknown_imports_as_traps(module)?;
        let instance = linker.instantiate(&mut store, module)?;
        let exports = Exports::bind(&mut store, &instance)?;
        Ok(Self {
            remote,
            store,
            exports,
            pending_parse_bytes: 0,
        })
    }

    fn call(&mut self, header: &[u8], body: &[u8]) -> Result<Value> {
        ensure!(
            header.len() <= 4 << 20 && body.len() <= MAX_SOURCE,
            "language input exceeds size limit"
        );
        let store = &mut self.store;
        let size = header.len() + body.len();
        // An incremental edit can invalidate a large syntax tree. Permit one
        // bounded reparse in either update or the following lazy request.
        let work = body.len().max(self.pending_parse_bytes);
        store.set_fuel((250_000_000 + 900 * work as u64).min(3_000_000_000))?;
        let ptr = self.exports.reserve.call(&mut *store, size as u32)? as usize;
        let memory = self.exports.memory;
        let dest = memory
            .data_mut(&mut *store)
            .get_mut(ptr..ptr.checked_add(size).context("input overflow")?)
            .context("invalid language input buffer")?;
        dest[..header.len()].copy_from_slice(header);
        dest[header.len()..].copy_from_slice(body);
        let reply = self.exports.handle.call(&mut *store, header.len() as u32)?;
        let len = reply as u32 as usize;
        if len == 0 {
            return Ok(Value::Null);
        }
        ensure!(len <= MAX_RESPONSE, "language response exceeds 2 MiB");
        let ptr = (reply >> 32) as usize;
        let bytes = memory
            .data(store)
            .get(ptr..ptr.checked_add(len).context("output overflow")?)
            .context("invalid language response buffer")?;
        Ok(serde_json::from_slice(bytes)?)
    }

    fn update(
        &mut self,
        uri: &str,
        version: Option<i32>,
        range: Option<[usize; 2]>,
        text: &str,
    ) -> Result<()> {
        let native = self.remote.as_ref().and_then(|r| r.lsp_uri(uri, true));
        let uri = native.as_deref().unwrap_or(uri);
        let header =
            json!({"method":"vtcode/update","params":{"uri":uri,"version":version,"range":range}});
        self.call(&serde_json::to_vec(&header)?, text.as_bytes())?;
        Ok(())
    }
}

#[derive(Default)]
struct Sources {
    /// Only files actually sent to this instance can be navigation targets.
    disk: HashMap<String, usize>,
    bytes: usize,
    // Keep unsaved snapshots even when the user switches designs. Only
    // snapshots belonging to the selected project are sent to the guest.
    open: HashMap<String, (i32, Rope)>,
    project: Option<Project>,
    // Keep an explicit choice when switching between already-open designs.
    selections: HashMap<String, Selection>,
    focus: String,
    truncated: bool,
    skipped: HashSet<String>,
}

impl Sources {
    fn includes(&self, uri: &str) -> bool {
        self.project.as_ref().is_none_or(|p| p.includes(uri))
    }

    fn allowed(&self, uri: &str) -> bool {
        (self.open.contains_key(uri) && self.includes(uri)) || self.disk.contains_key(uri)
    }

    fn filter_targets(&self, method: &str, result: &mut Value) {
        let field = match method {
            "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/references"
            | "textDocument/implementation"
            | "textDocument/typeDefinition" => "uri",
            "textDocument/documentLink" => "target",
            "workspace/symbol" => "location",
            _ => return,
        };
        let permitted = |item: &Value| {
            item.get(field)
                .map(|value| {
                    if field == "location" {
                        &value["uri"]
                    } else {
                        value
                    }
                })
                .or_else(|| item.get("targetUri"))
                .and_then(Value::as_str)
                .is_some_and(|uri| self.allowed(uri))
        };
        if let Some(items) = result.as_array_mut() {
            items.retain(permitted);
        } else if !permitted(result) {
            *result = Value::Null;
        }
    }
}

impl LspManager {
    pub(crate) fn select_wasm_scope(
        &mut self,
        language: &str,
        file: Option<&Path>,
        choice: Choice,
        independent: bool,
    ) -> bool {
        if !self.workspace_root.is_absolute()
            || (self.remote_workspace.is_some()
                && !allowed_path(&self.workspace_root, choice.path()))
            || !self
                .wasm_servers
                .get(language)
                .is_some_and(|p| p.source_scope.is_some())
        {
            return false;
        }
        // A user-selected project can start the provider without a text
        // document. The worker will index exactly that choice on startup.
        let client = self.clients.iter().position(|c| c.language == language);
        let client = client.or_else(|| {
            if file.is_some() || !independent {
                return None;
            }
            let ci = self.configs.iter().position(|c| c.language == language)?;
            self.start_client(ci, None)
        });
        if let Some(client) = client.map(|idx| &mut self.clients[idx])
            && !client.server_dead
            && file.is_none_or(|p| client.is_file_open(p))
            && client
                .outbound_tx
                .send(LspOutbound::WorkspaceScope(
                    file.map(Path::to_owned),
                    Selection {
                        choice,
                        independent,
                    },
                ))
                .is_ok()
        {
            client.semantic_refresh_requested = true;
            self.cancel_inlay_hint_request();
            self.cancel_passive_document_feedback();
            self.wasm_scopes.remove(language);
            return true;
        }
        false
    }

    pub(crate) fn refresh_wasm_sources(
        &mut self,
        changes: &[crate::background::WorkspacePathChange],
        rescan: bool,
    ) -> bool {
        let mut queued = false;
        for client in &mut self.clients {
            let Some(provider) = self
                .wasm_servers
                .get(&client.language)
                .filter(|p| p.workspace_files)
            else {
                continue;
            };
            let active = self.wasm_scopes.get(&client.language);
            let rescan = rescan
                || provider.source_scope.as_ref().is_some_and(|scope| {
                    changes.iter().any(|change| {
                        matches_file_patterns(&scope.file_list_patterns, &change.path)
                            && active.is_some_and(|info| {
                                info.active.path() == change.path
                                    || change.path.parent().is_some_and(|p| {
                                        info.file.as_ref().is_some_and(|file| file.starts_with(p))
                                    })
                            })
                    })
                });
            let mut paths = Vec::new();
            if !rescan {
                for change in changes {
                    if !change.is_dir
                        && matches_file_patterns(&client.file_patterns, &change.path)
                        && active.is_none_or(|info| info.contains(&change.path))
                        && !client.is_file_open(&change.path)
                    {
                        paths.push(change.path.clone());
                        if paths.len() > 512 {
                            break;
                        }
                    }
                }
                if paths.is_empty() {
                    continue;
                }
            }
            let batch = (!rescan && paths.len() <= 512).then_some(paths);
            if client
                .outbound_tx
                .send(LspOutbound::WorkspaceFiles(batch))
                .is_ok()
            {
                client.semantic_refresh_requested = true;
                queued = true;
            }
        }
        queued
    }
}

struct Worker {
    root: PathBuf,
    remote: Option<Workspace>,
    initial_file: Option<PathBuf>,
    provider: Provider,
    patterns: Vec<String>,
    pending: Arc<Mutex<HashMap<i64, PendingRequest>>>,
    wake: crate::background::UiWake,
    tx: mpsc::Sender<LspEvent>,
    stopped: CancellationToken,
}

impl Worker {
    fn close(&self, guest: &mut Guest, uri: &str) -> Result<()> {
        let native = self.remote.as_ref().and_then(|r| r.lsp_uri(uri, true));
        let uri = native.as_deref().unwrap_or(uri);
        let close = json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":uri}}});
        guest.call(&serde_json::to_vec(&close)?, &[])?;
        Ok(())
    }

    fn refresh(&self, guest: &mut Guest, sources: &mut Sources, paths: &[PathBuf]) -> Result<()> {
        if !self.provider.workspace_files {
            return Ok(());
        }
        // Open buffers win. Release the old sizes before calculating the read
        // budget so an edit or deletion is still processed at the index limit.
        let mut pending = Vec::new();
        let mut seen = HashSet::new();
        for path in paths {
            if self.stopped.is_cancelled() {
                return Ok(());
            }
            if !path.starts_with(&self.root)
                || (self.remote.is_some()
                    && !crate::remote::workspace::is_workspace_key(&self.root, path))
                || !seen.insert(path)
            {
                continue;
            }
            let Ok(uri) = Url::from_file_path(path) else {
                continue;
            };
            if !sources.includes(uri.as_str()) || sources.open.contains_key(uri.as_str()) {
                continue;
            }
            let previous = sources.disk.remove(uri.as_str());
            sources.bytes -= previous.unwrap_or_default();
            pending.push((path.as_path(), String::from(uri), previous.is_some()));
        }
        let mut batch = Vec::new().into_iter();
        for (i, &(path, ref uri, previous)) in pending.iter().enumerate() {
            if self.stopped.is_cancelled() {
                return Ok(());
            }
            let budget = MAX_INDEX - sources.bytes;
            let source = if sources.disk.len() == MAX_FILES || budget == 0 {
                sources.truncated = true;
                Source::Skipped
            } else if let Some(remote) = &self.remote {
                if batch.len() == 0 {
                    batch = remote
                        .language_sources(
                            pending[i..].iter().map(|item| item.0),
                            &self.patterns,
                            budget,
                            &self.stopped,
                        )?
                        .into_iter();
                }
                batch.next().context("missing remote language source")?
            } else {
                match projects::read_source(&self.root, path, &self.patterns, budget) {
                    Some(text) => Source::Text(text),
                    None if path.exists() => Source::Skipped,
                    None => Source::Missing,
                }
            };
            if let Source::Text(text) = source {
                ensure!(
                    text.len() <= MAX_SOURCE && text.len() <= budget,
                    "language source exceeds size limit"
                );
                guest.update(uri, None, None, &text)?;
                sources.skipped.remove(uri);
                sources.bytes += text.len();
                sources.disk.insert(uri.clone(), text.len());
                continue;
            }
            if previous {
                self.close(guest, uri)?;
            }
            let listed = matches!(
                sources.project.as_ref().map(|p| &p.choice),
                Some(Choice::List(_))
            );
            if matches!(source, Source::Skipped) || listed {
                if sources.skipped.len() < MAX_FILES {
                    sources.skipped.insert(uri.clone());
                }
            } else {
                sources.skipped.remove(uri);
            }
        }
        Ok(())
    }

    fn report_scope(&self, sources: &Sources, file: Option<&Path>, warning: Option<&'static str>) {
        let (Some(project), Some(config)) = (&sources.project, &self.provider.source_scope) else {
            return;
        };
        let open = sources
            .open
            .keys()
            .filter(|uri| !sources.disk.contains_key(*uri) && sources.includes(uri))
            .count();
        self.emit(LspEvent::WasmScope(Arc::new(ScopeInfo {
            file: file.map(Path::to_owned),
            active: project.choice.clone(),
            options: file
                .map(|p| match &self.remote {
                    Some(remote) => remote
                        .language_choices(p, &config.file_list_patterns, &self.stopped)
                        .unwrap_or_default(),
                    None => projects::choices(&self.root, p, &config.file_list_patterns),
                })
                .unwrap_or_default(),
            count: sources.disk.len() + open,
            skipped: sources.skipped.len() + project.skipped,
            members: project.members.clone(),
            limited: sources.truncated || project.limited,
            relocated: project.relocated,
            warning,
        })));
    }

    fn index(
        &self,
        guest: &mut Guest,
        sources: &mut Sources,
        file: Option<&Path>,
        rescan: bool,
        selected: Option<Selection>,
    ) -> Result<()> {
        if !self.provider.workspace_files || !self.root.is_absolute() {
            return Ok(());
        }
        let uri = file.and_then(|path| Url::from_file_path(path).ok());
        let first = sources.focus.is_empty();
        sources.focus = uri.map(String::from).unwrap_or_default();
        let focus = sources.focus.as_str();
        let mut warning = None;
        let mut project = if let Some(config) = &self.provider.source_scope {
            let current = sources
                .project
                .as_ref()
                .filter(|p| file.is_none() || p.includes(focus));
            let requested = selected.is_some();
            let selected = selected.or_else(|| sources.selections.get(focus).cloned());
            if current.is_some_and(|p| selected.as_ref().is_none_or(|s| s.choice == p.choice))
                && !rescan
            {
                self.report_scope(sources, file, None);
                return Ok(());
            }
            let default = file.and_then(Path::parent).unwrap_or(&self.root);
            let explicit = selected.is_some();
            let independent = file.is_none() || selected.as_ref().is_some_and(|s| s.independent);
            let selection = selected
                .map(|s| s.choice)
                .or_else(|| current.map(|p| p.choice.clone()));
            let project = match selection {
                Some(Choice::List(list))
                    if matches_file_patterns(&config.file_list_patterns, &list) =>
                {
                    let loaded = match &self.remote {
                        Some(remote) => remote.language_project(
                            Choice::List(list.clone()),
                            file,
                            &self.patterns,
                            independent,
                            &self.stopped,
                        )?,
                        None => Project::read(&self.root, file, &list, &self.patterns, independent),
                    };
                    if let Some(project) = loaded {
                        project
                    } else if independent
                        && (requested || file.is_none())
                        && sources.project.is_some()
                    {
                        self.report_scope(
                            sources,
                            file,
                            Some("Invalid or empty file list. Previous sources kept."),
                        );
                        return Ok(());
                    } else if file.is_none() {
                        warning = Some(
                            "No readable sources in this list. Choose another list or folder.",
                        );
                        Project {
                            choice: Choice::List(list),
                            ..Project::folder(default)
                        }
                    } else {
                        warning = Some(
                            "List unavailable or does not include this file. Using its folder.",
                        );
                        Project::folder(default)
                    }
                }
                Some(Choice::Folder(dir))
                    if (independent || file.is_some_and(|p| p.starts_with(&dir)))
                        && projects::allowed_path(&self.root, &dir)
                        && (self.remote.is_some() || dir.is_dir()) =>
                {
                    Project::folder(&dir)
                }
                _ if file.is_none() => return Ok(()),
                _ => Project::folder(default),
            };
            if explicit && warning.is_none() {
                if requested {
                    // A file opened from the new list may already have a saved
                    // folder from an earlier visit. Keep choices for unrelated
                    // designs, but never let a member switch this selection back.
                    sources
                        .selections
                        .retain(|member, _| !project.includes(member));
                }
                if file.is_some() {
                    sources.selections.insert(
                        focus.to_owned(),
                        Selection {
                            choice: project.choice.clone(),
                            independent,
                        },
                    );
                }
            } else if warning.is_some() {
                sources.selections.remove(focus);
            }
            Some(project)
        } else {
            if !first && !rescan {
                return Ok(());
            }
            None
        };
        let (paths, truncated) = if let Some(list) = project
            .as_mut()
            .filter(|p| matches!(p.choice, Choice::List(_)))
        {
            (std::mem::take(&mut list.paths), list.limited)
        } else {
            let folder = project
                .as_ref()
                .map_or(self.root.as_path(), |p| p.choice.path());
            let scan = match &self.remote {
                Some(remote) => remote.language_project(
                    Choice::Folder(folder.to_owned()),
                    None,
                    &self.patterns,
                    true,
                    &self.stopped,
                )?,
                None => projects::scan_folder(&self.root, folder, &self.patterns, &self.stopped),
            };
            if let Some(scan) = scan {
                (scan.paths, scan.limited)
            } else {
                warning =
                    Some("Source folder unavailable. Choose a visible folder in the workspace.");
                if sources.project.is_some() {
                    sources.selections.remove(focus);
                    self.report_scope(sources, file, warning);
                    return Ok(());
                }
                (Vec::new(), false)
            }
        };
        let previous = std::mem::replace(&mut sources.project, project);
        sources.truncated = truncated;
        sources.skipped.clear();
        // Drop out-of-project files before parsing the next design so the
        // guest never needs memory for both designs at once.
        for uri in sources.disk.keys() {
            if !sources.includes(uri) && !sources.open.contains_key(uri) {
                self.close(guest, uri)?;
            }
        }
        sources
            .disk
            .retain(|uri, _| sources.project.as_ref().is_none_or(|p| p.includes(uri)));
        for (uri, (version, text)) in &sources.open {
            let was_included = previous.as_ref().is_none_or(|p| p.includes(uri));
            match (was_included, sources.includes(uri)) {
                (true, false) => self.close(guest, uri)?,
                (false, true) => guest.update(uri, Some(*version), None, &text.to_string())?,
                _ => {}
            }
        }
        let mut stale = std::mem::take(&mut sources.disk);
        sources.bytes = 0;
        self.refresh(guest, sources, &paths)?;
        stale.retain(|uri, _| !sources.allowed(uri));
        for uri in stale.keys() {
            self.close(guest, uri)?;
        }
        self.report_scope(sources, file, warning);
        Ok(())
    }

    fn emit(&self, event: LspEvent) {
        if self.tx.send(event).is_ok() {
            self.wake.notify();
        }
    }

    fn run(&self, rx: outbound::Receiver) -> Result<()> {
        let mut guest = Guest::new(&self.provider.module, self.remote.clone())?;
        let mut sources = Sources::default();
        while let Ok(message) = rx.recv() {
            if self.stopped.is_cancelled() {
                break;
            }
            match message {
                LspOutbound::DidOpen {
                    uri, version, text, ..
                } => {
                    ensure!(text.len_bytes() <= MAX_SOURCE, "document exceeds 8 MiB");
                    if sources.includes(&uri) {
                        guest.update(&uri, Some(version), None, &text.to_string())?;
                    }
                    sources.open.insert(uri, (version, text));
                }
                LspOutbound::DidChange { uri, version, text } => {
                    ensure!(text.len_bytes() <= MAX_SOURCE, "document exceeds 8 MiB");
                    let (_, old) = sources.open.get(&uri).context("change before open")?;
                    if !sources.includes(&uri) {
                        sources.open.insert(uri, (version, text));
                        continue;
                    }
                    let change = transport::incremental_change(old, &text);
                    let (start, end) =
                        crate::lsp_positions::range(old, change.range.context("missing delta")?)
                            .context("invalid delta")?;
                    guest.pending_parse_bytes = guest.pending_parse_bytes.max(text.len_bytes());
                    guest.update(
                        &uri,
                        Some(version),
                        Some([old.char_to_byte(start), old.char_to_byte(end)]),
                        &change.text,
                    )?;
                    sources.open.insert(uri, (version, text));
                }
                LspOutbound::DidClose { uri } => {
                    sources.open.remove(uri.as_str());
                    sources.selections.remove(uri.as_str());
                    if !sources.includes(uri.as_str()) {
                        continue;
                    }
                    sources.bytes -= sources.disk.remove(uri.as_str()).unwrap_or_default();
                    self.close(&mut guest, uri.as_str())?;
                    if let Ok(path) = uri.to_file_path() {
                        self.refresh(&mut guest, &mut sources, &[path])?;
                    }
                }
                LspOutbound::WorkspaceScope(file, selection) => {
                    self.index(
                        &mut guest,
                        &mut sources,
                        file.as_deref(),
                        true,
                        Some(selection),
                    )?;
                }
                LspOutbound::WorkspaceFiles(None) => {
                    let path = Url::parse(&sources.focus)
                        .ok()
                        .and_then(|u| u.to_file_path().ok());
                    self.index(&mut guest, &mut sources, path.as_deref(), true, None)?;
                }
                LspOutbound::WorkspaceFiles(Some(paths)) => {
                    let before = (sources.disk.len(), sources.skipped.len());
                    self.refresh(&mut guest, &mut sources, &paths)?;
                    if before != (sources.disk.len(), sources.skipped.len()) {
                        let file = Url::parse(&sources.focus)
                            .ok()
                            .and_then(|u| u.to_file_path().ok());
                        self.report_scope(&sources, file.as_deref(), None);
                    }
                }
                LspOutbound::SyncKind(_) => {}
                LspOutbound::Json(raw) => {
                    let msg: Value = serde_json::from_str(&raw)?;
                    let Some(method) = msg["method"].as_str() else {
                        continue;
                    };
                    if method == "exit" {
                        break;
                    }
                    if method == "$/cancelRequest" {
                        continue;
                    }
                    let id = msg["id"].as_i64();
                    if id.is_some_and(|id| !self.pending.lock().unwrap().contains_key(&id)) {
                        continue;
                    }
                    // Pending opens are unordered and can span many designs.
                    // Select the design of the actual query, including on tab return.
                    if id.is_some()
                        && self.provider.workspace_files
                        && let Some(uri) = msg["params"]["textDocument"]["uri"].as_str()
                        && uri != sources.focus
                        && sources.open.contains_key(uri)
                        && let Some(path) = Url::parse(uri).ok().and_then(|u| u.to_file_path().ok())
                    {
                        self.index(&mut guest, &mut sources, Some(&path), false, None)?;
                    }
                    // The guest sees native file URIs for includes and copied
                    // paths. Navigation and membership use client view keys.
                    let mut result = if let Some(remote) = &self.remote {
                        let mut request = msg.clone();
                        remote.rewrite_lsp(&mut request, true);
                        let mut result = guest.call(&serde_json::to_vec(&request)?, &[])?;
                        remote.rewrite_lsp(&mut result, false);
                        result
                    } else {
                        guest.call(raw.as_bytes(), &[])?
                    };
                    if id.is_some() {
                        guest.pending_parse_bytes = 0;
                    }
                    sources.filter_targets(method, &mut result);
                    if method == "initialize" {
                        ensure!(
                            result["capabilities"].is_object(),
                            "missing server capabilities"
                        );
                        if let Some(file) = self.initial_file.as_deref() {
                            self.index(&mut guest, &mut sources, Some(file), false, None)?;
                        }
                    }
                    let Some(id) = id else { continue };
                    if matches!(method, "vtcode/sidebar" | "vtcode/inspect") {
                        if self.pending.lock().unwrap().remove(&id).is_some() {
                            self.emit(LspEvent::Sidebar {
                                method: method.into(),
                                id,
                                rows: crate::extension_sidebar::decode(result)
                                    .into_iter()
                                    .map(|mut row| {
                                        row.actions
                                            .retain(|a| a.allowed(|uri| sources.allowed(uri)));
                                        row
                                    })
                                    .filter(|row| {
                                        row.location
                                            .as_ref()
                                            .is_none_or(|loc| sources.allowed(loc.uri.as_str()))
                                    })
                                    .collect(),
                            });
                        }
                    } else {
                        if method == "textDocument/hover"
                            && let Some(rows) = result.get_mut("vtcodeRows")
                            && let Some(items) = rows.as_array_mut()
                        {
                            items.truncate(10);
                            self.emit(LspEvent::HoverRows {
                                id,
                                rows: crate::extension_sidebar::decode(rows.take()),
                            });
                        }
                        let mut reply = json!({"id": id, "jsonrpc": "2.0"});
                        reply["result"] = result;
                        if let Some(event) = LspClient::parse_value(reply, &self.pending) {
                            self.emit(event);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl LspClient {
    pub(super) fn start_wasm(
        config: &LspServerConfig,
        provider: &Provider,
        root: &Path,
        remote: Option<Workspace>,
        initial_file: Option<&Path>,
        wake: crate::background::UiWake,
    ) -> Result<Self, String> {
        static NEXT: AtomicU32 = AtomicU32::new(0x4000_0000);
        let (tx, event_rx) = mpsc::channel();
        let (outbound_tx, rx) = outbound::channel();
        let stopped = CancellationToken::new();
        let pending_requests = Arc::new(Mutex::new(HashMap::new()));
        let worker = Worker {
            root: root.into(),
            remote,
            initial_file: initial_file.map(Path::to_owned),
            provider: provider.clone(),
            patterns: config.file_patterns.clone(),
            stopped: stopped.clone(),
            pending: pending_requests.clone(),
            wake,
            tx,
        };
        std::thread::Builder::new()
            .name(format!("wasm-language-{}", config.language))
            .stack_size(8 << 20)
            .spawn(move || {
                if let Err(error) = worker.run(rx) {
                    worker.emit(LspEvent::WasmError(format!(
                        "{}: {error:#}",
                        worker.provider.extension_id
                    )));
                }
            })
            .map_err(|e| e.to_string())?;
        let mut client = Self {
            language: config.language.clone(),
            file_patterns: config.file_patterns.clone(),
            file_associations: Arc::default(),
            child: crate::remote::lsp::LspProcess::Wasm {
                id: NEXT.fetch_add(1, Ordering::Relaxed),
                stopped,
            },
            outbound_tx,
            event_rx,
            pending_requests,
            open_files: HashSet::new(),
            initialized: false,
            capabilities: None,
            semantic_refresh_requested: false,
            supported_requests: None,
            pending_opens: HashMap::new(),
            settings: Value::Null,
            server_dead: false,
        };
        client.send_initialize(root, None)?;
        Ok(client)
    }
}
