//! Total disk usage of a folder tree, split by its direct subfolders. No file
//! list is kept: the scan is a parallel directory enumeration that adds to one
//! set of counters per direct subfolder. It does not follow links or
//! junctions, and on Unix it stays on the folder's own filesystem (like
//! `du -x`), so the total cannot count anything twice.
use crate::background::CancellationToken;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// How often the tab redraws its running totals.
pub(crate) const REDRAW_INTERVAL: Duration = Duration::from_millis(150);
/// Rows a report carries; smaller ones are folded into one "more" row, which
/// bounds remote progress messages for folders with huge numbers of children.
pub(crate) const REPORT_ROWS: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Summary {
    /// Sum of file lengths.
    pub bytes: u64,
    /// Space the files and folders occupy on disk.
    pub allocated: u64,
    pub files: u64,
    /// Subfolders, not counting the scanned folder itself.
    pub folders: u64,
    /// Folders whose contents could not be listed.
    pub unreadable: u64,
    /// Linked, junctioned or mounted folders that were not entered.
    pub skipped: u64,
}

impl Summary {
    fn add(&mut self, other: &Summary) {
        self.bytes += other.bytes;
        self.allocated += other.allocated;
        self.files += other.files;
        self.folders += other.folders;
        self.unreadable += other.unreadable;
        self.skipped += other.skipped;
    }
}

/// Running totals, readable while the scan is going.
#[derive(Default)]
struct Counters {
    bytes: AtomicU64,
    allocated: AtomicU64,
    files: AtomicU64,
    folders: AtomicU64,
    unreadable: AtomicU64,
    skipped: AtomicU64,
}

impl Counters {
    fn add(&self, delta: &Summary) {
        self.bytes.fetch_add(delta.bytes, Ordering::Relaxed);
        self.allocated.fetch_add(delta.allocated, Ordering::Relaxed);
        self.files.fetch_add(delta.files, Ordering::Relaxed);
        self.folders.fetch_add(delta.folders, Ordering::Relaxed);
        self.unreadable
            .fetch_add(delta.unreadable, Ordering::Relaxed);
        self.skipped.fetch_add(delta.skipped, Ordering::Relaxed);
    }
    fn snapshot(&self) -> Summary {
        Summary {
            bytes: self.bytes.load(Ordering::Relaxed),
            allocated: self.allocated.load(Ordering::Relaxed),
            files: self.files.load(Ordering::Relaxed),
            folders: self.folders.load(Ordering::Relaxed),
            unreadable: self.unreadable.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum EntryKind {
    /// A direct subfolder and everything below it.
    Folder,
    /// The files directly in the scanned folder.
    Files,
    /// Rows beyond the report limit, added together; `name` is their count.
    Others,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Entry {
    pub kind: EntryKind,
    pub name: String,
    pub summary: Summary,
}

/// The total and its breakdown, largest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Report {
    pub total: Summary,
    pub entries: Vec<Entry>,
}

impl Report {
    fn new(total: Summary, mut entries: Vec<Entry>) -> Self {
        entries.sort_by(|a, b| {
            (b.summary.bytes, b.summary.allocated)
                .cmp(&(a.summary.bytes, a.summary.allocated))
                .then_with(|| a.name.cmp(&b.name))
        });
        if entries.len() > REPORT_ROWS {
            let rest = entries.split_off(REPORT_ROWS - 1);
            let mut summary = Summary::default();
            for entry in &rest {
                summary.add(&entry.summary);
            }
            entries.push(Entry {
                kind: EntryKind::Others,
                name: rest.len().to_string(),
                summary,
            });
        }
        Self { total, entries }
    }
}

/// Live state of one scan. Workers write it and the UI reads it meanwhile.
#[derive(Default)]
pub(crate) struct Progress {
    total: Counters,
    /// Index 0 is the folder's own files, the rest its direct subfolders.
    /// Set once the folder itself has been listed.
    groups: OnceLock<Vec<(String, Counters)>>,
    /// The latest report from a remote server; it replaces the counters.
    remote: Mutex<Option<Report>>,
}

impl Progress {
    pub(crate) fn store(&self, report: Report) {
        *self.remote.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
    }
    pub(crate) fn total(&self) -> Summary {
        match &*self.remote.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(report) => report.total,
            None => self.total.snapshot(),
        }
    }
    pub(crate) fn report(&self) -> Report {
        if let Some(report) = &*self.remote.lock().unwrap_or_else(|e| e.into_inner()) {
            return report.clone();
        }
        let entries = self
            .groups
            .get()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, (name, counters))| Entry {
                kind: if index == 0 {
                    EntryKind::Files
                } else {
                    EntryKind::Folder
                },
                name: name.clone(),
                summary: counters.snapshot(),
            })
            .filter(|entry| entry.kind == EntryKind::Folder || entry.summary.files > 0)
            .collect();
        Report::new(self.total.snapshot(), entries)
    }
}

