//! The worker of a provider with an on-demand index. It holds the open
//! documents and what they relate to, and nothing else. Files are looked up
//! and read on two helper threads, one for include chains and one for name
//! searches, so neither a slow link nor a large project delays typing. A
//! request that needs files still on their way waits aside while later ones
//! are answered.
use super::related::{Answer, Ask, Found, Held, Search, Seed, Stamp, gather};
use super::*;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How long a document's own requests wait for its include chain before they
/// are answered without it.
const CHAIN_WAIT: Duration = Duration::from_millis(150);
/// The same for requests whose answer would be wrong rather than incomplete.
const PATIENT_WAIT: Duration = Duration::from_secs(15);
/// Views that follow the cursor search only once it rests.
const CURSOR_REST: Duration = Duration::from_millis(250);
/// Include lines are looked up once their editing pauses.
const INCLUDE_PAUSE: Duration = Duration::from_millis(250);
/// Changes on disk come in bursts.
const CHANGE_PAUSE: Duration = Duration::from_millis(400);
/// After a failed lookup.
const RETRY: Duration = Duration::from_secs(5);
/// How long loading may hold the worker before it looks for requests.
const SLICE: Duration = Duration::from_millis(12);
/// Loaded sources beyond this are trimmed to what open documents include.
const TRIM: usize = MAX_INDEX / 4 * 3;
/// A request may widen the index this many times.
const MAX_ROUNDS: u32 = 3;
/// A path through a hardware hierarchy takes one round per level.
const HDL_ROUNDS: u32 = 10;

type Reply = Result<Option<Answer>, String>;

/// One helper thread and the question it works on.
struct Lane {
    ask: mpsc::Sender<(Ask, CancellationToken)>,
    answers: mpsc::Receiver<Reply>,
    running: Option<CancellationToken>,
}

impl Lane {
    fn start(worker: &Worker, name: &str, wake: outbound::Waker) -> Result<Self> {
        let (ask, asks) = mpsc::channel::<(Ask, CancellationToken)>();
        let (tx, answers) = mpsc::channel();
        let (root, remote) = (spelled_as_uri(&worker.root), worker.remote.clone());
        std::thread::Builder::new()
            .name(format!("wasm-language-{name}"))
            .spawn(move || {
                while let Ok((ask, cancel)) = asks.recv() {
                    let answer = match &remote {
                        Some(remote) => match remote.language_related(&ask, &cancel) {
                            Ok(answer) => Ok(Some(answer)),
                            Err(_) if cancel.is_cancelled() => Ok(None),
                            Err(error) => Err(error.to_string()),
                        },
                        None => Ok(gather(&root, &ask, &cancel)),
                    };
                    if tx.send(answer).is_err() {
                        return;
                    }
                    wake.wake();
                }
            })?;
        Ok(Self {
            ask,
            answers,
            running: None,
        })
    }

    fn send(&mut self, ask: Ask) {
        let cancel = CancellationToken::new();
        if self.ask.send((ask, cancel.clone())).is_ok() {
            self.running = Some(cancel);
        }
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        if let Some(cancel) = &self.running {
            cancel.cancel();
        }
    }
}

struct Open {
    version: i32,
    text: Rope,
    path: PathBuf,
    includes: Vec<String>,
    /// Its include chain has been loaded at least once.
    ready: bool,
}

/// A source from disk that the guest has.
struct Loaded {
    path: PathBuf,
    bytes: usize,
    held: Held,
}

/// A request put aside.
struct Waiting {
    message: Value,
    raw: String,
    id: i64,
    method: String,
    uri: Option<String>,
    until: Instant,
    /// Files the guest asked for before it can answer.
    search: Option<Search>,
    rounds: u32,
}

/// Work from an answer, done in slices between requests.
enum Step {
    Project(PathBuf, Vec<PathBuf>),
    Settings(PathBuf, Stamp, String),
    File(Box<Found>, PathBuf, Vec<(String, PathBuf)>),
    Gone(PathBuf),
    ChainDone {
        seeds: Vec<(String, Vec<String>)>,
        more: bool,
    },
    SearchDone {
        search: Search,
        more: bool,
        limited: bool,
    },
}

