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
#[path = "lsp_wasm_queue.rs"]
mod queue;
use queue::IndexQueue;
#[path = "lsp_wasm_demand.rs"]
mod demand;
#[path = "lsp_wasm_related.rs"]
pub(crate) mod related;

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
    pub config_files: Vec<String>,
}

impl PartialEq for Provider {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.module, &other.module)
            && self.extension_id == other.extension_id
            && self.workspace_files == other.workspace_files
            && self.source_scope == other.source_scope
            && self.config_files == other.config_files
    }
}

impl Provider {
    /// Only open files and what they relate to are loaded.
    fn on_demand(&self) -> bool {
        self.workspace_files
            && self
                .source_scope
                .as_ref()
                .is_some_and(|s| s.on_demand || s.hdl)
    }

    fn hdl(&self) -> bool {
        self.source_scope.as_ref().is_some_and(|s| s.hdl)
    }

    /// A watched change that may be one of the settings files.
    fn is_config_change(&self, path: &Path) -> bool {
        self.config_files.iter().any(|c| path.ends_with(c))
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

/// Fuel for an update or an ordinary query, plus 900 per byte it may parse.
const BASE_FUEL: u64 = 250_000_000;
/// Fuel for queries over the whole workspace: references, rename, hierarchies,
/// diagnostics and sidebar views. Guests read what is left with the
/// `vtcode.language_fuel` import and return partial results before it ends.
const HEAVY_FUEL: u64 = 2_500_000_000;
const MAX_FUEL: u64 = 4_000_000_000;
/// A guest that traps on a query is rebuilt from the sources it was sent.
const MAX_RESTARTS: u32 = 3;
/// Diagnostics wait until edits pause for this long.
const DIAGNOSTIC_DELAY: std::time::Duration = std::time::Duration::from_millis(350);

/// Fuel for a request, plus an allowance per byte of the document when the
/// request covers all of it: semantic tokens of a 5 MB file cost more than
/// a hover.
fn document_fuel(method: &str, document_bytes: usize) -> u64 {
    let whole = matches!(
        method,
        "textDocument/semanticTokens/full"
            | "textDocument/semanticTokens/full/delta"
            | "textDocument/documentSymbol"
            | "textDocument/foldingRange"
            | "textDocument/inlayHint"
            | "textDocument/documentLink"
            | "textDocument/diagnostic"
            | "vtcode/sidebar"
    );
    request_fuel(method)
        + if whole {
            900 * document_bytes as u64
        } else {
            0
        }
}

fn request_fuel(method: &str) -> u64 {
    match method {
        "textDocument/references"
        | "textDocument/rename"
        | "textDocument/implementation"
        | "textDocument/diagnostic"
        | "workspace/symbol"
        | "vtcode/sidebar"
        | "vtcode/inspect" => HEAVY_FUEL,
        m if m.starts_with("callHierarchy/") || m.starts_with("typeHierarchy/") => HEAVY_FUEL,
        _ => BASE_FUEL,
    }
}

struct Guest {
    remote: Option<Workspace>,
    store: Store<StoreLimits>,
    exports: Exports,
    pending_parse_bytes: usize,
    /// Fuel used by the last call, for tests and tuning.
    #[cfg_attr(not(test), allow(dead_code))]
    last_fuel: u64,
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
        // The extension's UI imports are never available to its language
        // worker. Only the remaining fuel of the current call is.
        let mut linker = Linker::new(module.engine());
        linker.func_wrap(
            "vtcode",
            "language_fuel",
            |caller: wasmtime::Caller<'_, StoreLimits>| -> i64 {
                caller
                    .get_fuel()
                    .map_or(0, |f| f.min(i64::MAX as u64) as i64)
            },
        )?;
        linker.define_unknown_imports_as_traps(module)?;
        let instance = linker.instantiate(&mut store, module)?;
        let exports = Exports::bind(&mut store, &instance)?;
        Ok(Self {
            remote,
            store,
            exports,
            pending_parse_bytes: 0,
            last_fuel: 0,
        })
    }

    fn call(&mut self, header: &[u8], body: &[u8]) -> Result<Value> {
        self.call_with(header, body, BASE_FUEL)
    }