struct Queue {
    /// Folders waiting to be listed with the row they add to, and how many
    /// workers are listing one.
    state: Mutex<(Vec<(PathBuf, usize)>, usize)>,
    ready: Condvar,
}

fn interrupted() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        "Folder size calculation cancelled",
    )
}

/// Sum the sizes under `root`. `progress` holds the running totals; the
/// returned report is the final one. A cancelled scan returns `Interrupted`.
pub(crate) fn scan(
    root: &Path,
    cancel: &CancellationToken,
    progress: &Progress,
) -> io::Result<Report> {
    let root = std::path::absolute(root)?;
    let metadata = std::fs::metadata(&root)?;
    if !metadata.is_dir() {
        let file = Summary {
            bytes: metadata.len(),
            allocated: platform::allocated(&root, &metadata),
            files: 1,
            ..Summary::default()
        };
        progress.total.add(&file);
        let own = Counters::default();
        own.add(&file);
        let _ = progress.groups.set(vec![(String::new(), own)]);
        return Ok(progress.report());
    }
    let lister = platform::Lister::new(&root, &metadata)?;
    // The folder itself is listed first, so each direct subfolder gets a row.
    let mut own = Summary::default();
    let mut children = Vec::new();
    lister.list(&lister.start_path(&root), &mut own, &mut children, cancel);
    if cancel.is_cancelled() {
        return Err(interrupted());
    }
    if own.unreadable > 0 && children.is_empty() && own.files == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The folder could not be read",
        ));
    }
    progress.total.add(&own);
    let own_counters = Counters::default();
    own_counters.add(&own);
    let mut groups = vec![(String::new(), own_counters)];
    let mut pending = Vec::with_capacity(children.len());
    for child in children {
        let name = child
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        pending.push((child, groups.len()));
        groups.push((name, Counters::default()));
    }
    let groups = progress.groups.get_or_init(|| groups);
    let queue = Queue {
        state: Mutex::new((pending, 0)),
        ready: Condvar::new(),
    };
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get())
        .clamp(2, 8);
    std::thread::scope(|scope| {
        for index in 0..workers {
            let (queue, lister) = (&queue, &lister);
            std::thread::Builder::new()
                .name(format!("folder-size-{index}"))
                .spawn_scoped(scope, move || {
                    work(queue, lister, cancel, &progress.total, groups)
                })
                .expect("failed to spawn folder size worker");
        }
    });
    if cancel.is_cancelled() {
        return Err(interrupted());
    }
    Ok(progress.report())
}