pub(super) struct Demand<'w> {
    worker: &'w Worker,
    guest: Guest,
    init: Option<Vec<u8>>,
    restarts: u32,
    open: HashMap<String, Open>,
    disk: HashMap<String, Loaded>,
    bytes: usize,
    /// Resolved include targets by including file, both as URIs.
    links: HashMap<String, Vec<String>>,
    projects: HashMap<PathBuf, Vec<PathBuf>>,
    settings: HashMap<PathBuf, Stamp>,
    /// Sources that stopped the guest.
    bad: HashSet<String>,
    picked: Vec<Choice>,
    /// What a new pick replaced, until its sources are known, and whether it
    /// may leave out the open file.
    trial: Option<(Vec<Choice>, bool)>,
    /// Why the last pick was not taken.
    refused: Option<&'static str>,
    /// Entries of the picked list without a source.
    skipped: usize,
    focus: Option<PathBuf>,
    scope: Option<(Option<PathBuf>, Choice, Vec<Choice>)>,
    limited: bool,
    warning: Option<&'static str>,
    /// The last search for uses ran out of time or room.
    cut_short: bool,
    reported: Option<(Option<PathBuf>, Choice, usize, bool, bool)>,
    /// When to look up include chains next.
    chain_due: Option<Instant>,
    /// Files on disk may have changed.
    fresh: bool,
    chain: Lane,
    search: Lane,
    /// The search under way and, for its later pages, the files it found.
    searching: Option<Search>,
    matched: Vec<PathBuf>,
    /// It may have missed some.
    search_limited: bool,
    /// The documents the running chain lookup covers.
    asked: Vec<(String, Vec<String>)>,
    /// A source did not fit any more.
    full: bool,
    steps: VecDeque<Step>,
    waiting: Vec<Waiting>,
    applied: usize,
    tokens_served: bool,
    diagnostics: bool,
    dirty: Vec<String>,
    published: HashSet<String>,
}

fn uri_of(path: &Path) -> Option<String> {
    Url::from_file_path(path).ok().map(String::from)
}

fn path_of(uri: &str) -> Option<PathBuf> {
    Url::parse(uri).ok()?.to_file_path().ok()
}

/// The spelling document paths have after their trip through a URI. A Windows
/// root can start with `\\?\`, which those never do.
fn spelled_as_uri(path: &Path) -> PathBuf {
    uri_of(path)
        .and_then(|uri| path_of(&uri))
        .unwrap_or_else(|| path.to_owned())
}

/// An incomplete index would give these a wrong answer, not just a short one.
fn patient(method: &str) -> bool {
    needs_whole_index(method) && method != "textDocument/codeAction"
}

/// Asked for again each time the cursor moves.
fn follows_cursor(method: &str) -> bool {
    matches!(
        method,
        "vtcode/sidebar" | "vtcode/inspect" | "textDocument/codeAction" | "textDocument/hover"
    )
}

impl<'w> Demand<'w> {
    pub(super) fn new(worker: &'w Worker, rx: &outbound::Receiver) -> Result<Self> {
        Ok(Self {
            worker,
            guest: Guest::new(&worker.provider.module, worker.remote.clone())?,
            init: None,
            restarts: 0,
            open: HashMap::new(),
            disk: HashMap::new(),
            bytes: 0,
            links: HashMap::new(),
            projects: HashMap::new(),
            settings: HashMap::new(),
            bad: HashSet::new(),
            picked: Vec::new(),
            trial: None,
            refused: None,
            skipped: 0,
            focus: None,
            scope: None,
            limited: false,
            warning: None,
            cut_short: false,
            reported: None,
            chain_due: None,
            fresh: false,
            chain: Lane::start(worker, "includes", rx.waker())?,
            search: Lane::start(worker, "search", rx.waker())?,
            searching: None,
            matched: Vec::new(),
            search_limited: false,
            asked: Vec::new(),
            full: false,
            steps: VecDeque::new(),
            waiting: Vec::new(),
            applied: 0,
            tokens_served: false,
            diagnostics: false,
            dirty: Vec::new(),
            published: HashSet::new(),
        })
    }

    pub(super) fn run(&mut self, rx: outbound::Receiver) -> Result<()> {
        let mut last_input = Instant::now();
        let mut last_slice = Instant::now();
        while !self.worker.stopped.is_cancelled() {
            self.receive();
            self.start_lanes();
            self.answer_waiting()?;
            if !self.steps.is_empty() && (rx.is_idle() || last_slice.elapsed() > 4 * SLICE) {
                self.load_slice()?;
                last_slice = Instant::now();
                continue;
            }
            let check = self.diagnostics && self.steps.is_empty() && self.next_dirty().is_some();
            if check && rx.is_idle() && last_input.elapsed() >= DIAGNOSTIC_DELAY {
                self.publish_next()?;
                continue;
            }
            let now = Instant::now();
            let mut due: Option<Instant> = None;
            let mut at = |t: Instant| due = Some(due.map_or(t, |d| d.min(t)));
            if check {
                at(last_input + DIAGNOSTIC_DELAY);
            }
            if self.chain.running.is_none()
                && let Some(t) = self.chain_due
            {
                at(t);
            }
            for waiting in &self.waiting {
                if waiting.search.is_none() || self.search.running.is_none() {
                    at(waiting.until);
                }
            }
            if !self.steps.is_empty() {
                at(last_slice + 4 * SLICE);
            }
            let Ok(message) = rx.recv_wake(due.map(|t| t.saturating_duration_since(now))) else {
                break;
            };
            let Some(message) = message else { continue };
            last_input = Instant::now();
            if !self.handle(message)? {
                break;
            }
        }
        Ok(())
    }

    // ── Files on their way ─────────────────────────────────────────────

