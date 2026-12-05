//! Update VTCode from its signed GitHub releases.
//!
//! Checking is automatic, but nothing downloads until the user asks for it.
//! A finished download is put in place by "Restart to Update", or on a normal
//! exit when no other window from this install is open. See docs/updates.md.
pub(crate) mod apply;
pub(crate) mod manifest;
pub(crate) mod source;
pub(crate) mod store;

use crate::{background::UiWake, install};
use manifest::Release;
use source::Source;
use std::{
    ffi::OsString,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use store::{State, Store};

pub(crate) const RELEASES_URL: &str = "https://github.com/im-henri/vtcode/releases";
/// Seconds. The first check waits so it never competes with opening.
const STARTUP_DELAY: u64 = 30;
const CHECK_INTERVAL: u64 = 12 * 60 * 60;
const RETRY_INTERVAL: u64 = 60 * 60;
/// How long a new version must run before it counts as working.
const HEALTHY_AFTER: Duration = Duration::from_secs(10);
/// A check can finish almost at once. Show that it ran, even if the result
/// is the same as last time.
const CHECKING_SHOWN: Duration = Duration::from_millis(800);
const WITHDRAWN: &str = "The newest release was withdrawn. There is nothing to update to.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Mode {
    /// Check now and then, and say when there is an update.
    #[default]
    Notify,
    /// Only check when asked.
    Manual,
    None,
}

impl Mode {
    pub(crate) const ALL: [Self; 3] = [Self::Notify, Self::Manual, Self::None];

    pub(crate) fn setting_value(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::Manual => "manual",
            Self::None => "none",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Notify => "Notify",
            Self::Manual => "Manual",
            Self::None => "None",
        }
    }

    pub(crate) fn next(self) -> Self {
        match self {
            Self::Notify => Self::Manual,
            Self::Manual => Self::None,
            Self::None => Self::Notify,
        }
    }

    pub(crate) fn parse(value: &str) -> Self {
        match value {
            "manual" => Self::Manual,
            "none" => Self::None,
            _ => Self::Notify,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Phase {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading {
        percent: u8,
    },
    /// Waiting for the download to stop.
    Cancelling,
    Preparing,
    /// Restarting starts another version: the prepared one, or one that
    /// another window already put in place.
    Ready,
    Failed(String),
}

impl Phase {
    pub(crate) fn busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading { .. } | Self::Cancelling | Self::Preparing
        )
    }
}

/// What the UI shows. It belongs to the process: folders come and go.
#[derive(Debug, Clone, Default)]
pub(crate) struct Status {
    pub phase: Phase,
    /// The release on offer, downloaded or not.
    pub release: Option<Release>,
    /// Show a notice for this phase, not just the status bar item.
    pub announce: bool,
    /// Something to tell the user once, such as a rollback.
    pub message: Option<String>,
}

impl Status {
    pub(crate) fn version(&self) -> &str {
        self.release
            .as_ref()
            .map_or("", |release| release.version.as_str())
    }

    pub(crate) fn changes_remote_protocol(&self) -> bool {
        self.release
            .as_ref()
            .is_some_and(|release| release.remote_protocol != crate::remote::VERSION)
    }
}

static GENERATION: AtomicU64 = AtomicU64::new(0);
static NEXT_CHECK: AtomicU64 = AtomicU64::new(u64::MAX);
static WAKE: OnceLock<UiWake> = OnceLock::new();
static LAUNCH_ARGS: OnceLock<Vec<OsString>> = OnceLock::new();

#[cfg(not(test))]
fn with_status<T>(action: impl FnOnce(&mut Status) -> T) -> T {
    static STATUS: Mutex<Option<Status>> = Mutex::new(None);
    let mut status = STATUS.lock().unwrap_or_else(|error| error.into_inner());
    action(status.get_or_insert_default())
}

/// Tests run side by side, so each thread has its own process state.
#[cfg(test)]
fn with_status<T>(action: impl FnOnce(&mut Status) -> T) -> T {
    thread_local! {
        static STATUS: Mutex<Status> = Mutex::default();
    }
    STATUS.with(|status| action(&mut status.lock().unwrap()))
}

pub(crate) fn status() -> Status {
    with_status(|status| status.clone())
}

pub(crate) fn phase() -> Phase {
    with_status(|status| status.phase.clone())
}

