//! Marketplace listings, update checks and one-click installs for the Extensions sidebar.
use crate::app::App;
use crate::extension_catalog::{Catalog, Refresh};
use crate::extension_install::{ExtensionSource, InstalledExtension};
use rustc_hash::FxHashMap;
use std::time::Duration;

/// A startup check waits this long so it never competes with opening the window.
const STARTUP_DELAY: Duration = Duration::from_secs(30);
const INSTALL_BLOCKED: &str = "Save or close modified extension documents and wait for extension activity to finish, then retry.";

pub(crate) enum InstallState {
    Installing,
    Loading {
        generation: u64,
        packages: Vec<InstalledExtension>,
    },
    Failed(String),
}

impl InstallState {
    pub(crate) fn progress(&self, update: bool) -> Option<&'static str> {
        match self {
            Self::Installing => Some(if update {
                "Updating…"
            } else {
                "Installing…"
            }),
            Self::Loading { .. } => Some("Loading…"),
            Self::Failed(_) => None,
        }
    }
}

/// Sidebar state for marketplaces and updates.
#[derive(Default)]
pub(crate) struct CatalogState {
    pub catalog: Catalog,
    generation: u64,
    /// The newest request's generation, so a delayed launch check that a
    /// manual check has replaced skips its network pass.
    latest: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub refreshing: bool,
    /// The launch check (cache now, network later) has been queued.
    started: bool,
    /// The sidebar has been opened since launch.
    opened: bool,
    /// The first open is fetching the marketplace listings.
    pub listing: bool,
    /// A fetch has finished since launch, so its listings beat the disk cache's.
    fetched: bool,
    /// Install activity and the last failure for each repository.
    pub installs: FxHashMap<String, InstallState>,
}

impl CatalogState {
    /// Whether the sidebar must fetch listings: only when first opened, and
    /// only if no check has already loaded them or is doing so.
    fn begin_listing(&mut self) -> bool {
        if std::mem::replace(&mut self.opened, true) {
            return false;
        }
        let loaded = self.fetched && self.catalog.errors.is_empty();
        self.listing = !loaded && !self.refreshing;
        self.listing
    }

    /// Stores a result. Listings arrive independently of update checks, so
    /// neither may discard what the other one found.
    fn store(&mut self, generation: u64, mut catalog: Catalog) -> bool {
        match catalog.mode {
            Refresh::Listings => {
                self.listing = false;
                catalog.latest = std::mem::take(&mut self.catalog.latest);
            }
            _ if generation != self.generation => return false,
            Refresh::Cached if self.fetched => {
                self.catalog.latest = catalog.latest;
                return true;
            }
            Refresh::Cached => {}
            Refresh::Due | Refresh::Now => self.refreshing = false,
        }
        self.fetched |= catalog.mode != Refresh::Cached;
        self.catalog = catalog;
        true
    }
}

impl App {
    /// Installed extensions that came from a GitHub release, by repository link.
    fn release_installed_repositories(&self) -> Vec<String> {
        self.extension_views()
            .into_iter()
            .filter(|view| view.managed && !view.repository.is_empty())
            .map(|view| view.repository)
            .collect()
    }

    pub(crate) fn request_extension_catalog(&mut self, mode: Refresh) {
        self.request_extension_catalog_after(mode, None);
    }

    fn request_extension_catalog_after(&mut self, mode: Refresh, delay: Option<Duration>) {
        if cfg!(test) {
            return;
        }
        let state = &mut self.ext_catalog;
        state.generation = state.generation.wrapping_add(1);
        state.refreshing = mode != Refresh::Cached && delay.is_none();
        let generation = state.generation;
        state
            .latest
            .store(generation, std::sync::atomic::Ordering::Relaxed);
        let latest = state.latest.clone();
        let configured = self
            .settings_effective
            .extension_marketplaces
            .clone()
            .unwrap_or_default();
        let installed = self.release_installed_repositories();
        let sender = self.background.sender.clone();
        let spawned = std::thread::Builder::new()
            .name("extension-catalog".into())
            .spawn(move || {
                // Network checks are optional: yield to every editor worker.
                let _priority = crate::worker_priority::CompletionPriority::new();
                let client = crate::extension_catalog::LazyGitHub::default();
                let path = crate::extension_catalog::cache_path();
                if let Some(delay) = delay {
                    // Show what the cache already knows, then check later.
                    let catalog = crate::extension_catalog::refresh(
                        Refresh::Cached,
                        &configured,
                        &installed,
                        &path,
                        &client,
                    );
                    if sender
                        .send(crate::background::BackgroundResult::ExtensionCatalog {
                            generation,
                            catalog,
                        })
                        .is_err()
                    {
                        return;
                    }
                    std::thread::sleep(delay);
                    if latest.load(std::sync::atomic::Ordering::Relaxed) != generation {
                        return;
                    }
                }
                let catalog = crate::extension_catalog::refresh(
                    mode,
                    &configured,
                    &installed,
                    &path,
                    &client,
                );
                let _ = sender.send(crate::background::BackgroundResult::ExtensionCatalog {
                    generation,
                    catalog,
                });
            });
        if spawned.is_err() {
            self.ext_catalog.refreshing = false;
        }
    }