    fn ask(&self, focus: Option<PathBuf>, fresh: bool) -> Ask {
        let provider = &self.worker.provider;
        Ask {
            focus,
            seeds: self
                .open
                .values()
                .map(|o| Seed {
                    path: o.path.clone(),
                    includes: o.includes.clone(),
                })
                .collect(),
            starts: Vec::new(),
            search: None,
            have: self
                .disk
                .values()
                .map(|l| (l.path.clone(), l.held))
                .collect(),
            have_settings: self.settings.iter().map(|(p, s)| (p.clone(), *s)).collect(),
            picked: self.picked.clone(),
            patterns: self.worker.patterns.clone(),
            list_patterns: provider
                .source_scope
                .as_ref()
                .map(|s| s.file_list_patterns.clone())
                .unwrap_or_default(),
            settings: provider.config_files.clone(),
            fresh,
            // Over a link the nearest headers come first, in a small page.
            patience: 0,
            hdl: provider.hdl(),
            budget: if self.worker.remote.is_some() {
                1 << 20
            } else {
                4 << 20
            },
        }
    }

    fn start_lanes(&mut self) {
        let now = Instant::now();
        if self.chain.running.is_none()
            && self.init.is_some()
            && self.chain_due.is_some_and(|t| t <= now)
            && !self
                .steps
                .iter()
                .any(|s| matches!(s, Step::ChainDone { .. }))
        {
            self.chain_due = None;
            let fresh = std::mem::take(&mut self.fresh);
            if !self.open.is_empty() || !self.picked.is_empty() {
                let ask = self.ask(self.focus.clone(), fresh);
                self.asked = self
                    .open
                    .iter()
                    .map(|(uri, o)| (uri.clone(), o.includes.clone()))
                    .collect();
                self.chain.send(ask);
            }
        }
        // A search nobody waits for any more stops.
        let pending = self.worker.pending.lock().unwrap();
        self.waiting.retain(|w| pending.contains_key(&w.id));
        drop(pending);
        if let Some(search) = &self.searching {
            if !self
                .waiting
                .iter()
                .any(|w| w.search.as_ref() == Some(search))
            {
                if let Some(cancel) = &self.search.running {
                    cancel.cancel();
                }
            }
            return;
        }
        if self.search.running.is_some() {
            return;
        }
        let Some(next) = self
            .waiting
            .iter()
            .find(|w| w.search.is_some() && w.until <= now)
        else {
            return;
        };
        let search = next.search.clone();
        // Uses nearby are found first, so a list can be short of far ones. A
        // rename has to find them all.
        let patience = if next.method == "textDocument/rename" {
            20_000
        } else {
            3_000
        };
        let focus = next.uri.as_deref().and_then(path_of).or(self.focus.clone());
        let mut ask = self.ask(focus, false);
        ask.search = search.clone();
        ask.patience = patience;
        self.searching = search;
        self.matched.clear();
        self.search_limited = false;
        self.search.send(ask);
    }

    fn receive(&mut self) {
        if let Ok(answer) = self.chain.answers.try_recv() {
            let cancelled = self.chain.running.take().is_some_and(|c| c.is_cancelled());
            match answer {
                _ if cancelled => {}
                Ok(Some(answer)) if self.refuse(&answer) => {
                    self.chain_due = Some(Instant::now());
                }
                Ok(Some(answer)) => {
                    if let Some(scope) = answer.scope {
                        let root = &answer.roots[scope as usize];
                        let choice = if root.list {
                            Choice::List(root.path.clone())
                        } else {
                            Choice::Folder(root.path.clone())
                        };
                        // A choice that leaves out the open file still holds.
                        let choice = match self.picked.last() {
                            Some(last)
                                if self.worker.provider.hdl()
                                    && !self.picked.iter().any(|p| p.path() == choice.path()) =>
                            {
                                last.clone()
                            }
                            _ => choice,
                        };
                        self.scope = Some((self.focus.clone(), choice, answer.choices.clone()));
                    } else if let Some(choice) = self.picked.last() {
                        self.scope = Some((None, choice.clone(), Vec::new()));
                    }
                    self.limited = answer.limited;
                    self.warning = self.refused;
                    self.skipped = answer.skipped as usize;
                    let more = answer.more;
                    self.plan(answer);
                    let seeds = std::mem::take(&mut self.asked);
                    self.steps.push_back(Step::ChainDone { seeds, more });
                }
                Ok(None) => {}
                Err(_) => {
                    // The link dropped or the host is busy: serve what is
                    // here and try again.
                    self.warning = Some("Related sources could not be read.");
                    self.chain_due = Some(Instant::now() + RETRY);
                    for open in self.open.values_mut() {
                        open.ready = true;
                    }
                }
            }
        }
        if let Ok(answer) = self.search.answers.try_recv() {
            let cancelled = self.search.running.take().is_some_and(|c| c.is_cancelled());
            let search = self.searching.take();
            if answer.is_err() {
                // Answer without it, and search again when asked again.
                for waiting in &mut self.waiting {
                    if waiting.search == search {
                        waiting.search = None;
                        waiting.rounds = u32::MAX;
                        waiting.until = Instant::now();
                    }
                }
            }
            if let (false, Some(search), Ok(Some(answer))) = (cancelled, search, answer) {
                self.search_limited |= answer.limited;
                if !answer.matched.is_empty() {
                    self.matched = answer.matched.clone();
                }
                let more = answer.more;
                self.plan(answer);
                self.steps.push_back(Step::SearchDone {
                    search: search.clone(),
                    more,
                    limited: self.search_limited,
                });
                // Keep other searches back until this one is answered.
                self.searching = Some(search);
            }
        }
    }