fn work(
    queue: &Queue,
    lister: &platform::Lister,
    cancel: &CancellationToken,
    total: &Counters,
    groups: &[(String, Counters)],
) {
    let mut found = Vec::new();
    loop {
        let (directory, group) = {
            let mut state = queue.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if cancel.is_cancelled() {
                    queue.ready.notify_all();
                    return;
                }
                if let Some(item) = state.0.pop() {
                    state.1 += 1;
                    break item;
                }
                if state.1 == 0 {
                    queue.ready.notify_all();
                    return;
                }
                // Wake now and then to notice a cancellation while idle.
                state = queue
                    .ready
                    .wait_timeout(state, Duration::from_millis(50))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        };
        let mut local = Summary::default();
        lister.list(&directory, &mut local, &mut found, cancel);
        total.add(&local);
        groups[group].1.add(&local);
        let mut state = queue.state.lock().unwrap_or_else(|e| e.into_inner());
        state.1 -= 1;
        let more = !found.is_empty();
        state.0.extend(found.drain(..).map(|path| (path, group)));
        if more || state.1 == 0 {
            queue.ready.notify_all();
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::Summary;
    use crate::background::CancellationToken;
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
        os::windows::fs::MetadataExt,
        path::{Path, PathBuf},
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES,
            ERROR_NOT_SUPPORTED, GetLastError, INVALID_HANDLE_VALUE,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdBothDirectoryInfo,
            FileIdBothDirectoryRestartInfo, GetFileInformationByHandleEx, OPEN_EXISTING,
        },
    };

    pub(super) struct Lister;

    impl Lister {
        pub(super) fn new(_root: &Path, _metadata: &std::fs::Metadata) -> std::io::Result<Self> {
            Ok(Self)
        }
        /// Children of a verbatim path stay verbatim, so deep trees are not
        /// limited to MAX_PATH.
        pub(super) fn start_path(&self, root: &Path) -> PathBuf {
            let text = root.as_os_str().to_string_lossy();
            if text.starts_with(r"\\?\") {
                root.to_owned()
            } else if let Some(share) = text.strip_prefix(r"\\") {
                PathBuf::from(format!(r"\\?\UNC\{share}"))
            } else {
                PathBuf::from(format!(r"\\?\{text}"))
            }
        }
        /// One handle per folder and a 64 KiB batch of entries per call. The
        /// entries carry both sizes, so no file is opened or hydrated.
        pub(super) fn list(
            &self,
            directory: &Path,
            local: &mut Summary,
            found: &mut Vec<PathBuf>,
            cancel: &CancellationToken,
        ) {
            let wide: Vec<u16> = directory
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            // SAFETY: a valid NUL-terminated path; the handle is closed below.
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    FILE_LIST_DIRECTORY,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                local.unreadable += 1;
                return;
            }
            let mut buffer = vec![0u64; 8 * 1024];
            let bytes = (buffer.len() * 8) as u32;
            let mut class = FileIdBothDirectoryRestartInfo;
            let mut first = true;
            while !cancel.is_cancelled() {
                // SAFETY: the buffer is 8-byte aligned and `bytes` long.
                let ok = unsafe {
                    GetFileInformationByHandleEx(handle, class, buffer.as_mut_ptr().cast(), bytes)
                };
                class = FileIdBothDirectoryInfo;
                if ok == 0 {
                    // SAFETY: reads this thread's last error.
                    let error = unsafe { GetLastError() };
                    if error != ERROR_NO_MORE_FILES {
                        if first
                            && matches!(
                                error,
                                ERROR_INVALID_PARAMETER
                                    | ERROR_INVALID_FUNCTION
                                    | ERROR_NOT_SUPPORTED
                            )
                        {
                            fallback(directory, local, found, cancel);
                        } else {
                            local.unreadable += 1;
                        }
                    }
                    break;
                }
                first = false;
                let base = buffer.as_ptr().cast::<u8>();
                let mut offset = 0usize;
                loop {
                    // SAFETY: the system wrote a chain of aligned records
                    // linked by NextEntryOffset inside the buffer.
                    let info = unsafe { &*base.add(offset).cast::<FILE_ID_BOTH_DIR_INFO>() };
                    let name = unsafe {
                        std::slice::from_raw_parts(
                            info.FileName.as_ptr(),
                            info.FileNameLength as usize / 2,
                        )
                    };
                    let dot = name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16];
                    if !dot {
                        let attributes = info.FileAttributes;
                        if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                            if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                                local.skipped += 1;
                            } else {
                                local.folders += 1;
                                local.allocated += info.AllocationSize.max(0) as u64;
                                found.push(directory.join(OsString::from_wide(name)));
                            }
                        } else {
                            local.files += 1;
                            local.bytes += info.EndOfFile.max(0) as u64;
                            local.allocated += info.AllocationSize.max(0) as u64;
                        }
                    }
                    if info.NextEntryOffset == 0 {
                        break;
                    }
                    offset += info.NextEntryOffset as usize;
                }
            }
            // SAFETY: opened above.
            unsafe { CloseHandle(handle) };
        }
    }

    /// File systems without the batch class (some network redirectors).
    fn fallback(
        directory: &Path,
        local: &mut Summary,
        found: &mut Vec<PathBuf>,
        cancel: &CancellationToken,
    ) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            local.unreadable += 1;
            return;
        };
        for entry in entries.flatten() {
            if cancel.is_cancelled() {
                return;
            }
            // Directory entries already carry this; no file is opened.
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let attributes = metadata.file_attributes();
            if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
                if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    local.skipped += 1;
                } else {
                    local.folders += 1;
                    found.push(entry.path());
                }
            } else {
                local.files += 1;
                local.bytes += metadata.len();
                local.allocated += metadata.len();
            }
        }
    }

    pub(super) fn allocated(_path: &Path, metadata: &std::fs::Metadata) -> u64 {
        metadata.len()
    }
}

#[cfg(unix)]
mod platform {
    use super::Summary;
    use crate::background::CancellationToken;
    use std::{
        collections::HashSet,
        os::unix::fs::MetadataExt,
        path::{Path, PathBuf},
        sync::Mutex,
    };