    /// Fetch what the marketplaces offer, without checking for updates. The
    /// user is looking at the list, so this neither waits nor lowers priority.
    fn request_extension_listings(&mut self) {
        let generation = self.ext_catalog.generation;
        let configured = self
            .settings_effective
            .extension_marketplaces
            .clone()
            .unwrap_or_default();
        let sender = self.background.sender.clone();
        let spawned = std::thread::Builder::new()
            .name("extension-listings".into())
            .spawn(move || {
                let catalog = crate::extension_catalog::refresh(
                    Refresh::Listings,
                    &configured,
                    &[],
                    &crate::extension_catalog::cache_path(),
                    &crate::extension_catalog::LazyGitHub::default(),
                );
                let _ = sender.send(crate::background::BackgroundResult::ExtensionCatalog {
                    generation,
                    catalog,
                });
            });
        if spawned.is_err() {
            self.ext_catalog.listing = false;
        }
    }

    /// The only automatic update check: once per launch, after the window has
    /// settled, on a low-priority thread. Release lookups are further limited
    /// to every 12 hours (`UPDATE_INTERVAL`); anything else waits for the
    /// user's "Check for Extension Updates".
    pub(crate) fn start_extension_catalog(&mut self) {
        if self.ext_catalog.started {
            return;
        }
        self.ext_catalog.started = true;
        self.request_extension_catalog_after(Refresh::Due, Some(STARTUP_DELAY));
    }

    /// Opening the Extensions sidebar for the first time since launch lists
    /// the marketplaces right away, with the cached catalog shown meanwhile.
    /// It also starts the launch check if extension discovery has not already
    /// done so (for example in an empty window). Later opens fetch nothing.
    pub(crate) fn ensure_extension_catalog(&mut self) {
        self.start_extension_catalog();
        if !cfg!(test) && self.ext_catalog.begin_listing() {
            self.request_extension_listings();
        }
    }

    pub(crate) fn finish_extension_catalog(&mut self, generation: u64, catalog: Catalog) {
        if self.ext_catalog.store(generation, catalog) {
            self.clamp_extensions_selection();
        }
    }

    /// Marketplace entries that are not installed, in index order.
    pub(crate) fn marketplace_listings(&self) -> Vec<crate::extension_catalog::Listing> {
        let views = self.extension_views();
        self.ext_catalog
            .catalog
            .listings
            .iter()
            .filter(|listing| {
                let key = listing.key();
                !views.iter().any(|view| {
                    view.id == listing.id
                        || crate::extension_catalog::repository_key(&view.repository).as_ref()
                            == Some(&key)
                })
            })
            .cloned()
            .collect()
    }

    /// The newer release an installed extension can update to.
    pub(crate) fn extension_update(
        &self,
        view: &crate::extension_manifest::ExtensionRecordView,
    ) -> Option<crate::extension_versions::ReleaseVersion> {
        if !view.managed {
            return None;
        }
        self.ext_catalog
            .catalog
            .update_for(&view.repository, &view.version)
            .cloned()
    }

    pub(crate) fn extension_install_state(&self, repository: &str) -> Option<&InstallState> {
        self.ext_catalog
            .installs
            .get(&crate::extension_catalog::repository_key(repository)?)
    }

    pub(crate) fn begin_extension_package_install(&mut self, key: &str) -> Result<(), String> {
        if self
            .ext_catalog
            .installs
            .get(key)
            .and_then(|state| state.progress(false))
            .is_some()
        {
            return Err("This extension is already being installed or loaded.".into());
        }
        if self.extension_manager.has_unsaved_documents() {
            return Err(INSTALL_BLOCKED.into());
        }
        if matches!(
            self.ext_catalog
                .installs
                .insert(key.into(), InstallState::Installing),
            Some(InstallState::Failed(_))
        ) {
            self.side_notice.remove("extension-install");
        }
        Ok(())
    }