    /// Go back to the sources from before a file list that does not work out.
    fn refuse(&mut self, answer: &Answer) -> bool {
        let Some((before, independent)) = self.trial.take() else {
            return false;
        };
        let list = matches!(self.picked.last(), Some(Choice::List(_)));
        let member = answer.scope.is_some_and(|i| answer.roots[i as usize].list);
        self.refused = if answer.unusable && before.is_empty() && self.focus.is_none() {
            // Nothing to go back to: show the list and what is wrong.
            self.refused = Some("No readable sources in this list. Choose another list or folder.");
            return false;
        } else if answer.unusable {
            Some("Invalid or empty file list. Previous sources kept.")
        } else if list && !independent && !member {
            Some("This list does not include the open file. Previous sources kept.")
        } else {
            return false;
        };
        self.picked = before;
        true
    }

    fn plan(&mut self, answer: Answer) {
        for root in &answer.roots {
            if self.projects.get(&root.path) != Some(&root.settings) {
                self.steps
                    .push_back(Step::Project(root.path.clone(), root.settings.clone()));
            }
        }
        for (path, stamp, text) in answer.settings {
            self.steps.push_back(Step::Settings(path, stamp, text));
        }
        for path in answer.gone {
            self.steps.push_back(Step::Gone(path));
        }
        for mut file in answer.files {
            if file.text.is_none() && file.links.is_none() {
                continue;
            }
            let links = file
                .links
                .take()
                .unwrap_or_default()
                .into_iter()
                .map(|(spelled, i)| (spelled, answer.targets[i as usize].clone()))
                .collect();
            let root = answer.roots[file.root as usize].path.clone();
            self.steps
                .push_back(Step::File(Box::new(file), root, links));
        }
    }

    fn load_slice(&mut self) -> Result<()> {
        let started = Instant::now();
        while started.elapsed() < SLICE
            && let Some(step) = self.steps.pop_front()
        {
            self.step(step)?;
        }
        Ok(())
    }

    fn step(&mut self, step: Step) -> Result<()> {
        match step {
            Step::Project(path, settings) => {
                let Some(uri) = self.native_uri(&path) else {
                    return Ok(());
                };
                let list: Vec<_> = settings.iter().filter_map(|p| self.native_uri(p)).collect();
                self.notify("vtcode/project", json!({"uri": uri, "settings": list}))?;
                self.projects.insert(path, settings);
            }
            Step::Settings(path, stamp, text) => {
                if let Some(uri) = uri_of(&path) {
                    if text.len() <= MAX_SOURCE {
                        self.guest.update_config(&uri, &text)?;
                    }
                    self.settings.insert(path, stamp);
                    self.applied += 1;
                }
            }
            Step::Gone(path) => {
                if let Some(uri) = uri_of(&path)
                    && !self.open.contains_key(&uri)
                    && self.forget(&uri)?
                {
                    self.applied += 1;
                }
            }
            Step::File(file, root, links) => self.load(*file, &root, links)?,
            Step::ChainDone { seeds, more } => {
                for (uri, includes) in seeds {
                    if let Some(open) = self.open.get_mut(&uri)
                        && open.includes == includes
                        && !more
                    {
                        open.ready = true;
                    }
                }
                if more && !self.full {
                    self.chain_due = Some(Instant::now());
                    return Ok(());
                }
                self.trim()?;
                if std::mem::take(&mut self.applied) > 0 {
                    // Views listing sources are out of date even if the count
                    // is the same.
                    self.reported = None;
                    self.mark_dirty();
                    if std::mem::take(&mut self.tokens_served) {
                        self.worker.emit(LspEvent::ServerRequest {
                            request_id: Value::from(-1),
                            method: "workspace/semanticTokens/refresh".into(),
                            params: Value::Null,
                        });
                    }
                }
                self.report();
            }
            Step::SearchDone {
                search,
                more,
                limited,
            } => {
                if more && !self.full {
                    // Only files are still to come, not another search.
                    let mut ask = self.ask(self.focus.clone(), false);
                    ask.seeds.clear();
                    ask.starts = self.matched.clone();
                    self.search.send(ask);
                    return Ok(());
                }
                let matched = std::mem::take(&mut self.matched);
                let mut params = json!({"look": search.look, "words": search.words,
                    "limited": limited || self.full});
                if search.look == related::Look::Headers {
                    let paths: Vec<_> = matched.iter().filter_map(|p| self.native_uri(p)).collect();
                    params["paths"] = json!(paths);
                }
                self.notify("vtcode/searched", params)?;
                self.searching = None;
                for waiting in &mut self.waiting {
                    if waiting.search.as_ref() == Some(&search) {
                        waiting.search = None;
                        waiting.until = Instant::now();
                        // Answer with this much; asking again goes on.
                        if limited && waiting.method != "textDocument/rename" {
                            waiting.rounds = u32::MAX;
                        }
                    }
                }
                self.cut_short = limited && search.look == related::Look::Everywhere;
                self.applied = 0;
                self.report();
            }
        }
        Ok(())
    }