    pub(super) struct Lister {
        device: u64,
        /// Files with several names count once, like `du`.
        links: Mutex<HashSet<(u64, u64)>>,
    }

    impl Lister {
        pub(super) fn new(_root: &Path, metadata: &std::fs::Metadata) -> std::io::Result<Self> {
            Ok(Self {
                device: metadata.dev(),
                links: Mutex::default(),
            })
        }
        pub(super) fn start_path(&self, root: &Path) -> PathBuf {
            root.to_owned()
        }
        pub(super) fn list(
            &self,
            directory: &Path,
            local: &mut Summary,
            found: &mut Vec<PathBuf>,
            cancel: &CancellationToken,
        ) {
            let Ok(entries) = std::fs::read_dir(directory) else {
                local.unreadable += 1;
                return;
            };
            for entry in entries.flatten() {
                if cancel.is_cancelled() {
                    return;
                }
                // lstat relative to the open directory; links are not followed.
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                let allocated = metadata.blocks().saturating_mul(512);
                if metadata.is_dir() {
                    if metadata.dev() != self.device {
                        local.skipped += 1;
                    } else {
                        local.folders += 1;
                        local.allocated += allocated;
                        found.push(entry.path());
                    }
                    continue;
                }
                if metadata.nlink() > 1
                    && !self
                        .links
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert((metadata.dev(), metadata.ino()))
                {
                    continue;
                }
                local.files += 1;
                local.bytes += metadata.len();
                local.allocated += allocated;
            }
        }
    }

    pub(super) fn allocated(_path: &Path, metadata: &std::fs::Metadata) -> u64 {
        metadata.blocks().saturating_mul(512)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Complete,
    Cancelled,
    Failed(String),
}

/// What a breakdown row does when chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    /// Scan the folder above this one.
    Parent,
    Entry(Entry),
}

/// The scan the Folder Size tab shows, and the tab's own view state.
pub(crate) struct FolderSize {
    pub progress: Arc<Progress>,
    pub cancel: CancellationToken,
    pub target: PathBuf,
    pub label: String,
    pub started: Instant,
    /// How long the scan took and how it ended.
    pub finished: Option<(Duration, Outcome)>,
    pub last_draw: Instant,
    pub selected: usize,
    pub scroll: usize,
    /// Rows the last frame could show, for paging and keeping the
    /// selection visible.
    pub visible_rows: usize,
    pub area: Option<ratatui::layout::Rect>,
    pub hits: Vec<(ratatui::layout::Rect, Hit)>,
    /// The row clicked last and when, to recognise a double click.
    pub last_click: Option<(usize, Instant)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
    Row(usize),
    Rescan,
    Cancel,
}

impl Drop for FolderSize {
    fn drop(&mut self) {
        if self.finished.is_none() {
            self.cancel.cancel();
        }
    }
}

impl FolderSize {
    pub(crate) fn running(&self) -> bool {
        self.finished.is_none() && !self.cancel.is_cancelled()
    }
    pub(crate) fn next_wait(&self) -> Option<Duration> {
        self.running()
            .then(|| REDRAW_INTERVAL.saturating_sub(self.last_draw.elapsed()))
    }
}

/// "1.2 GB (1,234,567,890 bytes)" for the total line.
pub(crate) fn format_total(bytes: u64) -> String {
    let size = crate::ui_folder_browser::format_size(bytes);
    if bytes < 1024 {
        size
    } else {
        format!("{size} ({} bytes)", group(bytes))
    }
}