    fn call_with(&mut self, header: &[u8], body: &[u8], base: u64) -> Result<Value> {
        ensure!(
            header.len() <= 4 << 20 && body.len() <= MAX_SOURCE,
            "language input exceeds size limit"
        );
        let store = &mut self.store;
        let size = header.len() + body.len();
        // An incremental edit can invalidate a large syntax tree. Permit one
        // bounded reparse in either update or the following lazy request.
        let work = body.len().max(self.pending_parse_bytes);
        let fuel = (base + 900 * work as u64).min(MAX_FUEL);
        store.set_fuel(fuel)?;
        let ptr = self.exports.reserve.call(&mut *store, size as u32)? as usize;
        let memory = self.exports.memory;
        let dest = memory
            .data_mut(&mut *store)
            .get_mut(ptr..ptr.checked_add(size).context("input overflow")?)
            .context("invalid language input buffer")?;
        dest[..header.len()].copy_from_slice(header);
        dest[header.len()..].copy_from_slice(body);
        let reply = self.exports.handle.call(&mut *store, header.len() as u32)?;
        self.last_fuel = fuel - store.get_fuel().unwrap_or(0);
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

    /// A project settings file named by the manifest's `configFiles`.
    fn update_config(&mut self, uri: &str, text: &str) -> Result<()> {
        let native = self.remote.as_ref().and_then(|r| r.lsp_uri(uri, true));
        let uri = native.as_deref().unwrap_or(uri);
        let header = json!({"method":"vtcode/update","params":{"uri":uri,"version":null,"range":null,"config":true}});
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
    /// Settings files sent to the guest.
    config: HashSet<String>,
    /// Workspace files still to read, between requests.
    queue: IndexQueue,
    /// File and skip counts in the last scope report.
    reported: (usize, usize),
    /// Folders checked for links during the current indexing pass.
    checks: projects::SourceChecks,
    /// Contents of large files read while input was busy, kept until they
    /// are parsed: a remote workspace would fetch them again.
    waiting: HashMap<PathBuf, String>,
}

impl Sources {
    fn wait(&mut self, path: PathBuf, text: String) {
        let held: usize = self.waiting.values().map(String::len).sum();
        if held + text.len() <= MAX_INDEX {
            self.waiting.insert(path, text);
        }
    }
}

/// A file at least this large is parsed in the background only once input
/// pauses for `INDEX_QUIET`: one parse cannot be interrupted, and a 5 MiB
/// file holds the worker for about 0.2 s.
const BIG_SOURCE: usize = 256 << 10;
/// Longer than `DIAGNOSTIC_DELAY`, so the focused document's diagnostics go
/// before a large background file.
const INDEX_QUIET: std::time::Duration = std::time::Duration::from_millis(500);

/// How long one turn of background indexing may hold the worker while no
/// request waits.
const INDEX_SLICE: std::time::Duration = std::time::Duration::from_millis(12);

/// A workspace file taken from the queue.
struct Item {
    path: PathBuf,
    uri: String,
    /// The guest holds contents from before a rescan.
    held: bool,
    /// Bytes counted for its earlier contents.
    previous: Option<usize>,
    chained: bool,
    /// Contents read earlier and put back.
    waiting: Option<String>,
}

/// How far `read_queued` reads.
#[derive(Clone, Copy)]
enum Until {
    /// The files the focused document includes.
    Urgent,
    Empty,
    /// One turn between requests; `true` also reads large files.
    Slice(bool),
}

/// Requests whose answers span the workspace wait until every file is read:
/// a partial index would miss references, definitions in other files or
/// derived classes, and report missing includes that are only unread.
fn needs_whole_index(method: &str) -> bool {
    matches!(
        method,
        "textDocument/references"
            | "textDocument/rename"
            | "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/typeDefinition"
            | "textDocument/implementation"
            | "textDocument/codeAction"
            | "textDocument/diagnostic"
            | "workspace/symbol"
            | "vtcode/sidebar"
            | "vtcode/inspect"
    ) || method.starts_with("callHierarchy/")
        || method.starts_with("typeHierarchy/")
}

impl Sources {
    fn includes(&self, uri: &str) -> bool {
        self.project.as_ref().is_none_or(|p| p.includes(uri))
    }

    fn allowed(&self, uri: &str) -> bool {
        (self.open.contains_key(uri) && self.includes(uri)) || self.disk.contains_key(uri)
    }
}

/// Keep only locations in files the provider was sent.
fn filter_targets(method: &str, result: &mut Value, allowed: &dyn Fn(&str) -> bool) {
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
            .is_some_and(allowed)
    };
    if let Some(items) = result.as_array_mut() {
        items.retain(permitted);
    } else if !permitted(result) {
        *result = Value::Null;
    }
}

impl LspManager {
    /// Whether a file belongs to an extension for a hardware language.
    pub(crate) fn is_hardware(&self, path: &Path) -> bool {
        self.clients.iter().any(|c| {
            c.handles_file(path)
                && self
                    .wasm_servers
                    .get(&c.language)
                    .is_some_and(Provider::hdl)
        })
    }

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
                    let source = matches_file_patterns(&client.file_patterns, &change.path)
                        && (provider.on_demand()
                            || active.is_none_or(|info| info.contains(&change.path)))
                        && !client.is_file_open(&change.path);
                    if !change.is_dir && (source || provider.is_config_change(&change.path)) {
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

    /// Settings files below the workspace root and the selected source folder.
    fn config_paths(&self, sources: &Sources) -> Vec<PathBuf> {
        let mut bases = vec![self.root.clone()];
        if let Some(project) = &sources.project {
            let dir = match &project.choice {
                Choice::Folder(dir) => Some(dir.as_path()),
                Choice::List(list) => list.parent(),
            };
            if let Some(dir) = dir.filter(|d| *d != self.root && d.starts_with(&self.root)) {
                bases.push(dir.to_owned());
            }
        }
        let mut paths = Vec::new();
        for base in &bases {
            for file in &self.provider.config_files {
                let path = base.join(file);
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
        paths
    }

    /// Send the settings files that exist and withdraw those that went away.
    fn send_config(&self, guest: &mut Guest, sources: &mut Sources) -> Result<()> {
        if self.provider.config_files.is_empty() {
            return Ok(());
        }
        let paths = self.config_paths(sources);
        let names: Vec<String> = paths
            .iter()
            .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .collect();
        let texts: Vec<Option<String>> = match &self.remote {
            Some(remote) => remote
                .language_sources(
                    paths.iter().map(PathBuf::as_path),
                    &names,
                    MAX_SOURCE,
                    &self.stopped,
                )
                .map(|sources| {
                    sources
                        .into_iter()
                        .map(|s| match s {
                            Source::Text(text) => Some(text),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            None => paths
                .iter()
                .map(|p| projects::read_source(&self.root, p, &names, MAX_SOURCE))
                .collect(),
        };
        let mut sent = HashSet::new();
        for (path, text) in paths.iter().zip(texts) {
            let (Some(text), Ok(uri)) = (text, Url::from_file_path(path)) else {
                continue;
            };
            guest.update_config(uri.as_str(), &text)?;
            sent.insert(String::from(uri));
        }
        for uri in sources.config.difference(&sent) {
            self.close(guest, uri)?;
        }
        sources.config = sent;
        Ok(())
    }

    /// Rebuild a guest that trapped, from the sources it had been sent.
    fn restart(&self, guest: &mut Guest, sources: &mut Sources, init: &[u8]) -> Result<()> {
        *guest = Guest::new(&self.provider.module, self.remote.clone())?;
        guest.call(init, &[])?;
        sources.config.clear();
        self.send_config(guest, sources)?;
        for (uri, (version, text)) in &sources.open {
            if sources.includes(uri) {
                guest.update(uri, Some(*version), None, &text.to_string())?;
            }
        }
        let disk: Vec<PathBuf> = sources
            .disk
            .keys()
            .filter_map(|uri| Url::parse(uri).ok()?.to_file_path().ok())
            .collect();
        sources.disk.clear();
        sources.bytes = 0;
        // The new guest holds none of the old contents.
        sources.queue.previous.clear();
        self.enqueue(sources, disk);
        Ok(())
    }

    /// Pull diagnostics for edited documents while the queue is idle and
    /// publish them. Stops early when new input arrives. `early` publishes
    /// only the focused document's, before the rest of the workspace is read,
    /// without those on include lines: their target may be unread.
    fn publish_diagnostics(
        &self,
        guest: &mut Guest,
        sources: &Sources,
        dirty: &mut Vec<String>,
        published: &mut HashSet<String>,
        rx: &outbound::Receiver,
        early: bool,
    ) -> Result<()> {
        if let Some(i) = dirty.iter().position(|uri| *uri == sources.focus) {
            let focus = dirty.remove(i);
            dirty.insert(0, focus);
        }
        while !dirty.is_empty() && rx.is_idle() && !self.stopped.is_cancelled() {
            if early && dirty[0] != sources.focus {
                return Ok(());
            }
            let uri = dirty.remove(0);
            let Some((version, text)) = sources.open.get(&uri) else {
                continue;
            };
            let fuel = document_fuel("textDocument/diagnostic", text.len_bytes());
            if !sources.includes(&uri) {
                continue;
            }
            let mut request =
                json!({"method":"textDocument/diagnostic","params":{"textDocument":{"uri":uri}}});
            if let Some(remote) = &self.remote {
                remote.rewrite_lsp(&mut request, true);
            }
            let result = guest.call_with(&serde_json::to_vec(&request)?, &[], fuel)?;
            guest.pending_parse_bytes = 0;
            let mut items = result["items"].as_array().cloned().unwrap_or_default();
            if early {
                items.retain(|item| {
                    let line = item["range"]["start"]["line"].as_u64().unwrap_or(0) as usize;
                    line >= text.len_lines()
                        || queue::include_paths(&text.line(line).to_string()).is_empty()
                });
            }
            self.publish(&uri, *version, items, published);
        }
        Ok(())
    }

    fn clear_diagnostics(&self, uri: &str, published: &mut HashSet<String>) {
        if published.remove(uri) {
            let note = json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics",
                "params":{"uri":uri,"diagnostics":[]}});
            if let Some(event) = LspClient::parse_value(note, &self.pending) {
                self.emit(event);
            }
        }
    }

    /// Queue workspace files to read between requests.
    fn enqueue(&self, sources: &mut Sources, paths: Vec<PathBuf>) {
        if self.provider.workspace_files {
            // A file queued again may have changed since it was read.
            for path in &paths {
                sources.waiting.remove(path);
            }
            sources.queue.push(paths);
        }
    }

    /// Point the queue at the focused document and what it includes.
    fn focus_queue(&self, sources: &mut Sources, file: Option<&Path>) {
        let Some(path) = file else { return };
        let text = sources
            .open
            .get(sources.focus.as_str())
            .map(|(_, text)| text.to_string());
        sources.queue.set_focus(path, text.as_deref());
    }

    /// Read queued workspace files into the guest, as far as `until` says.
    fn read_queued(&self, guest: &mut Guest, sources: &mut Sources, until: Until) -> Result<()> {
        let started = std::time::Instant::now();
        loop {
            if self.stopped.is_cancelled() {
                return Ok(());
            }
            let big = match until {
                Until::Urgent => false,
                Until::Empty => true,
                Until::Slice(big) => big,
            };
            let more = match until {
                Until::Urgent => sources.queue.has_urgent(),
                Until::Empty => !sources.queue.is_empty(),
                Until::Slice(_) => sources.queue.ready(big) && started.elapsed() < INDEX_SLICE,
            };
            if !more {
                return Ok(());
            }
            // Open buffers win. Release the old sizes before calculating the
            // read budget so an edit or deletion is still processed at the
            // index limit. A remote workspace reads a batch per round trip.
            let batch = if self.remote.is_some() { 64 } else { 1 };
            let mut items = Vec::new();
            while items.len() < batch
                && let Some((path, chained)) = sources.queue.pop(big)
            {
                if !path.starts_with(&self.root)
                    || (self.remote.is_some()
                        && !crate::remote::workspace::is_workspace_key(&self.root, &path))
                {
                    continue;
                }
                let Ok(uri) = Url::from_file_path(&path) else {
                    continue;
                };
                let uri = String::from(uri);
                let held = sources.queue.previous.remove(&uri);
                if !sources.includes(&uri) || sources.open.contains_key(&uri) {
                    if held && !sources.open.contains_key(&uri) {
                        self.close(guest, &uri)?;
                    }
                    continue;
                }
                let previous = sources.disk.remove(&uri);
                sources.bytes -= previous.unwrap_or_default();
                let waiting = sources.waiting.remove(&path);
                items.push(Item {
                    path,
                    uri,
                    held,
                    previous,
                    chained,
                    waiting,
                });
            }
            // A remote reply may stop early to fit one frame: ask again from
            // the first file it left out.
            let mut fetched = Vec::new().into_iter();
            for i in 0..items.len() {
                let budget = MAX_INDEX - sources.bytes;
                let source = if sources.disk.len() == MAX_FILES || budget == 0 {
                    sources.truncated = true;
                    Source::Skipped
                } else if let Some(text) = items[i].waiting.take() {
                    if text.len() <= budget {
                        Source::Text(text)
                    } else {
                        Source::Skipped
                    }
                } else if let Some(remote) = &self.remote {
                    if fetched.len() == 0 {
                        let rest = items[i..].iter().filter(|item| item.waiting.is_none());
                        fetched = remote
                            .language_sources(
                                rest.map(|item| item.path.as_path()),
                                &self.patterns,
                                budget,
                                &self.stopped,
                            )?
                            .into_iter();
                    }
                    fetched.next().context("missing remote language source")?
                } else {
                    let path = &items[i].path;
                    let read = projects::read_source_with(
                        &self.root,
                        path,
                        &self.patterns,
                        budget,
                        &mut sources.checks,
                    );
                    match read {
                        Some(text) => Source::Text(text),
                        None if path.exists() => Source::Skipped,
                        None => Source::Missing,
                    }
                };
                let item = &items[i];
                // A large file nothing waits for goes back until input
                // pauses, as if it had not been taken.
                let source = match source {
                    Source::Text(text) if text.len() >= BIG_SOURCE && !big && !item.chained => {
                        if let Some(len) = item.previous {
                            sources.disk.insert(item.uri.clone(), len);
                            sources.bytes += len;
                        }
                        if item.held {
                            sources.queue.previous.insert(item.uri.clone());
                        }
                        sources.wait(item.path.clone(), text);
                        sources.queue.defer(item.path.clone());
                        continue;
                    }
                    source => source,
                };
                self.apply_source(
                    guest,
                    sources,
                    &item.path,
                    item.uri.clone(),
                    item.held || item.previous.is_some(),
                    item.chained,
                    source,
                )?;
            }
        }
    }

    /// Send one workspace file's contents, or withdraw a file that went away.
    #[allow(clippy::too_many_arguments)]
    fn apply_source(
        &self,
        guest: &mut Guest,
        sources: &mut Sources,
        path: &Path,
        uri: String,
        previous: bool,
        chained: bool,
        source: Source,
    ) -> Result<()> {
        if let Source::Text(text) = source {
            ensure!(
                text.len() <= MAX_SOURCE && text.len() <= MAX_INDEX - sources.bytes,
                "language source exceeds size limit"
            );
            guest.update(&uri, None, None, &text)?;
            sources.queue.read(path, chained, &text);
            sources.skipped.remove(&uri);
            sources.bytes += text.len();
            sources.disk.insert(uri, text.len());
            return Ok(());
        }
        if previous {
            self.close(guest, &uri)?;
        }
        let listed = matches!(
            sources.project.as_ref().map(|p| &p.choice),
            Some(Choice::List(_))
        );
        if matches!(source, Source::Skipped) || listed {
            if sources.skipped.len() < MAX_FILES {
                sources.skipped.insert(uri);
            }
        } else {
            sources.skipped.remove(&uri);
        }
        Ok(())
    }

    /// Every queued file is read: report the final counts, and recolour a
    /// document that was coloured before its workspace was complete.
    fn indexed(&self, sources: &mut Sources) {
        sources.checks.clear();
        let counts = (sources.disk.len(), sources.skipped.len());
        if counts != sources.reported {
            sources.reported = counts;
            let file = Url::parse(&sources.focus)
                .ok()
                .and_then(|u| u.to_file_path().ok());
            self.report_scope(sources, file.as_deref(), None);
        }
        if std::mem::take(&mut sources.queue.served_early) {
            self.emit(LspEvent::ServerRequest {
                request_id: Value::from(-1),
                method: "workspace/semanticTokens/refresh".into(),
                params: Value::Null,
            });
        }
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
        self.focus_queue(sources, file);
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
            let default = match config.default_scope {
                crate::extension_manifest::DefaultScope::Workspace => self.root.as_path(),
                crate::extension_manifest::DefaultScope::Folder => {
                    file.and_then(Path::parent).unwrap_or(&self.root)
                }
            };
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
        let mut stale: HashSet<String> = std::mem::take(&mut sources.disk).into_keys().collect();
        stale.extend(std::mem::take(&mut sources.queue.previous));
        sources.bytes = 0;
        sources.queue.clear();
        sources.waiting.clear();
        sources.checks.clear();
        // Settings first, so the first parse of each source already uses them.
        self.send_config(guest, sources)?;
        // Files listed again keep their old contents until they are read;
        // the rest go now.
        let listed: HashSet<String> = paths
            .iter()
            .filter_map(|p| Url::from_file_path(p).ok().map(String::from))
            .collect();
        for uri in stale {
            if sources.open.contains_key(&uri) && sources.includes(&uri) {
                continue;
            }
            if listed.contains(&uri) && sources.includes(&uri) {
                sources.queue.previous.insert(uri);
            } else {
                self.close(guest, &uri)?;
            }
        }
        self.enqueue(sources, paths);
        self.focus_queue(sources, file);
        sources.reported = (sources.disk.len(), sources.skipped.len());
        self.report_scope(sources, file, warning);
        Ok(())
    }

    /// Pass a request's result on.
    fn respond(&self, method: &str, id: i64, mut result: Value, allowed: &dyn Fn(&str) -> bool) {
        if matches!(method, "vtcode/sidebar" | "vtcode/inspect") {
            if self.pending.lock().unwrap().remove(&id).is_none() {
                return;
            }
            let rows = crate::extension_sidebar::decode(result)
                .into_iter()
                .map(|mut row| {
                    row.actions.retain(|a| a.allowed(allowed));
                    row
                })
                .filter(|row| {
                    row.location
                        .as_ref()
                        .is_none_or(|loc| allowed(loc.uri.as_str()))
                })
                .collect();
            self.emit(LspEvent::Sidebar {
                method: method.into(),
                id,
                rows,
            });
            return;
        }
        if method == "textDocument/hover"
            && let Some(rows) = result.get_mut("vtcodeRows")
            && let Some(items) = rows.as_array_mut()
        {
            items.truncate(12);
            let mut rows = crate::extension_sidebar::decode(rows.take());
            for row in &mut rows {
                row.location = row.location.take().filter(|l| allowed(l.uri.as_str()));
            }
            self.emit(LspEvent::HoverRows { id, rows });
        }
        if let Some(places) = result.as_array()
            && places.iter().any(|p| p.get("vtcodeKind").is_some())
        {
            let field = |place: &Value, name: &str, limit: usize| -> String {
                let text = place[name].as_str().unwrap_or_default();
                text.chars().take(limit).collect()
            };
            let notes = places
                .iter()
                .map(|place| crate::ui_locations::Note {
                    kind: field(place, "vtcodeKind", 32),
                    text: field(place, "vtcodeLine", 1024),
                })
                .collect();
            self.emit(LspEvent::LocationNotes { id, notes });
        }
        // The guest explains why it will not answer, such as an incomplete rename.
        if let Some(error) = result.get("vtcodeError").and_then(Value::as_str) {
            return self.refuse(method, id, error);
        }
        let mut reply = json!({"id": id, "jsonrpc": "2.0"});
        reply["result"] = result;
        if let Some(event) = LspClient::parse_value(reply, &self.pending) {
            self.emit(event);
        }
    }

    /// Answer a request whose guest had to be restarted.
    fn fail(&self, method: &str, id: i64, error: &str) {
        let name = &self.provider.extension_id;
        self.refuse(
            method,
            id,
            &format!("{name} stopped this request and restarted: {error}"),
        );
    }

    fn refuse(&self, method: &str, id: i64, message: &str) {
        if matches!(method, "vtcode/sidebar" | "vtcode/inspect") {
            if self.pending.lock().unwrap().remove(&id).is_some() {
                self.emit(LspEvent::Sidebar {
                    method: method.into(),
                    id,
                    rows: Vec::new(),
                });
            }
            return;
        }
        let reply = json!({"id": id, "jsonrpc": "2.0", "error": {
            "code": -32603,
            "message": message,
        }});
        if let Some(event) = LspClient::parse_value(reply, &self.pending) {
            self.emit(event);
        }
    }

    /// Show a document's diagnostics, or remove those shown before.
    fn publish(
        &self,
        uri: &str,
        version: i32,
        mut items: Vec<Value>,
        published: &mut HashSet<String>,
    ) {
        items.truncate(1000);
        if items.is_empty() && !published.remove(uri) {
            return;
        }
        if !items.is_empty() {
            published.insert(uri.to_owned());
        }
        let note = json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics",
            "params":{"uri":uri,"version":version,"diagnostics":items}});
        if let Some(event) = LspClient::parse_value(note, &self.pending) {
            self.emit(event);
        }
    }

    fn emit(&self, event: LspEvent) {
        if self.tx.send(event).is_ok() {
            self.wake.notify();
        }
    }

    fn run(&self, rx: outbound::Receiver) -> Result<()> {
        if self.provider.on_demand() && self.root.is_absolute() {
            return demand::Demand::new(self, &rx)?.run(rx);
        }
        let mut guest = Guest::new(&self.provider.module, self.remote.clone())?;
        let mut sources = Sources::default();
        // The initialize request as the guest saw it, replayed on a restart.
        let mut init: Option<Vec<u8>> = None;
        let mut restarts = 0;
        // Pull diagnostics: documents to check once input pauses.
        let mut diagnostics = false;
        let mut dirty: Vec<String> = Vec::new();
        let mut published: HashSet<String> = HashSet::new();
        let mark_all = |sources: &Sources, dirty: &mut Vec<String>| {
            for uri in sources.open.keys() {
                if sources.includes(uri) && !dirty.contains(uri) {
                    dirty.push(uri.clone());
                }
            }
        };
        // Documents whose diagnostics were published before every file was
        // read, to check again once it is.
        let mut provisional: HashSet<String> = HashSet::new();
        let mut last_slice = std::time::Instant::now();
        let mut last_input = std::time::Instant::now();
        loop {
            if sources.queue.is_empty() {
                for uri in provisional.drain() {
                    if sources.open.contains_key(&uri) && !dirty.contains(&uri) {
                        dirty.push(uri);
                    }
                }
            }
            if self.stopped.is_cancelled() {
                break;
            }
            // Diagnostics wait for the whole index, as an unread header would
            // look like a missing include. The focused document's go first,
            // ahead of the rest of the workspace, once what it includes is
            // read.
            let early = !sources.queue.is_empty()
                && dirty.contains(&sources.focus)
                && sources.queue.focus_complete();
            let check = diagnostics && !dirty.is_empty() && (sources.queue.is_empty() || early);
            if check && rx.is_idle() && last_input.elapsed() >= DIAGNOSTIC_DELAY {
                if early {
                    provisional.insert(sources.focus.clone());
                }
                let outcome = self.publish_diagnostics(
                    &mut guest,
                    &sources,
                    &mut dirty,
                    &mut published,
                    &rx,
                    early,
                );
                if let Err(error) = outcome {
                    dirty.clear();
                    restarts += 1;
                    let init = init.as_deref().context("missing initialize")?;
                    if restarts > MAX_RESTARTS {
                        return Err(error);
                    }
                    self.restart(&mut guest, &mut sources, init)?;
                }
                continue;
            }
            // Workspace files are read between requests. A steady stream of
            // requests still leaves a turn for them now and then; large
            // files wait for a pause.
            let big = rx.is_idle() && last_input.elapsed() >= INDEX_QUIET;
            if sources.queue.ready(big) && (rx.is_idle() || last_slice.elapsed() > 4 * INDEX_SLICE)
            {
                self.read_queued(&mut guest, &mut sources, Until::Slice(big))?;
                last_slice = std::time::Instant::now();
                if sources.queue.is_empty() {
                    self.indexed(&mut sources);
                }
                continue;
            }
            // Wait for input, or until diagnostics or a large file are due.
            let mut wait = None;
            if check {
                wait = Some(DIAGNOSTIC_DELAY.saturating_sub(last_input.elapsed()));
            }
            if !sources.queue.is_empty() {
                let pause = INDEX_QUIET.saturating_sub(last_input.elapsed());
                wait = Some(wait.map_or(pause, |w: std::time::Duration| w.min(pause)));
            }
            let message = if let Some(wait) = wait {
                match rx.recv_timeout(wait) {
                    Ok(Some(message)) => message,
                    Ok(None) => continue,
                    Err(_) => break,
                }
            } else {
                match rx.recv() {
                    Ok(message) => message,
                    Err(_) => break,
                }
            };
            last_input = std::time::Instant::now();
            if self.stopped.is_cancelled() {
                break;
            }
            match message {
                LspOutbound::DidOpen {
                    uri, version, text, ..
                } => {
                    ensure!(text.len_bytes() <= MAX_SOURCE, "document exceeds 8 MiB");
                    let contents = text.to_string();
                    if sources.includes(&uri) {
                        guest.update(&uri, Some(version), None, &contents)?;
                        if !dirty.contains(&uri) {
                            dirty.push(uri.clone());
                        }
                    }
                    // What the focused document includes is read first.
                    if uri == sources.focus
                        && let Some(path) =
                            Url::parse(&uri).ok().and_then(|u| u.to_file_path().ok())
                    {
                        sources.queue.set_focus(&path, Some(&contents));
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
                    if !dirty.contains(&uri) {
                        dirty.push(uri.clone());
                    }
                    sources.open.insert(uri, (version, text));
                }
                LspOutbound::DidClose { uri } => {
                    sources.open.remove(uri.as_str());
                    sources.selections.remove(uri.as_str());
                    dirty.retain(|d| d != uri.as_str());
                    self.clear_diagnostics(uri.as_str(), &mut published);
                    if !sources.includes(uri.as_str()) {
                        continue;
                    }
                    sources.bytes -= sources.disk.remove(uri.as_str()).unwrap_or_default();
                    self.close(&mut guest, uri.as_str())?;
                    // The saved file replaces the closed buffer.
                    if let Ok(path) = uri.to_file_path() {
                        self.enqueue(&mut sources, vec![path]);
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
                    mark_all(&sources, &mut dirty);
                }
                LspOutbound::WorkspaceFiles(None) => {
                    let path = Url::parse(&sources.focus)
                        .ok()
                        .and_then(|u| u.to_file_path().ok());
                    self.index(&mut guest, &mut sources, path.as_deref(), true, None)?;
                    mark_all(&sources, &mut dirty);
                }
                LspOutbound::WorkspaceFiles(Some(mut paths)) => {
                    let config = self.config_paths(&sources);
                    let before = paths.len();
                    paths.retain(|p| !config.contains(p));
                    if paths.len() != before {
                        self.send_config(&mut guest, &mut sources)?;
                    }
                    mark_all(&sources, &mut dirty);
                    // Read between requests; counts are reported once done.
                    self.enqueue(&mut sources, paths);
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
                    // A document's own requests need only what it includes;
                    // workspace-wide answers need every file.
                    if id.is_some() && !sources.queue.is_empty() {
                        if needs_whole_index(method) {
                            self.read_queued(&mut guest, &mut sources, Until::Empty)?;
                            if sources.queue.is_empty() {
                                self.indexed(&mut sources);
                            }
                        } else if msg["params"]["textDocument"]["uri"].is_string() {
                            self.read_queued(&mut guest, &mut sources, Until::Urgent)?;
                            if !sources.queue.is_empty()
                                && matches!(
                                    method,
                                    "textDocument/semanticTokens/full"
                                        | "textDocument/semanticTokens/full/delta"
                                        | "textDocument/semanticTokens/range"
                                )
                            {
                                sources.queue.served_early = true;
                            }
                        }
                    }
                    // The guest sees native file URIs for includes and copied
                    // paths. Navigation and membership use client view keys.
                    let request = match &self.remote {
                        Some(remote) => {
                            let mut request = msg.clone();
                            remote.rewrite_lsp(&mut request, true);
                            serde_json::to_vec(&request)?
                        }
                        None => raw.into_bytes(),
                    };
                    let document = msg["params"]["textDocument"]["uri"]
                        .as_str()
                        .and_then(|uri| sources.open.get(uri))
                        .map_or(0, |(_, text)| text.len_bytes());
                    let outcome = guest.call_with(&request, &[], document_fuel(method, document));
                    let mut result = match (outcome, init.as_deref()) {
                        (Ok(mut result), _) => {
                            if let Some(remote) = &self.remote {
                                remote.rewrite_lsp(&mut result, false);
                            }
                            result
                        }
                        // A query that traps (out of fuel or memory, or a guest
                        // panic) must not take the provider down with it.
                        (Err(error), Some(init)) if restarts < MAX_RESTARTS => {
                            restarts += 1;
                            self.restart(&mut guest, &mut sources, init)?;
                            mark_all(&sources, &mut dirty);
                            let Some(id) = id else { continue };
                            self.fail(method, id, &error.to_string());
                            continue;
                        }
                        (Err(error), _) => return Err(error),
                    };
                    if id.is_some() {
                        guest.pending_parse_bytes = 0;
                    }
                    filter_targets(method, &mut result, &|uri| sources.allowed(uri));
                    if method == "initialize" {
                        ensure!(
                            result["capabilities"].is_object(),
                            "missing server capabilities"
                        );
                        init = Some(request);
                        let provider = &result["capabilities"]["diagnosticProvider"];
                        diagnostics = provider.is_object() || provider == &Value::Bool(true);
                        if let Some(file) = self.initial_file.as_deref() {
                            self.index(&mut guest, &mut sources, Some(file), false, None)?;
                        }
                    }
                    let Some(id) = id else { continue };
                    self.respond(method, id, result, &|uri| sources.allowed(uri));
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

#[cfg(test)]
#[path = "lsp_wasm_tests.rs"]
mod tests;