    fn native_uri(&self, path: &Path) -> Option<String> {
        let uri = uri_of(path)?;
        Some(match &self.worker.remote {
            Some(remote) => remote.lsp_uri(&uri, true).unwrap_or(uri),
            None => uri,
        })
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let message = json!({"method": method, "params": params});
        self.guest.call(&serde_json::to_vec(&message)?, &[])?;
        Ok(())
    }

    fn load(&mut self, file: Found, root: &Path, links: Vec<(String, PathBuf)>) -> Result<()> {
        let Some(uri) = uri_of(&file.path) else {
            return Ok(());
        };
        let open = self.open.contains_key(&uri);
        let (Some(native), Some(project)) = (self.native_uri(&file.path), self.native_uri(root))
        else {
            return Ok(());
        };
        let includes: Vec<(String, String)> = links
            .iter()
            .filter_map(|(spelled, path)| Some((spelled.clone(), self.native_uri(path)?)))
            .collect();
        self.links.insert(
            uri.clone(),
            links.iter().filter_map(|(_, p)| uri_of(p)).collect(),
        );
        let mut params = json!({"uri": native, "version": null, "range": null,
            "project": project, "includes": includes});
        let Some(text) = file.text.filter(|_| !open) else {
            if let Some(object) = params.as_object_mut() {
                object.remove("version");
                object.remove("range");
            }
            self.notify("vtcode/links", params)?;
            if let Some(loaded) = self.disk.get_mut(&uri) {
                loaded.held.links = file.links_hash;
            }
            return Ok(());
        };
        let before = self.disk.get(&uri).map_or(0, |l| l.bytes);
        let bad = self.bad.contains(&uri);
        let bytes = if bad { 0 } else { text.len() };
        if self.bytes - before + bytes > MAX_INDEX || self.disk.len() >= MAX_FILES {
            self.limited = true;
            self.full = true;
            return Ok(());
        }
        let header = json!({"method": "vtcode/update", "params": params});
        let outcome = if bad {
            Ok(Value::Null)
        } else {
            self.guest
                .call(&serde_json::to_vec(&header)?, text.as_bytes())
        };
        self.bytes = self.bytes - before + bytes;
        self.disk.insert(
            uri.clone(),
            Loaded {
                path: file.path,
                bytes,
                held: Held {
                    stamp: file.stamp,
                    links: file.links_hash,
                },
            },
        );
        self.applied += 1;
        if let Err(error) = outcome {
            self.bad.insert(uri);
            self.restart(error)?;
        }
        Ok(())
    }

    /// Withdraw a source from the guest.
    fn forget(&mut self, uri: &str) -> Result<bool> {
        self.links.remove(uri);
        let Some(loaded) = self.disk.remove(uri) else {
            return Ok(false);
        };
        self.bytes -= loaded.bytes;
        self.worker.close(&mut self.guest, uri)?;
        Ok(true)
    }

    /// Drop what earlier searches and closed documents brought in once a lot
    /// has been loaded.
    fn trim(&mut self) -> Result<()> {
        // A picked design stays loaded as a whole.
        if self.worker.provider.hdl() && !self.picked.is_empty() {
            return Ok(());
        }
        if self.bytes < TRIM && self.disk.len() < MAX_FILES / 4 * 3 {
            return Ok(());
        }
        let mut keep: HashSet<&str> = HashSet::new();
        let mut stack: Vec<&str> = self.open.keys().map(String::as_str).collect();
        while let Some(uri) = stack.pop() {
            if keep.insert(uri) {
                stack.extend(
                    self.links
                        .get(uri)
                        .into_iter()
                        .flatten()
                        .map(String::as_str),
                );
            }
        }
        let drop: Vec<String> = self
            .disk
            .keys()
            .filter(|uri| !keep.contains(uri.as_str()))
            .cloned()
            .collect();
        for uri in &drop {
            self.forget(uri)?;
        }
        if !drop.is_empty() {
            self.full = false;
            self.forget_searches()?;
        }
        Ok(())
    }

    fn max_rounds(&self) -> u32 {
        if self.worker.provider.hdl() {
            HDL_ROUNDS
        } else {
            MAX_ROUNDS
        }
    }

    fn forget_searches(&mut self) -> Result<()> {
        self.notify("vtcode/searched", json!({"reset": true}))
    }

    /// Rebuild a guest that trapped. Its files are looked up again.
    fn restart(&mut self, error: anyhow::Error) -> Result<()> {
        self.restarts += 1;
        if self.restarts > MAX_RESTARTS {
            return Err(error);
        }
        self.rebuild()
    }