pub(crate) fn group(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

pub(crate) fn describe_counts(summary: &Summary) -> String {
    let plural = |count: u64, one: &str, many: &str| {
        format!("{} {}", group(count), if count == 1 { one } else { many })
    };
    format!(
        "{} · {}",
        plural(summary.files, "file", "files"),
        plural(summary.folders, "folder", "folders")
    )
}

impl crate::app::App {
    pub(crate) fn start_folder_size(&mut self, target: PathBuf) {
        let label = self
            .remote_workspace
            .as_ref()
            .and_then(|remote| remote.context_path(&target).ok())
            .unwrap_or_else(|| target.display().to_string());
        let progress = Arc::new(Progress::default());
        let worker_progress = Arc::clone(&progress);
        let sender = self.background.sender.clone();
        let remote = self.remote_workspace.clone();
        let worker_target = target.clone();
        let cancel = self
            .background
            .spawn_cancellable("folder-size", move |cancel| {
                let result = match remote {
                    Some(remote) => remote.folder_size(&worker_target, &cancel, |report| {
                        worker_progress.store(report)
                    }),
                    None => scan(&worker_target, &cancel, &worker_progress),
                }
                .map_err(|error| error.to_string());
                let _ = sender
                    .send(crate::background::BackgroundResult::FolderSizeDone { cancel, result });
            });
        // Replacing an older scan cancels it.
        self.folder_size = Some(FolderSize {
            progress,
            cancel,
            target,
            label,
            started: Instant::now(),
            finished: None,
            last_draw: Instant::now(),
            selected: 0,
            scroll: 0,
            visible_rows: 0,
            area: None,
            hits: Vec::new(),
            last_click: None,
        });
        self.open_view_tab(crate::app::TabKind::FolderSize);
        self.status_message = "Calculating folder size…".into();
    }

    pub(crate) fn folder_size_tab_active(&self) -> bool {
        self.folder_size.is_some()
            && self
                .tabs
                .get(self.active_tab)
                .is_some_and(|tab| tab.kind == crate::app::TabKind::FolderSize)
    }

    pub(crate) fn folder_size_title(&self) -> String {
        let name = self.folder_size.as_ref().map_or_else(String::new, |scan| {
            scan.target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| scan.label.clone())
        });
        format!("Size: {name}")
    }

    /// The folder above the scanned one, when it can be scanned too. A remote
    /// workspace keeps to its own root.
    pub(crate) fn folder_size_parent(&self) -> Option<PathBuf> {
        let scan = self.folder_size.as_ref()?;
        let parent = scan.target.parent()?;
        match &self.remote_workspace {
            Some(remote) => (scan.target != remote.view_root
                && parent.starts_with(&remote.view_root))
            .then(|| parent.to_owned()),
            None => Some(parent.to_owned()),
        }
    }

    /// The rows the tab lists: the parent first when there is one.
    pub(crate) fn folder_size_rows(&self) -> Vec<Row> {
        let Some(scan) = &self.folder_size else {
            return Vec::new();
        };
        self.folder_size_parent()
            .map(|_| Row::Parent)
            .into_iter()
            .chain(scan.progress.report().entries.into_iter().map(Row::Entry))
            .collect()
    }

    /// Scan into a subfolder, or up to the parent. Other rows do nothing.
    pub(crate) fn open_folder_size_row(&mut self, index: usize) {
        let Some(scan) = &self.folder_size else {
            return;
        };
        let target = match self.folder_size_rows().into_iter().nth(index) {
            Some(Row::Parent) => self.folder_size_parent(),
            Some(Row::Entry(Entry {
                kind: EntryKind::Folder,
                name,
                ..
            })) => Some(scan.target.join(name)),
            _ => None,
        };
        if let Some(target) = target {
            self.start_folder_size(target);
        }
    }

    pub(crate) fn rescan_folder_size(&mut self) {
        if let Some(target) = self.folder_size.as_ref().map(|scan| scan.target.clone()) {
            self.start_folder_size(target);
        }
    }

    pub(crate) fn cancel_folder_size(&mut self) {
        if let Some(scan) = self.folder_size.as_mut().filter(|scan| scan.running()) {
            scan.cancel.cancel();
            // The worker may be inside one slow directory listing; the tab
            // reports the cancellation at once and drops the late result.
            scan.finished = Some((scan.started.elapsed(), Outcome::Cancelled));
            self.status_message = "Folder size calculation cancelled".into();
        }
    }

    pub(crate) fn finish_folder_size(
        &mut self,
        cancel: &CancellationToken,
        result: Result<Report, String>,
    ) -> bool {
        let Some(scan) = self
            .folder_size
            .as_mut()
            .filter(|scan| scan.cancel.same_task(cancel) && scan.finished.is_none())
        else {
            return false;
        };
        let outcome = match result {
            Ok(report) => {
                self.status_message = format!(
                    "{}: {}",
                    scan.label,
                    crate::ui_folder_browser::format_size(report.total.bytes)
                );
                scan.progress.store(report);
                Outcome::Complete
            }
            Err(error) => {
                self.status_message = format!("Folder size failed: {error}");
                Outcome::Failed(error)
            }
        };
        scan.finished = Some((scan.started.elapsed(), outcome));
        true
    }

    pub(crate) fn update_folder_size_timer(&mut self) -> bool {
        self.terminal_has_focus
            && self.folder_size_tab_active()
            && self
                .folder_size
                .as_ref()
                .is_some_and(|scan| scan.running() && scan.last_draw.elapsed() >= REDRAW_INTERVAL)
    }
}

#[cfg(test)]
#[path = "folder_size_tests.rs"]
mod tests;