/// The status, with everything that is shown only once taken out of it.
pub(crate) fn take_announcement() -> Status {
    with_status(|status| {
        let current = status.clone();
        status.announce = false;
        status.message = None;
        current
    })
}

/// Changes whenever the status does. Cheap enough for every event.
pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

pub(crate) fn edit_status(edit: impl FnOnce(&mut Status)) {
    with_status(edit);
    GENERATION.fetch_add(1, Ordering::Release);
    if let Some(wake) = WAKE.get() {
        wake.notify();
    }
}

pub(crate) fn set_launch_args(args: Vec<OsString>) {
    let _ = LAUNCH_ARGS.set(args); // Error OK: set once, at startup
}

pub(crate) fn launch_args() -> Vec<OsString> {
    LAUNCH_ARGS.get().cloned().unwrap_or_default()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

pub(crate) fn is_newer(release: &Release, version: &str) -> bool {
    release
        .semantic_version()
        .zip(semver::Version::parse(version).ok())
        .is_some_and(|(release, version)| release > version)
}

/// A time in the future means the clock was wrong, so check again.
fn is_due(checked: u64, now: u64) -> bool {
    checked > now || now - checked >= CHECK_INTERVAL
}

fn spawn(name: &str, task: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _priority = crate::worker_priority::CompletionPriority::new();
            task();
        })
        .is_ok()
}

/// Keep the running build available for helpers, including during slow startup.
pub(crate) fn hold_in_background() {
    if install::is_release() {
        spawn("update-lock", || {
            let store = Store::current();
            if let Err(error) = store.hold(install::VERSION) {
                log_warn!("could not mark this version as running: {error}");
                return;
            }
            // Startup still needs the update lock to register a trial attempt.
            if !apply::backup_pending(&store)
                && let Ok(_lock) = store.lock(Duration::ZERO)
            {
                store.clean_up();
            }
        });
    }
}

/// A headless server confirms startup after it is ready to handle requests.
pub(crate) fn headless_ready() {
    if !cfg!(test) && install::is_release() {
        let store = Store::current();
        if apply::backup_pending(&store) {
            spawn("update-health", move || {
                std::thread::sleep(HEALTHY_AFTER);
                apply::finish_trial(&store);
            });
        }
    }
}

/// A replaced process no longer needs its executable to start helpers.
pub(crate) fn finish_on_exit(store: &Store) {
    apply::finish_trial(store);
    store.release_hold();
    if install::was_replaced()
        && let Ok(_lock) = store.lock(Duration::ZERO)
    {
        store.clean_up();
    }
}

/// Show what is already known, and plan the first check. No network access.
pub(crate) fn start(wake: UiWake) {
    if cfg!(test) || !install::is_release() || WAKE.set(wake).is_err() {
        return;
    }
    spawn("update-start", || {
        let store = Store::current();
        let state = store.read();
        if let Some(message) = state.message.clone() {
            let _ = store.update(|state| state.message = None); // Error OK: shown again
            edit_status(|status| status.message = Some(message));
        }
        let source = Source::new();
        if !source.keys.is_empty() && apply::disabled(&store.install).is_none() {
            publish(&store, &state, &source, false);
            let first = now() + STARTUP_DELAY;
            let next = if is_due(state.checked, first) {
                first
            } else {
                first.max(state.checked + CHECK_INTERVAL)
            };
            NEXT_CHECK.store(next, Ordering::Release);
        }
        std::thread::sleep(HEALTHY_AFTER);
        apply::finish_trial(&store);
    });
}

/// Called for UI activity, so an idle editor never wakes up for a check.
pub(crate) fn poll(mode: Mode) {
    if mode == Mode::Notify
        && NEXT_CHECK.load(Ordering::Acquire) != u64::MAX
        && now() >= NEXT_CHECK.load(Ordering::Acquire)
    {
        NEXT_CHECK.store(now() + RETRY_INTERVAL, Ordering::Release);
        if !phase().busy() {
            check(false);
        }
    }
}