    fn rebuild(&mut self) -> Result<()> {
        self.guest = Guest::new(&self.worker.provider.module, self.worker.remote.clone())?;
        if let Some(init) = &self.init {
            self.guest.call(init, &[])?;
        }
        for lane in [&self.chain, &self.search] {
            if let Some(cancel) = &lane.running {
                cancel.cancel();
            }
        }
        self.disk.clear();
        self.links.clear();
        self.projects.clear();
        self.settings.clear();
        self.steps.clear();
        self.searching = None;
        self.matched.clear();
        self.full = false;
        self.bytes = 0;
        for (uri, open) in &mut self.open {
            open.ready = false;
            self.guest
                .update(uri, Some(open.version), None, &open.text.to_string())?;
        }
        self.chain_due = Some(Instant::now());
        self.mark_dirty();
        Ok(())
    }

    // ── Requests ───────────────────────────────────────────────────────

    /// `false` ends the worker.
    fn handle(&mut self, message: LspOutbound) -> Result<bool> {
        match message {
            LspOutbound::DidOpen {
                uri, version, text, ..
            } => {
                ensure!(text.len_bytes() <= MAX_SOURCE, "document exceeds 8 MiB");
                let Some(path) = path_of(&uri) else {
                    return Ok(true);
                };
                if let Some(loaded) = self.disk.remove(&uri) {
                    self.bytes -= loaded.bytes;
                }
                let contents = text.to_string();
                self.guest.update(&uri, Some(version), None, &contents)?;
                if self.focus.is_none() {
                    self.focus = Some(path.clone());
                }
                self.open.insert(
                    uri.clone(),
                    Open {
                        version,
                        text,
                        path,
                        includes: queue::include_lines(&contents),
                        ready: false,
                    },
                );
                self.dirty.retain(|d| *d != uri);
                self.dirty.push(uri);
                self.chain_due = Some(Instant::now());
            }
            LspOutbound::DidChange { uri, version, text } => {
                ensure!(text.len_bytes() <= MAX_SOURCE, "document exceeds 8 MiB");
                // What waits for this document asked about the old text.
                self.answer_now(&uri)?;
                let open = self.open.get_mut(&uri).context("change before open")?;
                let change = transport::incremental_change(&open.text, &text);
                let range = change.range.context("missing delta")?;
                let (start, end) =
                    crate::lsp_positions::range(&open.text, range).context("invalid delta")?;
                self.guest.pending_parse_bytes =
                    self.guest.pending_parse_bytes.max(text.len_bytes());
                self.guest.update(
                    &uri,
                    Some(version),
                    Some([open.text.char_to_byte(start), open.text.char_to_byte(end)]),
                    &change.text,
                )?;
                let lines = open.text.char_to_line(start)..=open.text.char_to_line(end);
                let directive = change.text.contains(['#', '`'])
                    || lines.clone().count() > 64
                    || lines
                        .into_iter()
                        .any(|l| open.text.line(l).chars().any(|c| matches!(c, '#' | '`')));
                open.version = version;
                open.text = text;
                if directive {
                    let includes = queue::include_lines(&open.text.to_string());
                    if includes != open.includes {
                        open.includes = includes;
                        self.chain_due = Some(Instant::now() + INCLUDE_PAUSE);
                    }
                }
                if !self.dirty.contains(&uri) {
                    self.dirty.push(uri);
                }
            }
            LspOutbound::DidClose { uri } => {
                let uri = String::from(uri);
                self.answer_now(&uri)?;
                self.dirty.retain(|d| *d != uri);
                self.worker.clear_diagnostics(&uri, &mut self.published);
                if self.open.remove(&uri).is_some() {
                    self.links.remove(&uri);
                    self.worker.close(&mut self.guest, &uri)?;
                    if self.focus.as_deref().and_then(uri_of).as_ref() == Some(&uri) {
                        self.focus = None;
                    }
                    // Another open document may include the saved file.
                    self.chain_due = Some(Instant::now() + CHANGE_PAUSE);
                }
            }
            LspOutbound::WorkspaceScope(file, selection) => self.pick(file, selection)?,
            LspOutbound::WorkspaceFiles(paths) => {
                let matters = paths.is_none_or(|paths| {
                    paths.iter().any(|p| {
                        self.settings.contains_key(p)
                            || self.worker.provider.is_config_change(p)
                            || uri_of(p).is_some_and(|uri| !self.open.contains_key(&uri))
                    })
                });
                if matters {
                    self.forget_searches()?;
                    self.fresh = true;
                    self.chain_due = Some(Instant::now() + CHANGE_PAUSE);
                }
            }
            LspOutbound::SyncKind(_) => {}
            LspOutbound::Json(raw) => return self.json(raw),
        }
        Ok(true)
    }