    fn fail_extension_package_install(&mut self, key: String, error: String) {
        self.notify_error(format!("Extension installation failed for {key}. {error}"));
        self.ext_catalog
            .installs
            .insert(key, InstallState::Failed(error));
    }

    pub(crate) fn show_extension_install_error(&mut self, repository: &str) {
        let Some(InstallState::Failed(error)) = self.extension_install_state(repository) else {
            return;
        };
        self.side_notice.show_details(
            "extension-install",
            crate::ui_side_notice::Notice {
                title: "Extension installation",
                message: crate::ui_extensions::clean(error),
                level: crate::app::NotifyLevel::Error,
                actions: &[],
            },
        );
    }

    /// Install (or update to) the newest stable release, without a picker.
    pub(crate) fn install_latest_extension(&mut self, repository: &str) {
        let Ok(source) = ExtensionSource::parse(repository) else {
            self.notify_error(format!("Not a GitHub repository link: {repository}"));
            return;
        };
        let key = source.repository_key();
        if self
            .ext_catalog
            .installs
            .get(&key)
            .and_then(|state| state.progress(false))
            .is_some()
        {
            return;
        }
        if let Err(error) = self.begin_extension_package_install(&key) {
            self.fail_extension_package_install(key, error);
            return;
        }
        let root = crate::portable::data_dir().join("extensions");
        let sender = self.background.sender.clone();
        let activity = self.background.activity.start("Installing extension", None);
        let job_key = key.clone();
        if self
            .background
            .maintenance_sender()
            .send(Box::new(move || {
                let _activity = activity.running();
                let result = crate::extension_catalog::latest_release(&source)
                    .map_err(|error| format!("Could not check the latest release. {error}"))
                    .and_then(|version| {
                        crate::extension_install::install_version(&source, &version, &root)
                            .map_err(|error| format!("Could not install {}. {error}", version.name))
                    });
                let _ = sender.send(
                    crate::background::BackgroundResult::ExtensionQuickInstalled {
                        key: job_key,
                        result,
                    },
                );
            }))
            .is_err()
        {
            self.fail_extension_package_install(
                key,
                "Extension installer worker is unavailable.".into(),
            );
        }
    }

    pub(crate) fn finish_extension_package_install(
        &mut self,
        key: String,
        result: Result<Vec<InstalledExtension>, String>,
    ) {
        match result {
            Ok(packages) => {
                self.request_extension_scan();
                if self.bg_extension_scan_running {
                    self.ext_catalog.installs.insert(
                        key,
                        InstallState::Loading {
                            generation: self.extension_scan_generation,
                            packages,
                        },
                    );
                } else {
                    self.fail_extension_package_install(key, "Package saved to disk. VTCode could not start a scan. Refresh Extensions to load it.".into());
                }
            }
            Err(error) => self.fail_extension_package_install(key, error),
        }
    }

    /// Only a discovery snapshot requested after the package was written can
    /// confirm it. Older scans may legitimately still show the old version.
    pub(crate) fn finish_extension_install_scan(&mut self, generation: u64) -> bool {
        let ready: Vec<_> = self.ext_catalog.installs.iter().filter_map(|(key, state)| {
            matches!(state, InstallState::Loading { generation: requested, .. } if *requested <= generation)
                .then(|| key.clone())
        }).collect();
        for key in &ready {
            let Some(InstallState::Loading { packages, .. }) =
                self.ext_catalog.installs.remove(key)
            else {
                continue;
            };
            for package in packages {
                let record = self.extension_manager.records.iter().find(|record| {
                    record.manifest.id == package.id
                        && record.manifest.version == package.version
                        && self.extension_manager.is_managed(record)
                        && crate::extension_catalog::repository_key(&record.manifest.repository)
                            .as_ref()
                            == Some(key)
                });
                if let Some(record) = record {
                    let label = format!("{} {}", package.name, package.version);
                    if record.state == crate::extensions::ExtensionState::Error {
                        let error = record
                            .last_error
                            .as_deref()
                            .unwrap_or("See the extension’s Errors entry.");
                        self.notify_error(format!(
                            "Installed {label}, but activation failed. {error}"
                        ));
                    } else {
                        self.notify(format!("Installed {label}."));
                    }
                } else {
                    self.fail_extension_package_install(key.clone(), format!("{} {} was saved to disk but did not appear in Extensions. Refresh to rescan and check for another copy with the same extension ID.", package.name, package.version));
                }
            }
        }
        !ready.is_empty()
    }