/// `asked` checks show their progress and result; others stay quiet unless
/// there is something new.
pub(crate) fn check(asked: bool) {
    if asked {
        edit_status(|status| {
            status.phase = Phase::Checking;
            status.announce = true;
        });
    }
    let started = spawn("update-check", move || {
        let begun = Instant::now();
        let store = Store::current();
        let source = Source::new();
        let result = if asked {
            apply::check_install(&store.install, &source.keys)
                .and_then(|()| fetch(&store, &source).map(drop))
        } else {
            let state = store.read();
            if is_due(state.checked, now()) {
                fetch(&store, &source).map(drop)
            } else {
                Ok(()) // Another window just checked.
            }
        };
        if asked {
            std::thread::sleep(CHECKING_SHOWN.saturating_sub(begun.elapsed()));
        }
        match result {
            Ok(()) => {
                NEXT_CHECK.store(now() + CHECK_INTERVAL, Ordering::Release);
                // A download can start while a quiet check is running.
                if asked || !phase().busy() {
                    publish(&store, &store.read(), &source, asked);
                }
            }
            Err(error) if asked => fail(error),
            Err(_) => {} // Tried again after RETRY_INTERVAL.
        }
    });
    if !started && asked {
        fail("Could not start the update check".into());
    }
}

fn fail(error: String) {
    edit_status(|status| {
        status.phase = Phase::Failed(error);
        status.announce = true;
    });
}

/// Get the latest release and record it. `Ok(None)` means it is older than
/// one seen before: it was withdrawn, or an old file is being replayed.
fn fetch(store: &Store, source: &Source) -> Result<Option<Release>, String> {
    let (release, bytes) = source.latest()?;
    let signed = String::from_utf8(bytes).map_err(|error| error.to_string())?;
    let version = release.version.clone();
    let mut accepted = false;
    store
        .update(|state| accepted = record(state, &release, signed))
        .map_err(source::write_error)?;
    // A withdrawn or replaced version must not be installed on exit.
    if store.read().ready.as_deref() != Some(&version)
        && let Ok(_lock) = store.lock(Duration::ZERO)
    {
        store.clean_up();
    }
    Ok(accepted.then_some(release))
}

fn record(state: &mut State, release: &Release, signed: String) -> bool {
    state.checked = now();
    if state.ready.as_deref() != Some(&release.version) {
        state.ready = None;
        state.ready_release = None;
    }
    let replayed = state
        .newest
        .as_deref()
        .is_some_and(|newest| release.version != newest && !is_newer(release, newest));
    if replayed {
        state.release = None;
        return false;
    }
    state.newest = Some(release.version.clone());
    state.release = Some(signed);
    true
}

/// The release this install could update to. Verifies the saved bytes.
fn offer(state: &State, source: &Source) -> Option<Release> {
    let release = manifest::verify(state.release.as_ref()?.as_bytes(), &source.keys).ok()?;
    let target = install::package_target()?;
    (is_newer(&release, install::VERSION) && release.packages.contains_key(&target))
        .then_some(release)
}

fn publish(store: &Store, state: &State, source: &Source, asked: bool) {
    let release = offer(state, source);
    let staged = state
        .ready
        .as_ref()
        .is_some_and(|ready| store.staged(ready).is_file());
    let phase = if install::was_replaced() || (staged && release.is_some()) {
        Phase::Ready
    } else if release.is_some() {
        Phase::Available
    } else {
        Phase::UpToDate
    };
    let version = release.as_ref().map(|release| release.version.clone());
    // Announce each version once, and one that was rolled back only if asked.
    let is_new = phase == Phase::Available
        && state.announced != version
        && !version
            .as_ref()
            .is_some_and(|version| state.skipped.contains(version));
    if is_new {
        let _ = store.update(|state| state.announced = version); // Error OK: shown again
    }
    edit_status(|status| {
        status.phase = phase;
        status.release = release;
        status.announce = asked || is_new;
    });
}