    /// The user chose where the project of a file is.
    fn pick(&mut self, file: Option<PathBuf>, selection: Selection) -> Result<()> {
        let choice = match selection.choice {
            Choice::Folder(path) => Choice::Folder(spelled_as_uri(&path)),
            Choice::List(path) => Choice::List(spelled_as_uri(&path)),
        };
        let file = file.map(|file| spelled_as_uri(&file));
        let same_place = |p: &Choice| match (p, &file) {
            (Choice::Folder(dir), Some(file)) => file.starts_with(dir),
            (Choice::List(_), Some(_)) => true,
            (_, None) => true,
        };
        self.trial = Some((self.picked.clone(), selection.independent || file.is_none()));
        self.refused = None;
        // Hardware sources are one design at a time, the one in the header.
        let hdl = self.worker.provider.hdl();
        self.picked.retain(|p| !hdl && !same_place(p));
        // The whole workspace is searched by name without a choice. Loading
        // all of it is for browsing without a file.
        let whole = matches!(&choice, Choice::Folder(dir)
            if *dir == spelled_as_uri(&self.worker.root));
        if !(self.worker.provider.hdl() && whole && file.is_some()) {
            self.picked.push(choice);
        }
        if file.is_some() && !selection.independent {
            self.focus = file;
        } else {
            self.focus = None;
        }
        self.warning = None;
        self.scope = None;
        self.reported = None;
        self.fresh = true;
        self.rebuild()
    }

    fn json(&mut self, raw: String) -> Result<bool> {
        let mut message: Value = serde_json::from_str(&raw)?;
        let Some(method) = message["method"].as_str().map(str::to_owned) else {
            return Ok(true);
        };
        match method.as_str() {
            "exit" => return Ok(false),
            "$/cancelRequest" => return Ok(true),
            "initialize" => {
                message["params"]["vtcode"] = json!({"onDemand": true});
                return self.initialize(message).map(|()| true);
            }
            _ => {}
        }
        let Some(id) = message["id"].as_i64() else {
            self.call(&message, &raw)?;
            return Ok(true);
        };
        if !self.worker.pending.lock().unwrap().contains_key(&id) {
            return Ok(true);
        }
        let uri = message["params"]["textDocument"]["uri"]
            .as_str()
            .or_else(|| message["params"]["item"]["uri"].as_str())
            .map(str::to_owned);
        if let Some(open) = uri.as_ref().and_then(|uri| self.open.get(uri))
            && self.focus.as_ref() != Some(&open.path)
        {
            self.focus = Some(open.path.clone());
            self.refused = None;
            self.chain_due = Some(Instant::now());
        }
        let wait = if patient(&method) {
            PATIENT_WAIT
        } else {
            CHAIN_WAIT
        };
        let waiting = Waiting {
            message,
            raw,
            id,
            method,
            uri,
            until: Instant::now() + wait,
            search: None,
            rounds: 0,
        };
        if self.ready(&waiting) {
            self.answer(waiting, false)?;
        } else {
            self.waiting.push(waiting);
        }
        Ok(true)
    }

    fn initialize(&mut self, message: Value) -> Result<()> {
        let mut request = message.clone();
        if let Some(remote) = &self.worker.remote {
            remote.rewrite_lsp(&mut request, true);
        }
        let bytes = serde_json::to_vec(&request)?;
        let result = self.guest.call(&bytes, &[])?;
        ensure!(
            result["capabilities"].is_object(),
            "missing server capabilities"
        );
        self.init = Some(bytes);
        let provider = &result["capabilities"]["diagnosticProvider"];
        self.diagnostics = provider.is_object() || provider == &Value::Bool(true);
        if let Some(file) = &self.worker.initial_file {
            self.focus = Some(spelled_as_uri(file));
        }
        if let Some(id) = message["id"].as_i64() {
            self.worker.respond("initialize", id, result, &|_| true);
        }
        Ok(())
    }

    /// Whether what a request's document includes is loaded, or it has
    /// waited for that long enough.
    fn ready(&self, waiting: &Waiting) -> bool {
        waiting
            .uri
            .as_ref()
            .and_then(|uri| self.open.get(uri))
            .is_none_or(|open| open.ready)
            || waiting.until <= Instant::now()
    }

    fn answer_waiting(&mut self) -> Result<()> {
        let mut i = 0;
        while i < self.waiting.len() {
            if self.waiting[i].search.is_none() && self.ready(&self.waiting[i]) {
                let waiting = self.waiting.remove(i);
                self.answer(waiting, false)?;
            } else {
                i += 1;
            }
        }
        Ok(())
    }

    /// Answer what waits for a document with what is loaded now.
    fn answer_now(&mut self, uri: &str) -> Result<()> {
        while let Some(i) = self
            .waiting
            .iter()
            .position(|w| w.uri.as_deref() == Some(uri))
        {
            let waiting = self.waiting.remove(i);
            self.answer(waiting, true)?;
        }
        Ok(())
    }