    /// Uninstall an editor-installed extension. The first call only arms it
    /// (the button then asks to confirm); a second call for the same id deletes.
    pub(crate) fn uninstall_extension(&mut self, id: &str) {
        let views = self.extension_views();
        let Some(index) = views.iter().position(|view| view.id == id) else {
            return;
        };
        let view = &views[index];
        if self
            .extension_install_state(&view.repository)
            .and_then(|state| state.progress(false))
            .is_some()
        {
            self.notify_warn("Wait for the extension installation to finish before uninstalling.");
            return;
        }
        let Some(directory) = view.directory.as_ref().filter(|_| view.removable) else {
            self.notify_error(format!(
                "{} is not inside an extensions folder, so it cannot be uninstalled.",
                view.name
            ));
            return;
        };
        if self.ext_info.remove_armed.as_deref() != Some(id) {
            self.ext_info.remove_armed = Some(id.to_owned());
            self.notify_warn(format!(
                "Press again to permanently delete {} ({})",
                view.name,
                directory.display()
            ));
            return;
        }
        self.ext_info.remove_armed = None;
        let result = self.extension_manager.remove_extension(index);
        match result {
            Ok(message) => self.notify(message),
            Err(error) => self.notify_error(error),
        }
        self.refresh_palette_commands();
        self.refresh_open_extension_view_tabs();
        self.clamp_extensions_selection();
    }

    /// The install dropdown: pick any published version of this repository.
    pub(crate) fn choose_extension_version(&mut self, repository: &str) {
        self.open_extension_install_prompt();
        self.palette.query = repository.to_owned();
        self.palette.cursor = self.palette.query.chars().count();
        self.palette.selection_anchor = None;
        self.refresh_extension_versions();
    }

    pub(crate) fn update_all_extensions(&mut self) {
        let repositories: Vec<String> = self
            .extension_views()
            .iter()
            .filter(|view| self.extension_update(view).is_some())
            .map(|view| view.repository.clone())
            .collect();
        if repositories.is_empty() {
            self.notify("All extensions are up to date");
            return;
        }
        for repository in repositories {
            self.install_latest_extension(&repository);
        }
    }

    pub(crate) fn check_extension_updates(&mut self) {
        self.request_extension_catalog(Refresh::Now);
        self.notify("Checking extension marketplaces and updates…");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(mode: Refresh, names: &[&str], errors: &[&str]) -> Catalog {
        Catalog {
            listings: names
                .iter()
                .map(|name| crate::extension_catalog::Listing {
                    id: format!("test.{name}"),
                    name: (*name).into(),
                    description: String::new(),
                    repository: format!("https://github.com/test/{name}"),
                    marketplace: "Test".into(),
                    official: false,
                })
                .collect(),
            errors: errors.iter().map(|error| (*error).into()).collect(),
            mode,
            ..Catalog::default()
        }
    }

    #[test]
    fn only_the_first_open_lists_and_an_empty_cache_does_not_end_it() {
        let mut state = CatalogState::default();
        assert!(state.begin_listing());
        assert!(!state.begin_listing(), "drawing again starts nothing");

        // The launch check's empty cache arrives while the list is loading.
        assert!(state.store(0, catalog(Refresh::Cached, &[], &[])));
        assert!(state.listing);

        // Discovery queued a newer check; the listings still count.
        state.generation = 1;
        assert!(state.store(0, catalog(Refresh::Listings, &["hex"], &[])));
        assert!(!state.listing);
        assert_eq!(state.catalog.listings.len(), 1);

        // Nor does that check's older cache replace them.
        assert!(state.store(1, catalog(Refresh::Cached, &[], &[])));
        assert_eq!(state.catalog.listings.len(), 1);
        assert!(!state.begin_listing());
    }

    #[test]
    fn the_first_open_reuses_a_check_but_retries_a_failed_one() {
        let mut checked = CatalogState::default();
        checked.store(0, catalog(Refresh::Due, &["hex"], &[]));
        assert!(!checked.begin_listing());

        let mut failed = CatalogState::default();
        failed.store(0, catalog(Refresh::Due, &[], &["offline"]));
        assert!(failed.begin_listing());

        let mut cached = CatalogState::default();
        cached.store(0, catalog(Refresh::Cached, &["hex"], &[]));
        assert!(cached.begin_listing(), "the cache may be old");

        let mut running = CatalogState {
            refreshing: true,
            ..Default::default()
        };
        assert!(!running.begin_listing(), "a running check lists them too");
    }
}