/// Only call this when the user asked for the download.
pub(crate) fn download() {
    if phase().busy() {
        return;
    }
    edit_status(|status| {
        status.phase = Phase::Downloading { percent: 0 };
        status.announce = true;
    });
    let started = spawn("update-download", || {
        let store = Store::current();
        let source = Source::new();
        let mut shown = 0;
        let result = apply::check_install(&store.install, &source.keys)
            .and_then(|()| {
                offer(&store.read(), &source)
                    .ok_or_else(|| "The update is no longer available. Check again.".into())
            })
            .and_then(|release| {
                prepare(&store, &source, &release, &mut |step| {
                    if step != Step::Percent(shown) {
                        if let Step::Percent(percent) = step {
                            shown = percent;
                        }
                        edit_status(|status| show_step(status, step));
                    }
                    phase() != Phase::Cancelling
                })
            });
        match result {
            Ok(()) => edit_status(|status| {
                status.phase = Phase::Ready;
                status.announce = true;
            }),
            Err(_) if phase() == Phase::Cancelling => edit_status(|status| {
                status.phase = Phase::Available;
                status.announce = true;
            }),
            Err(error) => fail(error),
        }
    });
    if !started {
        fail("Could not start the download".into());
    }
}

/// Once the download is complete, it is too late to cancel.
pub(crate) fn cancel_download() {
    edit_status(|status| {
        if matches!(status.phase, Phase::Downloading { .. }) {
            status.phase = Phase::Cancelling;
            status.announce = true;
        }
    });
}

