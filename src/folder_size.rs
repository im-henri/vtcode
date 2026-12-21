//! Total disk usage of a folder tree. Only the sums are kept, never a list of
//! files, so the scan is a parallel directory enumeration that adds counters.
//! It does not follow links or junctions, and on Unix it stays on the folder's
//! own filesystem (like `du -x`), so the total cannot count anything twice.
use crate::background::CancellationToken;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// How often the card redraws its running totals.
pub(crate) const REDRAW_INTERVAL: Duration = Duration::from_millis(150);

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

/// Running totals, readable while the scan is going.
#[derive(Default)]
pub(crate) struct Counters {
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
    /// Replace the totals, for progress that arrives from a remote server.
    pub(crate) fn store(&self, summary: &Summary) {
        self.bytes.store(summary.bytes, Ordering::Relaxed);
        self.allocated.store(summary.allocated, Ordering::Relaxed);
        self.files.store(summary.files, Ordering::Relaxed);
        self.folders.store(summary.folders, Ordering::Relaxed);
        self.unreadable.store(summary.unreadable, Ordering::Relaxed);
        self.skipped.store(summary.skipped, Ordering::Relaxed);
    }
    pub(crate) fn snapshot(&self) -> Summary {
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

struct Queue {
    /// Folders waiting to be listed, and how many workers are listing one.
    state: Mutex<(Vec<PathBuf>, usize)>,
    ready: Condvar,
}

/// Sum the sizes under `root`. `counters` holds the running totals; the
/// returned summary is the final one. A cancelled scan returns `Interrupted`.
pub(crate) fn scan(
    root: &Path,
    cancel: &CancellationToken,
    counters: &Counters,
) -> io::Result<Summary> {
    let root = std::path::absolute(root)?;
    let metadata = std::fs::metadata(&root)?;
    if !metadata.is_dir() {
        let file = Summary {
            bytes: metadata.len(),
            allocated: platform::allocated(&root, &metadata),
            files: 1,
            ..Summary::default()
        };
        counters.add(&file);
        return Ok(file);
    }
    let lister = platform::Lister::new(&root, &metadata)?;
    let queue = Queue {
        state: Mutex::new((vec![lister.start_path(&root)], 0)),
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
                .spawn_scoped(scope, move || work(queue, lister, cancel, counters))
                .expect("failed to spawn folder size worker");
        }
    });
    if cancel.is_cancelled() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Folder size calculation cancelled",
        ));
    }
    Ok(counters.snapshot())
}

fn work(queue: &Queue, lister: &platform::Lister, cancel: &CancellationToken, counters: &Counters) {
    let mut found = Vec::new();
    loop {
        let directory = {
            let mut state = queue.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if cancel.is_cancelled() {
                    queue.ready.notify_all();
                    return;
                }
                if let Some(directory) = state.0.pop() {
                    state.1 += 1;
                    break directory;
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
        counters.add(&local);
        let mut state = queue.state.lock().unwrap_or_else(|e| e.into_inner());
        state.1 -= 1;
        let more = !found.is_empty();
        state.0.append(&mut found);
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

/// The scan the Explorer shows: running totals and the final result.
pub(crate) struct FolderSize {
    pub counters: Arc<Counters>,
    pub cancel: CancellationToken,
    pub label: String,
    pub started: Instant,
    /// How long the scan took and how it ended; the totals are in `counters`.
    pub finished: Option<(Duration, Outcome)>,
    pub last_draw: Instant,
    pub area: Option<ratatui::layout::Rect>,
    pub button: Option<ratatui::layout::Rect>,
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

/// "1.2 GB (1,234,567,890 bytes)" for the result line.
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
        let counters = Arc::new(Counters::default());
        let worker_counters = Arc::clone(&counters);
        let sender = self.background.sender.clone();
        let remote = self.remote_workspace.clone();
        let cancel = self
            .background
            .spawn_cancellable("folder-size", move |cancel| {
                let result = match remote {
                    Some(remote) => remote.folder_size(&target, &cancel, |progress| {
                        worker_counters.store(&progress)
                    }),
                    None => scan(&target, &cancel, &worker_counters),
                }
                .map_err(|error| error.to_string());
                let _ = sender
                    .send(crate::background::BackgroundResult::FolderSizeDone { cancel, result });
            });
        // Replacing an older card cancels its scan.
        self.folder_size = Some(FolderSize {
            counters,
            cancel,
            label,
            started: Instant::now(),
            finished: None,
            last_draw: Instant::now(),
            area: None,
            button: None,
        });
        self.status_message = "Calculating folder size…".into();
    }

    pub(crate) fn cancel_folder_size(&mut self) {
        if let Some(scan) = self.folder_size.as_mut().filter(|scan| scan.running()) {
            scan.cancel.cancel();
            // The worker may be inside one slow directory listing; the card
            // reports the cancellation at once and drops the late result.
            scan.finished = Some((scan.started.elapsed(), Outcome::Cancelled));
            self.status_message = "Folder size calculation cancelled".into();
        }
    }

    pub(crate) fn close_folder_size(&mut self) {
        self.folder_size = None;
    }

    pub(crate) fn finish_folder_size(
        &mut self,
        cancel: &CancellationToken,
        result: Result<Summary, String>,
    ) -> bool {
        let Some(scan) = self
            .folder_size
            .as_mut()
            .filter(|scan| scan.cancel.same_task(cancel) && scan.finished.is_none())
        else {
            return false;
        };
        let outcome = match result {
            Ok(summary) => {
                scan.counters.store(&summary);
                self.status_message = format!(
                    "{}: {}",
                    scan.label,
                    crate::ui_folder_browser::format_size(summary.bytes)
                );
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
            && self
                .folder_size
                .as_ref()
                .is_some_and(|scan| scan.running() && scan.last_draw.elapsed() >= REDRAW_INTERVAL)
    }
}

#[cfg(test)]
#[path = "folder_size_tests.rs"]
mod tests;