    fn call(&mut self, message: &Value, raw: &str) -> Result<Value> {
        let request = match &self.worker.remote {
            Some(remote) => {
                let mut request = message.clone();
                remote.rewrite_lsp(&mut request, true);
                serde_json::to_vec(&request)?
            }
            None => raw.as_bytes().to_vec(),
        };
        let method = message["method"].as_str().unwrap_or_default();
        let document = message["params"]["textDocument"]["uri"]
            .as_str()
            .and_then(|uri| self.open.get(uri))
            .map_or(0, |open| open.text.len_bytes());
        let mut result = self
            .guest
            .call_with(&request, &[], document_fuel(method, document))?;
        if let Some(remote) = &self.worker.remote {
            remote.rewrite_lsp(&mut result, false);
        }
        Ok(result)
    }

    fn answer(&mut self, mut waiting: Waiting, last: bool) -> Result<()> {
        let pending = self
            .worker
            .pending
            .lock()
            .unwrap()
            .contains_key(&waiting.id);
        if !pending {
            return Ok(());
        }
        // No more searches: whatever is loaded has to do.
        let rounds = self.max_rounds();
        if last || waiting.rounds >= rounds {
            waiting.message["params"]["vtcodeFinal"] = Value::Bool(true);
            waiting.raw = waiting.message.to_string();
        }
        let mut result = match self.call(&waiting.message, &waiting.raw) {
            Ok(result) => result,
            // A query that traps must not take the provider down with it.
            Err(error) => {
                let text = error.to_string();
                self.restart(error)?;
                self.worker.fail(&waiting.method, waiting.id, &text);
                return Ok(());
            }
        };
        self.guest.pending_parse_bytes = 0;
        if let Some(needs) = result.get_mut("vtcodeNeeds").map(Value::take) {
            let search = serde_json::from_value::<Search>(needs)
                .ok()
                .filter(|s| !s.words.is_empty());
            if let Some(search) = search
                && !last
                && waiting.rounds < rounds
            {
                waiting.rounds += 1;
                // A step in a view is a click, not a passing cursor.
                let trail = waiting.message["params"]["trail"].as_array();
                let chosen = trail.is_some_and(|t| !t.is_empty());
                waiting.search = Some(search);
                waiting.until = Instant::now()
                    + if follows_cursor(&waiting.method) && !chosen {
                        CURSOR_REST
                    } else {
                        Duration::ZERO
                    };
                self.waiting.push(waiting);
                return Ok(());
            }
            result = Value::Null;
        }
        if waiting.method.starts_with("textDocument/semanticTokens/") {
            self.tokens_served = true;
        }
        let allowed = |uri: &str| self.open.contains_key(uri) || self.disk.contains_key(uri);
        filter_targets(&waiting.method, &mut result, &allowed);
        self.worker
            .respond(&waiting.method, waiting.id, result, &allowed);
        Ok(())
    }

    // ── Diagnostics and the scope label ────────────────────────────────

    fn mark_dirty(&mut self) {
        for uri in self.open.keys() {
            if !self.dirty.contains(uri) {
                self.dirty.push(uri.clone());
            }
        }
    }

    /// The document to check next: the focused one first. Its includes must
    /// be loaded, or every one of them would look missing.
    fn next_dirty(&self) -> Option<usize> {
        let ready = |uri: &String| self.open.get(uri).is_some_and(|o| o.ready);
        let focus = self.focus.as_deref().and_then(uri_of);
        self.dirty
            .iter()
            .position(|uri| focus.as_ref() == Some(uri) && ready(uri))
            .or_else(|| self.dirty.iter().position(ready))
    }

    fn publish_next(&mut self) -> Result<()> {
        let Some(at) = self.next_dirty() else {
            return Ok(());
        };
        let uri = self.dirty.remove(at);
        let Some(open) = self.open.get(&uri) else {
            return Ok(());
        };
        let version = open.version;
        let message =
            json!({"method":"textDocument/diagnostic","params":{"textDocument":{"uri":uri}}});
        let result = match self.call(&message, &message.to_string()) {
            Ok(result) => result,
            Err(error) => {
                self.restart(error)?;
                self.dirty.clear();
                return Ok(());
            }
        };
        self.guest.pending_parse_bytes = 0;
        let mut items = result["items"].as_array().cloned().unwrap_or_default();
        if self.limited || self.warning.is_some() {
            // A header may only have been left out.
            items.retain(|item| item["code"] != "include-not-found");
        }
        self.worker
            .publish(&uri, version, items, &mut self.published);
        Ok(())
    }

    fn report(&mut self) {
        let Some((file, active, options)) = &self.scope else {
            return;
        };
        let count = self.disk.len() + self.open.len();
        let limited = self.limited || self.cut_short;
        let state = (file.clone(), active.clone(), count, limited, self.cut_short);
        if self.reported.as_ref() == Some(&state) {
            return;
        }
        self.worker.emit(LspEvent::WasmScope(Arc::new(ScopeInfo {
            file: file.clone(),
            active: active.clone(),
            options: options.clone(),
            count,
            skipped: self.bad.len() + self.skipped,
            limited,
            relocated: false,
            warning: self.warning.or(self
                .cut_short
                .then_some("The last search did not reach every project. Repeat it to go on.")),
            members: Arc::default(),
        })));
        self.reported = Some(state);
    }
}