/// Progress can arrive just after the user cancels. Keep the cancellation.
fn show_step(status: &mut Status, step: Step) {
    if status.phase != Phase::Cancelling {
        status.phase = match step {
            Step::Percent(percent) => Phase::Downloading { percent },
            Step::Preparing => Phase::Preparing,
        };
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Percent(u8),
    Preparing,
}

/// Download, verify and test a release. The running version is unaffected.
fn prepare(
    store: &Store,
    source: &Source,
    release: &Release,
    progress: &mut dyn FnMut(Step) -> bool,
) -> Result<(), String> {
    let _lock = store.lock(Duration::from_secs(1))?;
    let target = install::package_target().unwrap_or_default();
    let package = release
        .packages
        .get(&target)
        .ok_or("This release has no download for this system")?;
    let signed = store
        .read()
        .release
        .ok_or("The update is no longer available. Check again.")?;
    let path = store.download(&package.archive);
    source.download(release, package, &path, &mut |received| {
        progress(Step::Percent((received * 100 / package.size) as u8))
    })?;
    if !progress(Step::Preparing) {
        return Err(source::CANCELLED.into());
    }
    let staged = apply::stage(store, release, &target, package, &path);
    // Verified archives always unpack the same way, so keeping one that
    // failed would not help either.
    let _ = std::fs::remove_file(&path); // Error OK: cleaned up later
    staged?;
    store
        .update(|state| {
            state.ready = Some(release.version.clone());
            state.ready_release = Some(signed);
        })
        .map(drop)
        .map_err(source::write_error)
}

/// Finish an update that the user already downloaded. Windows that stay open
/// and servers with another protocol would be affected without warning, so
/// those cases wait for "Restart to Update".
pub(crate) fn install_on_exit(store: &Store) {
    if !install::is_release() {
        return;
    }
    let state = store.read();
    let source = Source::new();
    let safe = state
        .ready_release
        .as_ref()
        .and_then(|signed| manifest::verify(signed.as_bytes(), &source.keys).ok())
        .is_some_and(|release| release.remote_protocol == crate::remote::VERSION)
        && !apply::is_network(&store.install);
    if !safe {
        return;
    }
    if let Some(_alone) = store.no_other_process()
        && let Err(error) = apply::install_ready(store, &source.keys)
    {
        eprintln!("VTCode could not finish updating: {error}");
    }
}

/// `vtcode --update`
pub(crate) fn run_cli() -> Result<(), String> {
    use std::io::{IsTerminal, Write};
    let store = Store::current();
    let source = Source::new();
    apply::check_install(&store.install, &source.keys)?;
    println!("Checking for updates...");
    let Some(release) = fetch(&store, &source)? else {
        println!("{WITHDRAWN}");
        return Ok(());
    };
    if !is_newer(&release, install::VERSION) {
        println!("VTCode {} is up to date.", install::VERSION);
        return Ok(());
    }
    let state = store.read();
    let is_ready = state.ready.as_deref() == Some(&release.version)
        && store.staged(&release.version).is_file();
    if !is_ready {
        let interactive = std::io::stdout().is_terminal();
        println!("Downloading VTCode {}...", release.version);
        prepare(&store, &source, &release, &mut |step| {
            if interactive {
                match step {
                    Step::Percent(percent) => print!("\r{percent:3}%"),
                    Step::Preparing => println!("\r100%\nChecking that it starts here..."),
                }
                let _ = std::io::stdout().flush(); // Error OK: only progress
            }
            true
        })?;
    }
    apply::install_ready(&store, &source.keys)?;
    println!(
        "Updated VTCode {} to {}. Restart open windows to use it.",
        install::VERSION,
        release.version
    );
    if release.remote_protocol != crate::remote::VERSION {
        println!(
            "This version changes the remote protocol ({} to {}). Update both ends of your SSH connections.",
            crate::remote::VERSION,
            release.remote_protocol
        );
    }
    Ok(())
}

/// `vtcode --install-over EXECUTABLE MANIFEST ARCHIVE`, run from an unpacked
/// release on a server. The client already checked the release; this checks
/// it again with this build's keys.
pub(crate) fn install_over_cli(
    executable: &std::path::Path,
    manifest: &std::path::Path,
    archive: &std::path::Path,
) -> Result<String, String> {
    use std::io::Read;
    let mut signed = Vec::new();
    std::fs::File::open(manifest)
        .and_then(|file| file.take(manifest::MAX_BYTES + 1).read_to_end(&mut signed))
        .map_err(|error| format!("Cannot read the release information: {error}"))?;
    apply::install_over(executable, &signed, archive, &Source::new().keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: &str = "x86_64-pc-windows-msvc";

    #[test]
    fn versions_compare_by_number_and_only_newer_ones_are_offered() {
        let newer = |release: &str, current: &str| {
            is_newer(&manifest::tests::release(release, TARGET), current)
        };
        assert!(newer("0.10.0", "0.9.1"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(!newer("0.9.1", "0.9.1"));
        assert!(!newer("0.9.0", "0.9.1"));
        assert!(!newer("damaged", "0.9.1"));
        assert!(!newer("1.0.0", "damaged"));
    }

    #[test]
    fn checks_are_spaced_out_but_recover_from_a_wrong_clock() {
        let now = 1_000_000;
        assert!(is_due(0, now));
        assert!(is_due(now - CHECK_INTERVAL, now));
        assert!(!is_due(now - CHECK_INTERVAL + 1, now));
        assert!(!is_due(now, now));
        assert!(is_due(now + 1, now));
    }

    #[test]
    fn a_withdrawn_or_replayed_release_drops_the_prepared_update() {
        let release = |version| manifest::tests::release(version, TARGET);
        let mut state = State {
            ready: Some("2.0.0".into()),
            ready_release: Some("signed 2.0.0".into()),
            ..Default::default()
        };
        assert!(record(&mut state, &release("2.0.0"), "signed 2.0.0".into()));
        assert_eq!(state.ready.as_deref(), Some("2.0.0"));

        assert!(!record(
            &mut state,
            &release("1.9.0"),
            "signed 1.9.0".into()
        ));
        assert_eq!(state.ready, None);
        assert_eq!(state.ready_release, None);
        assert_eq!(state.release, None);
        assert_eq!(state.newest.as_deref(), Some("2.0.0"));

        // The same version can be offered again, and a fix replaces it.
        assert!(record(&mut state, &release("2.0.0"), "signed 2.0.0".into()));
        state.ready = Some("2.0.0".into());
        assert!(record(&mut state, &release("2.0.1"), "signed 2.0.1".into()));
        assert_eq!(state.ready, None);
        assert_eq!(state.newest.as_deref(), Some("2.0.1"));
    }

    #[test]
    fn cancelling_wins_over_late_progress_but_not_over_a_complete_download() {
        edit_status(|status| status.phase = Phase::Downloading { percent: 99 });
        cancel_download();
        for step in [Step::Percent(100), Step::Preparing] {
            edit_status(|status| show_step(status, step));
            assert_eq!(phase(), Phase::Cancelling);
        }
        assert!(phase().busy());

        edit_status(|status| status.phase = Phase::Preparing);
        cancel_download();
        assert_eq!(phase(), Phase::Preparing);
    }

    #[test]
    fn unknown_modes_keep_notifications() {
        assert_eq!(Mode::parse("manual"), Mode::Manual);
        assert_eq!(Mode::parse("none"), Mode::None);
        for value in ["notify", "", "default", "a newer mode"] {
            assert_eq!(Mode::parse(value), Mode::Notify);
        }
    }
}
