//! One isolated store per language/workspace. Reuse the compiled extension,
//! shared Rope snapshots and pending LSP request IDs. Only the worker touches
//! guest memory or walks the workspace.
use super::*;
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use wasmtime::{Instance, Linker, Memory, Module, Store, StoreLimits, TypedFunc};

const MAX_SOURCE: usize = 8 << 20;
const MAX_INDEX: usize = 32 << 20;
const MAX_RESPONSE: usize = 2 << 20;

#[derive(Clone)]
pub(crate) struct Provider {
    pub module: Arc<Module>,
    pub extension_id: String,
    pub workspace_files: bool,
}

impl PartialEq for Provider {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.module, &other.module)
            && self.extension_id == other.extension_id
            && self.workspace_files == other.workspace_files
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
    store: Store<StoreLimits>,
    exports: Exports,
    pending_parse_bytes: usize,
}

impl Guest {
    fn new(module: &Module) -> Result<Self> {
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
    open: HashMap<String, Rope>,
}

impl Sources {
    fn allowed(&self, uri: &str) -> bool {
        self.open.contains_key(uri) || self.disk.contains_key(uri)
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
    pub(crate) fn refresh_wasm_sources(
        &self,
        changes: &[crate::background::WorkspacePathChange],
        rescan: bool,
    ) -> bool {
        let mut queued = false;
        for client in &self.clients {
            if !self
                .wasm_servers
                .get(&client.language)
                .is_some_and(|p| p.workspace_files)
            {
                continue;
            }
            let mut paths = Vec::new();
            if !rescan {
                for change in changes {
                    if !change.is_dir
                        && matches_file_patterns(&client.file_patterns, &change.path)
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
            queued |= client
                .outbound_tx
                .send(LspOutbound::WorkspaceFiles(batch))
                .is_ok();
        }
        queued
    }
}

struct Worker {
    root: PathBuf,
    provider: Provider,
    patterns: Vec<String>,
    pending: Arc<Mutex<HashMap<i64, PendingRequest>>>,
    wake: crate::background::UiWake,
    tx: mpsc::Sender<LspEvent>,
    stopped: Arc<AtomicBool>,
}

impl Worker {
    fn close(&self, guest: &mut Guest, uri: &str) -> Result<()> {
        let close = json!({"method":"textDocument/didClose","params":{"textDocument":{"uri":uri}}});
        guest.call(&serde_json::to_vec(&close)?, &[])?;
        Ok(())
    }

    fn refresh(&self, guest: &mut Guest, sources: &mut Sources, path: &Path) -> Result<()> {
        let Ok(uri) = Url::from_file_path(path) else {
            return Ok(());
        };
        let uri = uri.as_str();
        if sources.open.contains_key(uri) {
            return Ok(());
        }
        let previous = sources.disk.remove(uri);
        sources.bytes -= previous.unwrap_or_default();
        if sources.disk.len() < 8192
            && let Some(text) = self.source(path, MAX_INDEX - sources.bytes)
        {
            guest.update(uri, None, None, &text)?;
            sources.bytes += text.len();
            sources.disk.insert(uri.to_string(), text.len());
        } else if previous.is_some() {
            self.close(guest, uri)?;
        }
        Ok(())
    }

    fn index(&self, guest: &mut Guest, sources: &mut Sources) -> Result<()> {
        if !self.provider.workspace_files || !self.root.is_absolute() {
            return Ok(());
        }
        let mut stale = std::mem::take(&mut sources.disk);
        sources.bytes = 0;
        for entry in walkdir::WalkDir::new(&self.root)
            .follow_links(false)
            .max_depth(32)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0 || !crate::extension_wasm::should_skip_workspace_entry(e)
            })
            .flatten()
            .take(100_000)
        {
            if self.stopped.load(Ordering::Acquire) {
                return Ok(());
            }
            if sources.disk.len() == 8192 || sources.bytes == MAX_INDEX {
                break;
            }
            if !entry.file_type().is_file() || !matches_file_patterns(&self.patterns, entry.path())
            {
                continue;
            }
            self.refresh(guest, sources, entry.path())?;
        }
        stale.retain(|uri, _| !sources.allowed(uri));
        for uri in stale.keys() {
            self.close(guest, uri)?;
        }
        Ok(())
    }

    fn source(&self, path: &Path, budget: usize) -> Option<String> {
        use std::io::Read;
        if !self.provider.workspace_files
            || !self.root.is_absolute()
            || path.strip_prefix(&self.root).ok().is_none_or(|p| {
                p.components().any(|part| {
                    let name = part.as_os_str().to_string_lossy();
                    name.starts_with('.')
                        || matches!(name.as_ref(), "node_modules" | "target" | "dist" | "build")
                })
            })
            || !matches_file_patterns(&self.patterns, path)
            || !path.symlink_metadata().ok()?.is_file()
            || !path
                .canonicalize()
                .ok()?
                .starts_with(self.root.canonicalize().ok()?)
        {
            return None;
        }
        let max = MAX_SOURCE.min(budget);
        let file = std::fs::File::open(path).ok()?;
        let len = file.metadata().ok()?.len();
        if len > max as u64 {
            return None;
        }
        let mut source = String::with_capacity(len as usize);
        file.take(max as u64 + 1).read_to_string(&mut source).ok()?;
        (source.len() <= max && !source.contains('\0')).then_some(source)
    }

    fn emit(&self, event: LspEvent) {
        if self.tx.send(event).is_ok() {
            self.wake.notify();
        }
    }

    fn run(&self, rx: outbound::Receiver) -> Result<()> {
        let mut guest = Guest::new(&self.provider.module)?;
        let mut sources = Sources::default();
        while let Ok(message) = rx.recv() {
            if self.stopped.load(Ordering::Acquire) {
                break;
            }
            match message {
                LspOutbound::DidOpen {
                    uri, version, text, ..
                } => {
                    ensure!(text.len_bytes() <= MAX_SOURCE, "document exceeds 8 MiB");
                    guest.update(&uri, Some(version), None, &text.to_string())?;
                    sources.open.insert(uri, text);
                }
                LspOutbound::DidChange { uri, version, text } => {
                    ensure!(text.len_bytes() <= MAX_SOURCE, "document exceeds 8 MiB");
                    let old = sources.open.get(&uri).context("change before open")?;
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
                    sources.open.insert(uri, text);
                }
                LspOutbound::DidClose { uri } => {
                    sources.open.remove(uri.as_str());
                    sources.bytes -= sources.disk.remove(uri.as_str()).unwrap_or_default();
                    self.close(&mut guest, uri.as_str())?;
                    if let Ok(path) = uri.to_file_path() {
                        self.refresh(&mut guest, &mut sources, &path)?;
                    }
                }
                LspOutbound::WorkspaceFiles(None) => self.index(&mut guest, &mut sources)?,
                LspOutbound::WorkspaceFiles(Some(paths)) => {
                    for path in paths {
                        if self.stopped.load(Ordering::Acquire) {
                            break;
                        }
                        self.refresh(&mut guest, &mut sources, &path)?;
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
                    let mut result = guest.call(raw.as_bytes(), &[])?;
                    if id.is_some() {
                        guest.pending_parse_bytes = 0;
                    }
                    sources.filter_targets(method, &mut result);
                    if method == "initialize" {
                        ensure!(
                            result["capabilities"].is_object(),
                            "missing server capabilities"
                        );
                        self.index(&mut guest, &mut sources)?;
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
                                        row.actions.retain(|a| a.allowed(|uri| sources.allowed(uri)));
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
        wake: crate::background::UiWake,
    ) -> Result<Self, String> {
        static NEXT: AtomicU32 = AtomicU32::new(0x4000_0000);
        let (tx, event_rx) = mpsc::channel();
        let (outbound_tx, rx) = outbound::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let pending_requests = Arc::new(Mutex::new(HashMap::new()));
        let worker = Worker {
            root: root.into(),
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
            supported_requests: None,
            pending_opens: HashMap::new(),
            settings: Value::Null,
            server_dead: false,
        };
        client.send_initialize(root, None)?;
        Ok(client)
    }
}
