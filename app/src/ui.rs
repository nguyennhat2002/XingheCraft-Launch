use crate::{
    Options, catalog,
    desktop::{self, Desktop, DesktopEvent},
    diagnostics, i18n,
    scheduler::{self, SchedulerInput},
    style::{self, Glyph, Palette},
    updater,
};
use eframe::egui::{self, *};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant, SystemTime},
};
use tempfile::TempDir;
use xinghe_launcher::{
    Capabilities,
    backend::{self, Event, TransferControl},
    model::{self, CatalogApp, Release, State},
};

#[derive(Clone, PartialEq)]
enum Dialog {
    Settings,
    History(String),
    Remove(String),
    Rollback(String),
    About,
    TrayHint,
}

struct Job {
    control: Arc<TransferControl>,
    downloaded: u64,
    total: u64,
    phase: String,
    cancellable: bool,
}

type DiscoverySpawn = dyn FnMut(State, Capabilities, Sender<Event>) -> Result<(), String>;

struct InitialState {
    state: State,
    data: PathBuf,
    diagnostic: Option<TempDir>,
    error: Option<String>,
}

fn diagnostic_temp_dir(temp_base: &Path, real_data: &Path) -> Result<TempDir, io::Error> {
    let temp_base = temp_base.canonicalize()?;
    match real_data.canonicalize() {
        Ok(real_data) => {
            if temp_base.starts_with(&real_data) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "diagnostic temp base must be outside the real launcher data directory",
                ));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    tempfile::Builder::new()
        .prefix("xinghe-diagnostic-")
        .tempdir_in(temp_base)
}

impl InitialState {
    fn load(options: &Options, real_data: PathBuf) -> Result<Self, String> {
        if options.diagnostic() {
            let diagnostic = diagnostic_temp_dir(&std::env::temp_dir(), &real_data)
                .map_err(|e| e.to_string())?;
            let mut state = State::default();
            if let Some(theme) = &options.theme {
                state.settings.theme = theme.clone();
            }
            if let Some(language) = &options.language {
                state.settings.language = language.clone();
            }
            if let Some(view) = &options.view
                && matches!(view.as_str(), "grid" | "table")
            {
                state.settings.view = view.clone();
            }
            return Ok(Self {
                state,
                data: diagnostic.path().to_path_buf(),
                diagnostic: Some(diagnostic),
                error: None,
            });
        }

        model::set_catalog(catalog::load_cache(&real_data).unwrap_or_default());
        let (mut state, error) = match State::load(&real_data) {
            Ok(state) => (state, None),
            Err(error) => (State::default(), Some(error)),
        };
        if state.settings.self_update_repo.trim().is_empty() {
            state.settings.self_update_repo = model::DEFAULT_SELF_UPDATE_REPO.into();
        }
        let mut initial = Self {
            state,
            data: real_data,
            diagnostic: None,
            error,
        };
        if let Some(theme) = &options.theme {
            initial.state.settings.theme = theme.clone();
        }
        if let Some(language) = &options.language {
            initial.state.settings.language = language.clone();
        }
        if let Some(view) = &options.view
            && matches!(view.as_str(), "grid" | "table")
        {
            initial.state.settings.view = view.clone();
        }
        Ok(initial)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RealStateSnapshot {
    kind: RealStateEntryKind,
    len: u64,
    modified: SystemTime,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum RealStateEntryKind {
    Directory,
    File { sha256: [u8; 32] },
    Symlink { target: PathBuf },
    Other,
}

fn is_symlink_or_reparse_point(metadata: &std::fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes()
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn real_state_files(data: &Path) -> Result<BTreeMap<PathBuf, RealStateSnapshot>, io::Error> {
    let metadata = match std::fs::symlink_metadata(data) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error),
    };
    if is_symlink_or_reparse_point(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "real-state root must not be a symlink or reparse point",
        ));
    }
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "real-state root is not a directory",
        ));
    }
    let mut snapshot = BTreeMap::new();
    collect_real_state_entry(data, PathBuf::new(), metadata, &mut snapshot)?;
    Ok(snapshot)
}

fn collect_real_state_entry(
    path: &Path,
    relative: PathBuf,
    metadata: std::fs::Metadata,
    snapshot: &mut BTreeMap<PathBuf, RealStateSnapshot>,
) -> Result<(), io::Error> {
    let file_type = metadata.file_type();
    let kind = if file_type.is_symlink() {
        RealStateEntryKind::Symlink {
            target: std::fs::read_link(path)?,
        }
    } else if file_type.is_dir() {
        RealStateEntryKind::Directory
    } else if file_type.is_file() {
        RealStateEntryKind::File {
            sha256: hash_real_state_file(path)?,
        }
    } else {
        RealStateEntryKind::Other
    };
    snapshot.insert(
        relative.clone(),
        RealStateSnapshot {
            kind,
            len: metadata.len(),
            modified: metadata.modified()?,
        },
    );
    if file_type.is_dir() {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let entry_path = entry.path();
            let entry_metadata = std::fs::symlink_metadata(&entry_path)?;
            collect_real_state_entry(
                &entry_path,
                relative.join(entry.file_name()),
                entry_metadata,
                snapshot,
            )?;
        }
    }
    Ok(())
}

fn hash_real_state_file(path: &Path) -> Result<[u8; 32], io::Error> {
    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash.finalize().into())
}

fn save_state(state: &State, data: &Path, capabilities: Capabilities) -> Result<(), String> {
    capabilities.require_persistence()?;
    state.save(data)
}

fn diagnostics_status_text(status: &diagnostics::LoggerStatus, lang: &str) -> String {
    if let Some(error) = &status.last_error {
        if status.initialized {
            format!("{}: {error}", i18n::tr(lang, "Logging error"))
        } else {
            format!("{}: {error}", i18n::tr(lang, "Logging unavailable"))
        }
    } else if status.initialized {
        status.log_dir.as_ref().map_or_else(
            || i18n::tr(lang, "Logging active").to_owned(),
            |directory| {
                format!(
                    "{}: {}",
                    i18n::tr(lang, "Logging active"),
                    directory.display()
                )
            },
        )
    } else {
        i18n::tr(lang, "Logging unavailable").to_owned()
    }
}

pub struct Launcher {
    state: State,
    data: PathBuf,
    capabilities: Capabilities,
    diagnostic: Option<TempDir>,
    diagnostic_real_files: Option<BTreeMap<PathBuf, RealStateSnapshot>>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    catalog_tx: Sender<Result<Vec<CatalogApp>, String>>,
    catalog_rx: Receiver<Result<Vec<CatalogApp>, String>>,
    catalog_inflight: Arc<AtomicBool>,
    desktop: Option<Desktop>,
    quit_requested: Arc<AtomicBool>,
    show_requested: Arc<AtomicBool>,
    options: Options,
    frame: u64,
    screenshot_requested: bool,
    exit: bool,
    search: String,
    search_id: Id,
    hidden: bool,
    window_hidden: bool,
    window_minimized: bool,
    page: Option<String>,
    dialog: Option<Dialog>,
    focus_return: Option<Id>,
    checking: bool,
    checked: Instant,
    check_generation: u64,
    check_inflight: Option<u64>,
    discovered: bool,
    installed_revision: u64,
    discovery_revision: Option<u64>,
    discovery_retry: bool,
    pending_auto_install: Option<u64>,
    last_theme: String,
    system_theme_check: Instant,
    language: String,
    jobs: BTreeMap<String, Job>,
    history: BTreeMap<String, Vec<Release>>,
    history_loading: BTreeSet<String>,
    errors: BTreeMap<String, String>,
    toast: Option<(String, bool, Instant)>,
    dirty: bool,
    saved: Instant,
    folder_text: String,
    noted_updates: BTreeSet<String>,
    self_update: updater::Updater,
    smoke_checks: BTreeSet<&'static str>,
    #[cfg(test)]
    auto_install_calls: usize,
    #[cfg(test)]
    discovery_spawn: Option<Box<DiscoverySpawn>>,
}

fn startup_checks_enabled(capabilities: Capabilities, automatic_checks: bool) -> bool {
    capabilities.allows_network() && automatic_checks
}

impl Launcher {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        options: Options,
        desktop_events: Option<desktop::IpcEvents>,
    ) -> Result<Self, String> {
        let (desktop_events, quit_requested, show_requested) = match desktop_events {
            Some(ipc_events) => (
                Some(ipc_events.events),
                ipc_events.quit_requested,
                ipc_events.show_requested,
            ),
            None => (
                None,
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
            ),
        };
        let capabilities = options.capabilities();
        let real_data = model::data_dir();
        let initial = InitialState::load(&options, real_data.clone())?;
        let diagnostic_real_files = initial
            .diagnostic
            .as_ref()
            .map(|_| real_state_files(&real_data))
            .transpose()
            .map_err(|error| format!("Could not snapshot real launcher state: {error}"))?;
        let InitialState {
            state,
            data,
            diagnostic,
            error,
        } = initial;
        let (tx, rx) = mpsc::channel();
        let (catalog_tx, catalog_rx) = mpsc::channel();
        let catalog_inflight = Arc::new(AtomicBool::new(false));
        let mut a = Self {
            folder_text: state.settings.install_dir.to_string_lossy().into_owned(),
            state,
            data,
            capabilities,
            diagnostic,
            diagnostic_real_files,
            tx,
            rx,
            catalog_tx,
            catalog_rx,
            catalog_inflight,
            desktop: None,
            quit_requested,
            show_requested,
            window_hidden: options.background,
            window_minimized: false,
            options,
            frame: 0,
            screenshot_requested: false,
            exit: false,
            search: String::new(),
            search_id: Id::new("catalog-search"),
            hidden: false,
            page: None,
            dialog: None,
            focus_return: None,
            checking: false,
            checked: Instant::now(),
            check_generation: 0,
            check_inflight: None,
            discovered: false,
            installed_revision: 0,
            discovery_revision: None,
            discovery_retry: false,
            pending_auto_install: None,
            last_theme: String::new(),
            system_theme_check: Instant::now(),
            language: String::new(),
            jobs: BTreeMap::new(),
            history: BTreeMap::new(),
            history_loading: BTreeSet::new(),
            errors: BTreeMap::new(),
            toast: error.map(|e| (e, true, Instant::now())),
            dirty: false,
            saved: Instant::now(),
            noted_updates: BTreeSet::new(),
            self_update: updater::Updater::new(capabilities),
            smoke_checks: BTreeSet::new(),
            #[cfg(test)]
            auto_install_calls: 0,
            #[cfg(test)]
            discovery_spawn: None,
        };
        if let Some(v) = &a.options.view {
            match v.as_str() {
                "settings" => a.dialog = Some(Dialog::Settings),
                "grid" | "table" => {}
                id if model::app(id).is_some() => a.page = Some(id.into()),
                _ => {}
            }
        }
        style::install_fonts(&cc.egui_ctx);
        style::apply(&cc.egui_ctx, &a.state.settings.theme);
        a.last_theme = a.state.settings.theme.clone();
        a.language = i18n::effective(&a.state.settings.language);
        if !a.options.diagnostic() {
            match Desktop::new(&cc.egui_ctx, desktop_events) {
                Ok(d) => a.desktop = Some(d),
                Err(e) => a.message(format!("Tray unavailable: {e}"), true),
            }
        }
        if a.capabilities.allows_package_mutation() {
            a.start_discovery();
        }
        if !a.options.offline && !a.options.diagnostic() {
            spawn_catalog_fetch(
                a.data.clone(),
                a.catalog_tx.clone(),
                a.catalog_inflight.clone(),
            );
        }
        a.start_startup_work();
        Ok(a)
    }

    fn t<'a>(&self, s: &'a str) -> &'a str {
        i18n::tr(&self.language, s)
    }
    fn message(&mut self, text: String, error: bool) {
        self.toast = Some((text, error, Instant::now()));
    }
    fn handle_diagnostics_export(&mut self, result: diagnostics::ExportResult) {
        let saved = result.snapshot_path.is_some();
        let copied = result.copied;
        let snapshot_name = result
            .snapshot_path
            .as_ref()
            .and_then(|path| path.file_name())
            .map_or_else(
                || "local snapshot".to_owned(),
                |name| name.to_string_lossy().into_owned(),
            );
        let detail = result.error.clone().unwrap_or_else(|| {
            if saved && copied {
                "no additional diagnostics error was reported".to_owned()
            } else if !saved && !copied {
                "save and clipboard both failed without error details".to_owned()
            } else if !saved {
                "local snapshot save failed without error details".to_owned()
            } else {
                "clipboard copy failed without error details".to_owned()
            }
        });
        let (text, error) = match (saved, copied, result.error.is_some()) {
            (true, true, false) => (
                format!("Diagnostics copied and saved to {snapshot_name}."),
                false,
            ),
            (false, true, _) => (
                format!("Diagnostics copied, but the local snapshot could not be saved: {detail}"),
                true,
            ),
            (true, false, _) => (
                format!("Diagnostics saved to {snapshot_name}, but could not be copied: {detail}"),
                true,
            ),
            (false, false, _) => (
                format!("Diagnostics could not be copied or saved: {detail}"),
                true,
            ),
            (true, true, true) => (
                format!(
                    "Diagnostics copied and saved to {snapshot_name}, but diagnostics reported an error: {detail}"
                ),
                true,
            ),
        };
        if error {
            log::warn!(
                target: "diagnostics",
                "export_finished snapshot_saved={saved} copied={copied} error={detail}"
            );
        } else {
            log::info!(
                target: "diagnostics",
                "export_finished snapshot_saved={saved} copied={copied}"
            );
        }
        self.message(text, error);
    }
    fn copy_diagnostics(&mut self) {
        if let Err(error) = self.capabilities.require_package_mutation() {
            log::warn!(target: "diagnostics", "export_blocked reason=capabilities");
            self.message(error, true);
            return;
        }
        log::info!(target: "diagnostics", "export_requested");
        let result = diagnostics::export_snapshot(&self.data, &self.diagnostics_snapshot());
        self.handle_diagnostics_export(result);
    }
    fn diagnostics_log_dir(&self) -> PathBuf {
        let status = diagnostics::status();
        if status.initialized {
            status.log_dir
        } else {
            None
        }
        .unwrap_or_else(|| self.data.join("logs"))
    }
    fn open_log_folder(&mut self) {
        log::info!(target: "diagnostics", "log_folder_open_requested");
        let directory = self.diagnostics_log_dir();
        self.open_path(&directory);
    }
    fn diagnostics_snapshot(&self) -> diagnostics::Snapshot {
        let track = self
            .state
            .settings
            .tracks
            .get(model::LAUNCHER_ID)
            .map_or("stable", String::as_str);
        let last_check = self.state.last_check.map_or_else(
            || "Never".to_owned(),
            |timestamp| {
                chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp, 0).map_or_else(
                    || timestamp.to_string(),
                    |time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                )
            },
        );
        diagnostics::Snapshot {
            app_version: env!("CARGO_PKG_VERSION").into(),
            os: format!(
                "{} ({})",
                std::env::consts::OS,
                if cfg!(debug_assertions) {
                    "debug"
                } else {
                    "release"
                }
            ),
            architecture: std::env::consts::ARCH.into(),
            settings: format!(
                "theme={}; language={}; automatic_checks={}; track={track}; close_to_tray={}",
                self.state.settings.theme,
                self.state.settings.language,
                self.state.settings.automatic_checks,
                self.state.settings.close_to_tray
            ),
            updater_intent: self
                .self_update
                .intent()
                .map_or_else(|| "None".to_owned(), |intent| format!("{intent:?}")),
            updater_phase: format!("{:?}", self.self_update.phase()),
            updater_status: self.self_update.status.clone(),
            updater_tag: self
                .self_update
                .intent_tag()
                .or_else(|| self.self_update.release_tag())
                .unwrap_or("None")
                .into(),
            last_check,
            pending_msi_removals: self.state.pending_msi_removals.len().to_string(),
            log_tail: diagnostics::read_log_tail(&self.data),
        }
    }
    fn save_now(&mut self) -> bool {
        if !self.capabilities.allows_persistence() {
            return true;
        }
        if let Err(e) = save_state(&self.state, &self.data, self.capabilities) {
            log::error!(target: "lifecycle", "state_save_failed error={e}");
            self.message(format!("Could not save preferences: {e}"), true);
            false
        } else {
            self.dirty = false;
            self.saved = Instant::now();
            true
        }
    }
    fn autosave_if_due(&mut self) {
        if !self.capabilities.allows_persistence()
            || !self.dirty
            || self.saved.elapsed() < Duration::from_millis(750)
        {
            return;
        }
        if !self.save_now() {
            self.saved = Instant::now();
        }
    }
    fn bump_installed_revision(&mut self) {
        self.installed_revision = self.installed_revision.saturating_add(1);
    }
    fn arm_discovery(&mut self) -> Option<u64> {
        if self.discovery_revision.is_some() {
            return None;
        }
        self.discovery_revision = Some(self.installed_revision);
        Some(self.installed_revision)
    }
    fn start_discovery(&mut self) {
        #[cfg(test)]
        if self.discovery_spawn.is_some() {
            let mut spawn = self.discovery_spawn.take().unwrap();
            self.start_discovery_using(&mut *spawn);
            self.discovery_spawn = Some(spawn);
            return;
        }
        let mut spawn = backend::spawn_discover;
        self.start_discovery_using(&mut spawn);
    }
    fn start_discovery_using(&mut self, spawn: &mut DiscoverySpawn) {
        if let Err(error) = self.capabilities.require_package_mutation() {
            log::warn!(target: "discovery", "discovery_blocked reason=capabilities");
            self.message(error, true);
            return;
        }
        if self.arm_discovery().is_none() {
            return;
        }
        if let Err(error) = spawn(self.state.clone(), self.capabilities, self.tx.clone()) {
            self.discovery_revision = None;
            log::error!(target: "discovery", "discovery_failed error={error}");
            self.message(error, true);
        }
    }
    fn discovery_retry_ready(&self) -> bool {
        self.discovery_retry && self.jobs.is_empty() && self.discovery_revision.is_none()
    }
    fn next_repaint_delay(&self, minimized: bool) -> Option<Duration> {
        let busy = self.checking
            || !self.jobs.is_empty()
            || self.discovery_revision.is_some()
            || !self.history_loading.is_empty()
            || self.self_update.has_active_worker();
        scheduler::next_delay(SchedulerInput {
            window_hidden: self.window_hidden || minimized,
            busy,
            dirty: self.capabilities.allows_persistence() && self.dirty,
            since_save: self.saved.elapsed(),
            since_check: self.checked.elapsed(),
            automatic_checks: self.capabilities.allows_network()
                && self.state.settings.automatic_checks,
            discovery_retry_ready: self.discovery_retry_ready(),
        })
    }
    fn retry_discovery_if_ready(&mut self) {
        #[cfg(test)]
        if self.discovery_spawn.is_some() {
            let mut spawn = self.discovery_spawn.take().unwrap();
            self.retry_discovery_using(&mut *spawn);
            self.discovery_spawn = Some(spawn);
            return;
        }
        let mut spawn = backend::spawn_discover;
        self.retry_discovery_using(&mut spawn);
    }
    fn retry_discovery_using(&mut self, spawn: &mut DiscoverySpawn) {
        if !self.discovery_retry_ready() {
            return;
        }
        self.discovery_retry = false;
        log::info!(target: "discovery", "discovery_retry_started");
        self.start_discovery_using(spawn);
    }
    fn apply_auto_install(&mut self) {
        #[cfg(test)]
        {
            self.auto_install_calls += 1;
        }
        self.update_all();
    }
    fn start_startup_work(&mut self) {
        if startup_checks_enabled(self.capabilities, self.state.settings.automatic_checks) {
            self.check();
        }
    }
    fn periodic_check_due(&self) -> bool {
        self.capabilities.allows_network()
            && !self.checking
            && self.state.settings.automatic_checks
            && self.checked.elapsed() > Duration::from_secs(720)
    }
    fn start_check(&mut self, generation: u64) {
        self.check_inflight = Some(generation);
        self.checking = true;
        self.errors.clear();
        self.checked = Instant::now();
        if let Err(error) = backend::spawn_check(
            self.state.settings.clone(),
            self.capabilities,
            self.tx.clone(),
            generation,
        ) {
            self.check_inflight = None;
            self.checking = false;
            self.message(error, true);
        }
    }
    fn check(&mut self) {
        if !self.capabilities.allows_network() {
            self.message(
                "Offline mode: showing installed apps and cached releases.".into(),
                false,
            );
            return;
        }
        if !self.options.diagnostic() {
            spawn_catalog_fetch(
                self.data.clone(),
                self.catalog_tx.clone(),
                self.catalog_inflight.clone(),
            );
        }
        self.check_generation = self.check_generation.saturating_add(1);
        self.pending_auto_install = None;
        if self.check_inflight.is_none() {
            self.start_check(self.check_generation);
        }
        if !self.state.settings.self_update_repo.trim().is_empty()
            && let Err(error) = self.self_update.check(
                &self.state.settings.self_update_repo,
                self.state
                    .settings
                    .tracks
                    .get(model::LAUNCHER_ID)
                    .map(String::as_str)
                    .unwrap_or("stable"),
                self.state
                    .settings
                    .pinned
                    .get(model::LAUNCHER_ID)
                    .map(String::as_str),
            )
        {
            self.message(error, true);
        }
    }
    fn open_history(&mut self, id: &str) {
        self.dialog = Some(Dialog::History(id.into()));
        if !self.history.contains_key(id) {
            self.load_history(id);
        }
    }
    fn load_history(&mut self, id: &str) {
        if self.history_loading.contains(id) {
            return;
        }
        if !self.capabilities.allows_network() {
            self.message("Release history needs a network connection.".into(), true);
            return;
        }
        self.history_loading.insert(id.into());
        if let Err(error) = backend::spawn_history(id, self.capabilities, self.tx.clone()) {
            self.history_loading.remove(id);
            self.message(error, true);
        }
    }
    fn update_available(&self, id: &str) -> bool {
        !self.state.pending_msi_removals.contains(id)
            && self
                .state
                .installed
                .get(id)
                .zip(self.state.releases.get(id))
                .is_some_and(|(i, r)| model::is_newer(&r.tag, &i.version))
    }
    fn update_all(&mut self) {
        if let Err(error) = self.capabilities.require_package_mutation() {
            self.message(error, true);
            return;
        }
        let ids: Vec<_> = model::catalog()
            .iter()
            .filter(|a| {
                self.update_available(&a.id)
                    && !self.jobs.contains_key(&a.id)
                    && !self.state.pending_msi_removals.contains(&a.id)
            })
            .map(|a| a.id.clone())
            .collect();
        for id in ids {
            if let Some(r) = self.state.releases.get(&id).cloned() {
                self.install(&id, r);
            }
        }
    }
    fn install(&mut self, id: &str, release: Release) {
        if let Err(error) = self.capabilities.require_package_mutation() {
            self.message(error, true);
            return;
        }
        if let Err(error) = self.capabilities.require_persistence() {
            self.message(error, true);
            return;
        }
        if let Err(error) = self.capabilities.require_network() {
            self.message(error, true);
            return;
        }
        if self.jobs.contains_key(id) {
            return;
        }
        if let Some(error) = pending_msi_removal_error(&self.state, id) {
            self.message(error, true);
            return;
        }
        let installed_kind = self.state.installed.get(id).map(|i| i.kind.clone());
        let mut settings = self.state.settings.clone();
        if let Some(installed) = self.state.installed.get(id) {
            settings.install_dir = installed.root.clone();
        }
        let Some(format) = backend::install_format(
            &release,
            &settings.package_format,
            installed_kind.as_deref(),
        ) else {
            self.message("This release has no matching Windows x64 package. Choose another release or package format.".into(),true);
            return;
        };
        settings.package_format = format;
        let control = Arc::new(TransferControl::default());
        if let Err(error) = backend::spawn_install(
            id,
            release,
            settings,
            control.clone(),
            self.capabilities,
            self.tx.clone(),
        ) {
            self.message(error, true);
            return;
        }
        self.jobs.insert(
            id.into(),
            Job {
                control,
                downloaded: 0,
                total: 0,
                phase: "Queued".into(),
                cancellable: true,
            },
        );
        self.errors.remove(id);
    }
    fn remove(&mut self, id: &str) {
        if let Err(error) = self.capabilities.require_package_mutation() {
            self.message(error, true);
            return;
        }
        if self.jobs.contains_key(id) {
            return;
        }
        let Some(installed) = self.state.installed.get(id).cloned() else {
            return;
        };
        if let Some(error) = pending_msi_removal_error(&self.state, id) {
            self.message(error, true);
            return;
        }
        if let Err(error) = backend::spawn_remove(id, installed, self.capabilities, self.tx.clone())
        {
            self.message(error, true);
            return;
        }
        self.jobs.insert(
            id.into(),
            Job {
                control: Arc::new(TransferControl::default()),
                downloaded: 0,
                total: 0,
                phase: "Removing…".into(),
                cancellable: false,
            },
        );
    }
    fn open_installed(&mut self, id: &str) {
        if let Some(error) = pending_msi_removal_error(&self.state, id) {
            self.message(error, true);
            return;
        }
        let Some(installed) = self.state.installed.get(id).cloned() else {
            return;
        };
        if let Err(error) = backend::launch(&installed, self.capabilities) {
            self.message(error, true);
        } else {
            *self.state.settings.launches.entry(id.into()).or_default() += 1;
            self.dirty = true;
        }
    }
    fn primary(&mut self, id: &str) {
        if let Some(error) = pending_msi_removal_error(&self.state, id) {
            self.message(error, true);
            return;
        }
        if self.update_available(id) {
            if let Some(r) = self.state.releases.get(id).cloned() {
                self.install(id, r);
            }
        } else if self.state.installed.contains_key(id) {
            self.open_installed(id);
        } else if let Some(r) = self.state.releases.get(id).cloned() {
            self.install(id, r);
        } else {
            self.open_history(id);
        }
    }
    fn poll_catalog(&mut self, ctx: &Context) {
        while let Ok(result) = self.catalog_rx.try_recv() {
            ctx.request_repaint();
            match result {
                Ok(apps) => {
                    log::info!(target: "catalog", "catalog_updated apps={}", apps.len());
                    model::set_catalog(apps);
                    if self.capabilities.allows_package_mutation() {
                        if self.discovery_revision.is_some() {
                            self.discovery_retry = true;
                        } else {
                            self.start_discovery();
                        }
                    }
                }
                Err(error) => {
                    log::warn!(target: "catalog", "catalog_refresh_failed error={error}");
                }
            }
        }
    }
    fn events(&mut self, ctx: &Context) {
        while let Ok(e) = self.rx.try_recv() {
            ctx.request_repaint();
            match e {
                Event::Discovered {
                    installed,
                    recovery,
                    complete,
                    confirmed_removed,
                } => {
                    let expected_revision = self.discovery_revision.take();
                    if expected_revision != Some(self.installed_revision) {
                        self.discovery_retry = true;
                        log::warn!(
                            target: "discovery",
                            "discovery_retry_scheduled reason=revision_mismatch"
                        );
                        ctx.request_repaint();
                        continue;
                    }
                    self.discovery_retry = false;
                    if complete {
                        let completed = apply_discovered_installed(
                            &mut self.state,
                            installed,
                            confirmed_removed,
                        );
                        self.bump_installed_revision();
                        self.discovered = true;
                        self.dirty = true;
                        if !completed.is_empty() {
                            let saved = self.save_now();
                            let mut message = format!(
                                "Removal completed after Windows restarted: {}.",
                                completed.join(", ")
                            );
                            let mut warning = !saved;
                            if !saved {
                                message.push_str(" Could not save the updated application list.");
                            }
                            if let Some((recovery_message, recovery_warning)) =
                                discovery_recovery_message(&recovery)
                            {
                                message.push(' ');
                                message.push_str(&recovery_message);
                                warning |= recovery_warning;
                            }
                            self.message(message, warning);
                        } else if let Some((message, warning)) =
                            discovery_recovery_message(&recovery)
                        {
                            self.message(message, warning);
                        }
                        if let Some(generation) = self.pending_auto_install.take()
                            && generation == self.check_generation
                            && self.check_inflight.is_none()
                            && self.state.settings.auto_install
                        {
                            self.apply_auto_install();
                        }
                    } else {
                        log::error!(target: "discovery", "discovery_incomplete");
                        self.message(
                            "Installed-application discovery was incomplete. Pending MSI removals and existing application state were kept. Restart Xinghe Launcher to retry discovery.".into(),
                            true,
                        );
                    }
                }
                Event::Release {
                    generation,
                    id,
                    release,
                    error,
                } => {
                    if self.check_inflight == Some(generation)
                        && self.check_generation == generation
                    {
                        if let Some(r) = release {
                            self.state.releases.insert(id.clone(), r);
                            self.dirty = true;
                        } else if error.is_none() {
                            self.state.releases.remove(&id);
                            self.dirty = true;
                        }
                        if let Some(e) = error {
                            self.errors.insert(id, e);
                        }
                    }
                }
                Event::CheckFinished { generation, errors } => {
                    if self.check_inflight != Some(generation) {
                        ctx.request_repaint();
                        continue;
                    }
                    self.check_inflight = None;
                    if self.check_generation > generation {
                        self.start_check(self.check_generation);
                        ctx.request_repaint();
                        continue;
                    }
                    self.checking = false;
                    self.checked = Instant::now();
                    if errors.is_empty() {
                        self.state.last_check = Some(chrono::Utc::now().timestamp());
                        self.dirty = true;
                    } else {
                        self.message(format!("{} release checks could not finish. Cached results remain available; use Refresh to retry. {}",errors.len(),errors.first().cloned().unwrap_or_default()),true);
                    }
                    if self.state.settings.auto_install {
                        if self.discovered {
                            self.apply_auto_install();
                        } else {
                            self.pending_auto_install = Some(generation);
                        }
                    }
                    let updates: Vec<_> = model::catalog()
                        .iter()
                        .filter(|a| self.update_available(&a.id))
                        .map(|a| a.id.clone())
                        .collect();
                    for id in updates {
                        let marker = format!("{}:{}", id, self.state.releases[&id].tag);
                        if self.noted_updates.insert(marker)
                            && self.state.settings.notifications
                            && !self.options.diagnostic()
                            && let Err(error) = desktop::notify(
                                "Xinghe Launcher",
                                &format!(
                                    "An update is available for {}.",
                                    model::app(&id).unwrap().name
                                ),
                                self.capabilities,
                            )
                        {
                            self.message(error, true);
                        }
                    }
                }
                Event::History {
                    id,
                    releases,
                    error,
                } => {
                    self.history_loading.remove(&id);
                    if let Some(e) = error {
                        self.errors.insert(id, e.clone());
                        self.message(e, true);
                    } else {
                        self.history.insert(id.clone(), releases);
                        self.errors.remove(&id);
                    }
                }
                Event::Progress {
                    id,
                    downloaded,
                    total,
                    phase,
                } => {
                    if let Some(j) = self.jobs.get_mut(&id) {
                        j.downloaded = downloaded;
                        j.total = total;
                        j.phase = phase;
                    }
                }
                Event::Installed {
                    id,
                    installed,
                    preserved,
                    recovery,
                } => {
                    self.jobs.remove(&id);
                    self.state.installed.insert(id.clone(), installed);
                    self.bump_installed_revision();
                    self.dirty = true;
                    let name = model::app(&id).map_or_else(|| id.clone(), |a| a.name);
                    let (message, warning) = installed_message(&name, &preserved, &recovery);
                    self.message(message, warning);
                }
                Event::Removed {
                    id,
                    preserved,
                    warning,
                } => {
                    self.jobs.remove(&id);
                    self.state.installed.remove(&id);
                    self.bump_installed_revision();
                    self.dirty = true;
                    let (message, is_warning) =
                        portable_removed_message(&preserved, warning.as_deref());
                    self.message(message, is_warning);
                }
                Event::MsiRemovalPending { id } => {
                    self.jobs.remove(&id);
                    let mut message = mark_msi_removal_pending(&mut self.state, &id);
                    self.bump_installed_revision();
                    self.dirty = true;
                    let saved = self.save_now();
                    if !saved {
                        message.push_str(" Could not save the pending-removal status.");
                    }
                    self.errors.remove(&id);
                    self.message(message, !saved);
                }
                Event::Error {
                    id,
                    message,
                    recovery,
                } => {
                    self.jobs.remove(&id);
                    self.errors.insert(id, message.clone());
                    self.message(error_message(message, &recovery), true);
                }
            }
        }
        let events: Vec<_> = self
            .desktop
            .as_ref()
            .map(|d| d.events.try_iter().collect())
            .unwrap_or_default();
        for e in events {
            self.handle_desktop_event(ctx, e);
        }
        if !self.capabilities.is_diagnostic() {
            for event in self.self_update.tick() {
                match event {
                    updater::UpdaterEvent::Checked { .. } | updater::UpdaterEvent::Downloaded => {}
                    updater::UpdaterEvent::Installed {
                        reboot_required: true,
                    } => self.message(self.self_update.status.clone(), false),
                    updater::UpdaterEvent::Installed {
                        reboot_required: false,
                    } => self.quit(ctx),
                    updater::UpdaterEvent::Failed { message } => self.message(message, true),
                }
            }
        }
        self.retry_discovery_if_ready();
    }

    fn should_render(&self, minimized: bool) -> bool {
        !self.window_hidden && !minimized
    }
    fn set_window_hidden(&mut self, ctx: &Context, hidden: bool) {
        if self.window_hidden != hidden {
            log::info!(target: "lifecycle", "window_visibility_changed hidden={hidden}");
        }
        self.window_hidden = hidden;
        ctx.send_viewport_cmd(ViewportCommand::Visible(!hidden));
    }
    fn show_window(&mut self, ctx: &Context) {
        log::info!(target: "lifecycle", "window_show_requested");
        self.options.background = false;
        self.set_window_hidden(ctx, false);
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }
    fn handle_desktop_event(&mut self, ctx: &Context, event: DesktopEvent) {
        log::info!(target: "desktop", "desktop_event_received action={event:?}");
        match event {
            DesktopEvent::Show => self.show_window(ctx),
            DesktopEvent::Check => self.check(),
            DesktopEvent::Settings => {
                self.dialog = Some(Dialog::Settings);
                self.show_window(ctx);
            }
            DesktopEvent::Quit => self.quit(ctx),
        }
    }

    fn apply_background_mode(&mut self, ctx: &Context, desktop_available: bool) {
        if !self.options.background {
            return;
        }
        self.options.background = false;
        if self.options.diagnostic()
            || !desktop_available
            || self.show_requested.load(Ordering::Acquire)
        {
            log::info!(target: "lifecycle", "background_show_preserved");
            self.window_hidden = false;
            return;
        }
        log::info!(target: "lifecycle", "background_hide_requested");
        self.set_window_hidden(ctx, true);
    }

    fn handle_close_request(&mut self, ctx: &Context, desktop_available: bool) {
        if !ctx.input(|i| i.viewport().close_requested())
            || self.exit
            || self.options.screenshot.is_some()
        {
            return;
        }
        if self.state.settings.close_to_tray
            && desktop_available
            && !self.quit_requested.load(Ordering::Acquire)
        {
            log::info!(target: "lifecycle", "close_to_tray_requested");
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            if self.state.settings.dismissed_notices.contains("tray-hint") {
                self.set_window_hidden(ctx, true);
            } else {
                self.dialog = Some(Dialog::TrayHint);
            }
            self.save_now();
        } else {
            self.quit(ctx);
        }
    }

    fn quit(&mut self, ctx: &Context) {
        if self.exit {
            return;
        }
        log::info!(target: "lifecycle", "process_quit_requested reason=ui");
        self.self_update.cancel_download();
        for j in self.jobs.values() {
            j.control.cancelled.store(true, Ordering::Relaxed);
        }
        self.exit = true;
        self.save_now();
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    fn header(&mut self, ctx: &Context) {
        let p = Palette::get(ctx);
        TopBottomPanel::top("header")
            .exact_height(style::HEADER)
            .frame(Frame::new().fill(p.well.gamma_multiply(0.90)))
            .show(ctx, |ui| {
                let r = ui.max_rect();
                let w = r.width();
                ui.painter()
                    .hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0_f32, p.line));
                let drag = ui.interact(
                    Rect::from_min_max(
                        r.left_top() + vec2(175.0, 0.0),
                        r.right_bottom() - vec2(44.0, 0.0),
                    ),
                    Id::new("window-drag"),
                    Sense::click_and_drag(),
                );
                if drag.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                }
                if drag.double_clicked() {
                    ctx.send_viewport_cmd(ViewportCommand::Maximized(
                        !ctx.input(|i| i.viewport().maximized.unwrap_or(false)),
                    ));
                }
                ui.painter()
                    .vline(r.left() + 175.0, r.y_range(), Stroke::new(1.0_f32, p.line));
                style::paint_logo(ui.painter(), pos2(28.0, 24.0), 36.0);
                ui.painter().text(
                    r.left_top() + vec2(55.0, 24.0),
                    Align2::LEFT_CENTER,
                    "XINGHE",
                    style::display(20.0),
                    p.text,
                );
                style::paint_hud(
                    ui,
                    r.left_top() + vec2(191.0, 18.0),
                    "CREATIVE APP SUITE",
                    p.muted,
                );
                let rect =
                    Rect::from_min_size(r.left_top() + vec2(w - 44.0, 0.0), vec2(44.0, 48.0));
                ui.scope_builder(
                    UiBuilder::new()
                        .max_rect(rect)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        let menu = style::icon_button(
                            ui,
                            Glyph::More,
                            "Window menu",
                            vec2(32.0, 36.0),
                            false,
                        );
                        let popup_id = window_menu_popup_id();
                        if ui.memory(|m| m.is_popup_open(popup_id)) {
                            let frame = Frame::popup(ui.style());
                            let menu_width = 176.0;
                            let popup_width = menu_width + frame.total_margin().sum().x;
                            let popup = Area::new(popup_id)
                                .kind(UiKind::Popup)
                                .order(Order::Foreground)
                                .fixed_pos(menu.rect.right_bottom())
                                .pivot(Align2::RIGHT_TOP)
                                .default_width(popup_width)
                                .show(ctx, |ui| {
                                    frame
                                        .show(ui, |ui| {
                                            ui.set_min_width(menu_width);
                                            if ui.button(self.t("Settings")).clicked() {
                                                self.dialog = Some(Dialog::Settings);
                                                ui.memory_mut(|m| m.close_popup());
                                            }
                                            if ui.button("Minimize").clicked() {
                                                ctx.send_viewport_cmd(ViewportCommand::Minimized(
                                                    true,
                                                ));
                                                ui.memory_mut(|m| m.close_popup());
                                            }
                                            if ui.button("Maximize / restore").clicked() {
                                                ctx.send_viewport_cmd(ViewportCommand::Maximized(
                                                    !ctx.input(|i| {
                                                        i.viewport().maximized.unwrap_or(false)
                                                    }),
                                                ));
                                                ui.memory_mut(|m| m.close_popup());
                                            }
                                            if ui.button("Close").clicked() {
                                                ctx.send_viewport_cmd(ViewportCommand::Close);
                                                ui.memory_mut(|m| m.close_popup());
                                            }
                                        })
                                        .inner
                                });
                            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
                                || (menu.clicked_elsewhere() && popup.response.clicked_elsewhere())
                            {
                                ui.memory_mut(|m| m.close_popup());
                            }
                        }
                        if menu.clicked() {
                            ui.memory_mut(|m| m.toggle_popup(popup_id));
                        }
                    },
                );
            });
    }
    fn footer(&mut self, ctx: &Context) {
        let p = Palette::get(ctx);
        TopBottomPanel::bottom("footer")
            .exact_height(style::FOOTER)
            .frame(Frame::new().fill(style::footer_fill(p, ctx.style().visuals.dark_mode)))
            .show(ctx, |ui| {
                let r = ui.max_rect();
                ui.painter()
                    .hline(r.x_range(), r.top(), Stroke::new(1.0_f32, p.line));
                let status = if self.checking {
                    self.t("Checking for updates").to_string()
                } else if !self.capabilities.allows_network() {
                    "OFFLINE · CACHED RELEASES".into()
                } else if !self.errors.is_empty() {
                    "SOME CHECKS FAILED · REFRESH TO RETRY".into()
                } else if let Some(at) = self.state.last_check {
                    let mins = (chrono::Utc::now().timestamp() - at).max(0) / 60;
                    format!(
                        "CHECKED {} · USING RELEASE API AND GITHUB",
                        if mins == 0 {
                            "JUST NOW".into()
                        } else {
                            format!("{mins} MIN AGO")
                        }
                    )
                } else {
                    "READY · WINDOWS X64".into()
                };
                style::paint_hud(ui, r.left_top() + vec2(20.0, 10.0), &status, p.faint);
                let version = format!("v{}", env!("CARGO_PKG_VERSION"));
                let galley = ui.fonts(|f| f.layout_job(style::hud(&version, p.faint, false)));
                let pos = pos2(
                    r.right() - 20.0 - galley.size().x,
                    r.center().y - galley.size().y * 0.5,
                );
                let about = self.t("About").to_owned();
                let response = ui
                    .interact(
                        Rect::from_min_size(pos, galley.size()).expand(6.0),
                        Id::new("footer-version"),
                        Sense::click(),
                    )
                    .on_hover_text(&about);
                response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &about));
                ui.painter().galley(pos, galley, p.faint);
                if response.clicked() {
                    self.dialog = Some(Dialog::About);
                }
            });
    }
    fn open_url(&mut self, url: &str) {
        if let Err(error) = self.capabilities.require_package_mutation() {
            self.message(error, true);
            return;
        }
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            self.message("This is not a web link.".into(), true);
            return;
        }
        if let Err(e) = open::that_detached(url) {
            self.message(e.to_string(), true);
        }
    }
    fn open_path(&mut self, path: &Path) {
        if let Err(error) = self.capabilities.require_package_mutation() {
            self.message(error, true);
            return;
        }
        if let Err(e) = open::that_detached(path) {
            self.message(e.to_string(), true);
        }
    }
    fn banner(&mut self, ui: &mut Ui) {
        let phase = self.self_update.phase();
        let intent = self.self_update.intent();
        let rollback = intent == Some(updater::UpdateIntent::Rollback);
        let has_update = self.self_update.has_update();
        let restart_required = phase == updater::Phase::RestartRequired;
        let can_restart = self.self_update.can_restart();
        let updater_busy = self.self_update.is_busy();
        let working = matches!(
            phase,
            updater::Phase::Checking
                | updater::Phase::Downloading
                | updater::Phase::Installing
                | updater::Phase::Restarting
        );
        let busy = updater_busy || working;
        if self.state.settings.dismissed_notices.contains("welcome")
            && !has_update
            && !restart_required
            && !can_restart
            && !rollback
        {
            return;
        }
        let p = Palette::get(ui.ctx());
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::hover());
        ui.painter().rect_filled(rect, 14, p.surface);
        ui.painter().rect_stroke(
            rect,
            14,
            Stroke::new(1.0_f32, p.blue.gamma_multiply(0.5)),
            StrokeKind::Inside,
        );
        style::paint_orbit(ui.painter(), rect.left_top() + vec2(48.0, 28.0), 25.0, p);
        let label = if rollback {
            "ROLLBACK"
        } else if restart_required {
            "RESTART"
        } else if has_update || busy {
            "UPDATE"
        } else {
            "XINGHE"
        };
        let badge = Rect::from_min_size(rect.left_top() + vec2(16.0, 17.0), vec2(64.0, 22.0));
        style::badge(ui, badge, label);
        let text = if matches!(
            phase,
            updater::Phase::Downloading
                | updater::Phase::Ready
                | updater::Phase::Installing
                | updater::Phase::Restarting
                | updater::Phase::RestartRequired
        ) || (phase == updater::Phase::Failed && !self.self_update.status.is_empty())
        {
            self.self_update.status.clone()
        } else if let Some(tag) = self.self_update.release_tag() {
            format!("Xinghe Launcher {tag} is available.")
        } else {
            "Your creative apps, together.".into()
        };
        let mut galley = egui::text::LayoutJob::simple(
            text,
            FontId::proportional(14.0),
            p.text,
            (rect.width() - 340.0).max(160.0),
        );
        galley.wrap.max_rows = 1;
        let g = ui.fonts(|f| f.layout_job(galley));
        ui.painter()
            .galley(rect.left_top() + vec2(92.0, 19.0), g, p.text);
        let actions = Rect::from_min_size(rect.right_top() - vec2(232.0, -11.0), vec2(216.0, 34.0));
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(actions)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| {
                let dismiss = ui.add_enabled(
                    !updater_busy && !restart_required && !can_restart,
                    |ui: &mut Ui| {
                        style::icon_button(
                            ui,
                            Glyph::Close,
                            "Dismiss announcement",
                            vec2(34.0, 34.0),
                            false,
                        )
                    },
                );
                if dismiss.clicked() {
                    if has_update {
                        self.self_update.dismiss();
                        self.state
                            .settings
                            .dismissed_notices
                            .insert("welcome".into());
                    } else {
                        self.state
                            .settings
                            .dismissed_notices
                            .insert("welcome".into());
                    }
                }
                let (action, enabled) = if restart_required {
                    ("Restart required", false)
                } else if phase == updater::Phase::Downloading {
                    (
                        if rollback {
                            "Download rollback"
                        } else {
                            "Working…"
                        },
                        false,
                    )
                } else if working {
                    ("Working…", false)
                } else if can_restart {
                    (
                        match (rollback, phase) {
                            (true, updater::Phase::Failed) => "Retry rollback",
                            (true, _) => "Restart to roll back",
                            (false, updater::Phase::Failed) => "Retry update",
                            (false, _) => "Restart to update",
                        },
                        true,
                    )
                } else if self
                    .self_update
                    .can_prepare(intent.unwrap_or(updater::UpdateIntent::Upgrade))
                {
                    (
                        match (intent, phase) {
                            (Some(updater::UpdateIntent::Rollback), updater::Phase::Failed) => {
                                "Retry rollback"
                            }
                            (Some(updater::UpdateIntent::Rollback), _) => "Download rollback",
                            (Some(updater::UpdateIntent::Upgrade), updater::Phase::Failed) => {
                                "Retry download"
                            }
                            _ => "Download update",
                        },
                        true,
                    )
                } else {
                    ("Launcher settings", true)
                };
                let response = if rollback {
                    ui.add_enabled(enabled, |ui: &mut Ui| {
                        ui.add_sized(
                            [174.0, style::CONTROL],
                            Button::new(RichText::new(action).color(p.on_inverted))
                                .fill(p.blue)
                                .corner_radius(CornerRadius::same(10)),
                        )
                    })
                } else {
                    ui.add_enabled(enabled, |ui: &mut Ui| {
                        style::button(ui, action, 174.0, true)
                    })
                };
                if response.clicked() {
                    if can_restart {
                        if let Err(error) = self.self_update.restart() {
                            self.message(error, true);
                        }
                    } else if self
                        .self_update
                        .can_prepare(intent.unwrap_or(updater::UpdateIntent::Upgrade))
                    {
                        if let Err(error) = self.self_update.prepare(
                            &self.state.settings.self_update_repo,
                            &self.data,
                            intent.unwrap_or(updater::UpdateIntent::Upgrade),
                        ) {
                            self.message(error, true);
                        }
                    } else {
                        self.dialog = Some(Dialog::Settings);
                    }
                }
            },
        );
        ui.add_space(14.0);
    }
    fn toolbar(&mut self, ui: &mut Ui) {
        let p = Palette::get(ui.ctx());
        ui.horizontal(|ui| {
            if style::icon_button(
                ui,
                Glyph::Refresh,
                self.t("Check for updates"),
                vec2(34.0, 34.0),
                false,
            )
            .clicked()
            {
                self.check();
            }
            if !self.state.settings.hidden.is_empty() {
                let label = format!(
                    "{} {}",
                    self.t(if self.hidden {
                        "All apps"
                    } else {
                        "Hidden apps"
                    }),
                    if self.hidden {
                        model::catalog()
                            .len()
                            .saturating_sub(self.state.settings.hidden.len())
                    } else {
                        self.state.settings.hidden.len()
                    }
                );
                if ui.selectable_label(self.hidden, label).clicked() {
                    self.hidden = !self.hidden;
                }
            }
            let updates = model::catalog()
                .iter()
                .filter(|a| self.update_available(&a.id))
                .count();
            if updates > 0
                && ui.available_width() > 710.0
                && style::button(
                    ui,
                    &format!("{} ({updates})", self.t("Update all")),
                    158.0,
                    true,
                )
                .clicked()
            {
                self.update_all();
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if style::icon_button(
                    ui,
                    Glyph::List,
                    "Show apps as a table",
                    vec2(34.0, 34.0),
                    self.state.settings.view == "table",
                )
                .clicked()
                {
                    self.state.settings.view = "table".into();
                }
                if style::icon_button(
                    ui,
                    Glyph::Grid,
                    "Show apps as cards",
                    vec2(34.0, 34.0),
                    self.state.settings.view == "grid",
                )
                .clicked()
                {
                    self.state.settings.view = "grid".into();
                }
                ui.add_space(12.0);
                ui.add_sized(
                    [200.0, 34.0],
                    TextEdit::singleline(&mut self.search)
                        .id(self.search_id)
                        .hint_text(i18n::tr(&self.language, "Search apps"))
                        .margin(vec2(10.0, 8.0)),
                )
                .on_hover_text("Search by name, package ID or description · Ctrl+F");
                ui.add_space(8.0);
                let label = self.sort_label().to_string();
                ComboBox::from_id_salt("sort")
                    .width(190.0)
                    .height(200.0)
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        for (id, key) in [
                            ("name", "Name (A–Z)"),
                            ("name-desc", "Name (Z–A)"),
                            ("frequent", "Frequently used"),
                            ("released", "Recently released"),
                            ("status", "Status"),
                        ] {
                            ui.selectable_value(
                                &mut self.state.settings.sort,
                                id.into(),
                                i18n::tr(&self.language, key),
                            );
                        }
                    });
                if ui.available_width() > 60.0 {
                    ui.add_space(8.0);
                    Frame::new()
                        .fill(p.well)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin {
                            left: 8,
                            right: 8,
                            top: 4,
                            bottom: 4,
                        })
                        .show(ui, |ui| {
                            ui.label(style::hud(self.t("Sort"), p.faint, false));
                        });
                }
            });
        });
        ui.add_space(18.0);
    }
    fn sort_label(&self) -> &str {
        self.t(match self.state.settings.sort.as_str() {
            "name-desc" => "Name (Z–A)",
            "frequent" => "Frequently used",
            "released" => "Recently released",
            "status" => "Status",
            _ => "Name (A–Z)",
        })
    }
    fn filtered(&self) -> Vec<CatalogApp> {
        let q = self.search.to_lowercase();
        let mut apps: Vec<_> = model::catalog()
            .iter()
            .filter(|a| {
                self.state.settings.hidden.contains(&a.id) == self.hidden
                    && (!a.community || !self.state.settings.hide_community)
                    && (q.is_empty()
                        || format!("{} {} {} {}", a.id, a.name, a.technical_name, a.tagline)
                            .to_lowercase()
                            .contains(&q))
            })
            .cloned()
            .collect();
        apps.sort_by(|a, b| {
            self.state
                .installed
                .contains_key(&b.id)
                .cmp(&self.state.installed.contains_key(&a.id))
                .then_with(|| {
                    match self.state.settings.sort.as_str() {
                        "name-desc" => b.name.cmp(&a.name),
                        "frequent" => self
                            .state
                            .settings
                            .launches
                            .get(&b.id)
                            .unwrap_or(&0)
                            .cmp(self.state.settings.launches.get(&a.id).unwrap_or(&0)),
                        "released" => self
                            .state
                            .releases
                            .get(&b.id)
                            .map(|r| &r.published_at)
                            .cmp(&self.state.releases.get(&a.id).map(|r| &r.published_at)),
                        "status" => self
                            .update_available(&b.id)
                            .cmp(&self.update_available(&a.id)),
                        _ => a.name.cmp(&b.name),
                    }
                    .then(a.name.cmp(&b.name))
                })
        });
        apps
    }
    fn catalog(&mut self, ui: &mut Ui) {
        self.banner(ui);
        self.toolbar(ui);
        let apps = self.filtered();
        if model::catalog().is_empty() {
            ui.add_space(100.0);
            ui.vertical_centered(|ui| {
                ui.heading(self.t("No apps configured"));
                ui.add_space(12.0);
                ui.label(self.t("Apps you publish will appear here."));
            });
            return;
        }
        if apps.is_empty() {
            ui.add_space(100.0);
            ui.vertical_centered(|ui| {
                ui.heading(self.t("No matching apps"));
                ui.add_space(12.0);
                if style::button(ui, self.t("Clear search"), 180.0, false).clicked() {
                    self.search.clear();
                    self.hidden = false;
                }
            });
            return;
        }
        ScrollArea::vertical()
            .id_salt("catalog-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.state.settings.view == "table" {
                    self.table(ui, &apps);
                } else {
                    let cols = (ui.available_width() / style::CARD_MIN).floor().max(1.0) as usize;
                    let width = (ui.available_width() + cols as f32 - 1.0) / cols as f32;
                    let rows = apps.len().div_ceil(cols);
                    let (area, _) = ui.allocate_exact_size(
                        vec2(
                            ui.available_width(),
                            rows as f32 * (style::CARD_HEIGHT - 1.0) + 1.0,
                        ),
                        Sense::hover(),
                    );
                    for (i, a) in apps.iter().enumerate() {
                        let r = Rect::from_min_size(
                            area.min
                                + vec2(
                                    (i % cols) as f32 * (width - 1.0),
                                    (i / cols) as f32 * (style::CARD_HEIGHT - 1.0),
                                ),
                            vec2(width, style::CARD_HEIGHT),
                        );
                        if ui.is_rect_visible(r) {
                            ui.push_id(&a.id, |ui| self.card(ui, a, r));
                        }
                    }
                }
            });
    }
    fn version_label(&self, id: &str) -> String {
        self.state
            .releases
            .get(id)
            .map(|r| r.tag.clone())
            .or_else(|| {
                self.state
                    .installed
                    .get(id)
                    .map(|i| i.version.clone())
                    .filter(|s| !s.is_empty())
            })
            .map(|v| {
                if v.starts_with('v') {
                    v
                } else {
                    format!("v{v}")
                }
            })
            .unwrap_or_else(|| {
                if self.checking {
                    "CHECKING…".into()
                } else {
                    "RELEASES".into()
                }
            })
    }
    fn card(&mut self, ui: &mut Ui, a: &CatalogApp, r: Rect) {
        let p = Palette::get(ui.ctx());
        let color = Color32::from_rgb(a.color[0], a.color[1], a.color[2]);
        let hovered = ui.rect_contains_pointer(r);
        style::paint_surface(ui.painter(), r, p, hovered);
        ui.painter()
            .hline(r.x_range(), r.top() + 40.0, Stroke::new(1.0_f32, p.line));
        let version = self.version_label(&a.id);
        style::paint_hud(
            ui,
            r.min + vec2(20.0, 14.0),
            &version,
            style::readable_color(
                color,
                if hovered { p.surface_hi } else { p.surface },
                p.text,
            ),
        );
        let version_r = Rect::from_min_size(r.min + vec2(12.0, 0.0), vec2(140.0, 40.0));
        let vr = ui.interact(version_r, ui.id().with("version"), Sense::click());
        vr.widget_info(|| {
            WidgetInfo::labeled(
                WidgetType::Button,
                true,
                format!("{} {}", a.name, self.t("Release history")),
            )
        });
        if vr.has_focus() {
            style::focus_ring(ui, version_r);
        }
        if vr.on_hover_text(self.t("Release history")).clicked() {
            self.open_history(&a.id);
        }
        let github = Rect::from_min_size(r.right_top() - vec2(96.0, 0.0), vec2(88.0, 40.0));
        let response = ui
            .interact(github, ui.id().with("github"), Sense::click())
            .on_hover_text(format!("https://github.com/{}", a.repo));
        response.widget_info(|| {
            WidgetInfo::labeled(WidgetType::Link, true, format!("{} GitHub", a.name))
        });
        if response.has_focus() {
            style::focus_ring(ui, github);
        }
        style::paint_hud(
            ui,
            github.min + vec2(12.0, 14.0),
            "GITHUB",
            if response.hovered() {
                p.accent
            } else {
                p.muted
            },
        );
        style::glyph(
            ui.painter(),
            github.right_top() + vec2(-9.0, 20.0),
            9.0,
            Glyph::External,
            p.muted,
        );
        if response.clicked() {
            self.open_url(&format!("https://github.com/{}", a.repo));
        }
        let inner = r.shrink2(vec2(20.0, 20.0));
        let icon = Rect::from_min_size(pos2(inner.left(), r.top() + 58.0), vec2(56.0, 56.0));
        let idx = model::catalog()
            .iter()
            .position(|x| x.id == a.id)
            .unwrap_or(0);
        style::app_icon(ui.painter(), icon, a.color, idx);
        let title_r = Rect::from_min_max(
            pos2(icon.right() + 14.0, icon.top()),
            pos2(inner.right(), icon.bottom()),
        );
        let response = ui
            .interact(title_r, ui.id().with("details"), Sense::click())
            .on_hover_text(format!("{} · {}", a.technical_name, a.repo));
        response.widget_info(|| {
            WidgetInfo::labeled(
                WidgetType::Button,
                true,
                format!("{} {}", a.name, self.t("Details")),
            )
        });
        if response.has_focus() {
            style::focus_ring(ui, title_r);
        }
        if response.clicked() {
            self.page = Some(a.id.clone());
        }
        let mut job = egui::text::LayoutJob::simple(
            a.name.clone(),
            style::display(22.0),
            p.text,
            title_r.width(),
        );
        job.wrap.max_rows = 1;
        ui.painter().galley(
            title_r.min + vec2(0.0, 3.0),
            ui.fonts(|f| f.layout_job(job)),
            p.text,
        );
        let mut job = egui::text::LayoutJob::simple(
            a.tagline.clone(),
            FontId::proportional(14.0),
            p.muted,
            title_r.width(),
        );
        job.wrap.max_rows = 1;
        ui.painter().galley(
            title_r.min + vec2(0.0, 34.0),
            ui.fonts(|f| f.layout_job(job)),
            p.muted,
        );
        let body = Rect::from_min_max(
            pos2(inner.left(), r.top() + 136.0),
            pos2(inner.right(), r.bottom() - 78.0),
        );
        ui.scope_builder(UiBuilder::new().max_rect(body), |ui| {
            ui.label(
                RichText::new(a.description.as_str())
                    .size(13.0)
                    .color(p.muted),
            );
            if let Some(error) = pending_msi_removal_error(&self.state, &a.id) {
                ui.label(RichText::new(error).size(12.0).color(p.error));
            }
            if let Some(release) = self.state.releases.get(&a.id)
                && let Ok(date) = chrono::DateTime::parse_from_rfc3339(&release.published_at)
            {
                ui.label(
                    RichText::new(format!(
                        "{}: {}",
                        self.t("Last updated"),
                        date.format("%b %-d, %Y")
                    ))
                    .size(12.0)
                    .color(p.faint),
                );
            }
            if a.community {
                ui.label(style::hud(self.t("Community"), p.accent, false));
            }
            if let Some(error) = self.errors.get(&a.id) {
                ui.add(
                    Label::new(
                        RichText::new("Release check unavailable")
                            .size(12.0)
                            .color(p.error),
                    )
                    .truncate(),
                )
                .on_hover_text(error);
            }
        });
        let actions = Rect::from_min_max(
            pos2(inner.left(), r.bottom() - 54.0),
            pos2(inner.right(), r.bottom() - 20.0),
        );
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(actions)
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                if self.jobs.contains_key(&a.id) {
                    self.progress(ui, &a.id, actions.width());
                } else {
                    let installed = self.state.installed.contains_key(&a.id);
                    let update = self.update_available(&a.id);
                    let pending = self.state.pending_msi_removals.contains(&a.id);
                    let label = self
                        .t(if pending {
                            "Restart required"
                        } else if update {
                            "Update"
                        } else if installed {
                            "Open"
                        } else if self.state.releases.contains_key(&a.id) {
                            "Install"
                        } else {
                            "Details"
                        })
                        .to_string();
                    if style::button(ui, &label, (actions.width() - 44.0).max(80.0), !installed)
                        .clicked()
                    {
                        self.primary(&a.id);
                    }
                    let menu = ui.add_sized([36.0, 34.0], Button::new("…"));
                    menu.widget_info(|| {
                        WidgetInfo::labeled(WidgetType::Button, true, "More actions")
                    });
                    if menu.has_focus() {
                        style::focus_ring(ui, menu.rect);
                    }
                    style::glyph(ui.painter(), menu.rect.center(), 14.0, Glyph::More, p.muted);
                    egui::popup_below_widget(
                        ui,
                        ui.id().with("more-popup"),
                        &menu,
                        PopupCloseBehavior::CloseOnClickOutside,
                        |ui| self.app_menu(ui, a),
                    );
                    if menu.clicked() {
                        ui.memory_mut(|m| m.toggle_popup(ui.id().with("more-popup")));
                    }
                    menu.on_hover_text("More actions");
                }
            },
        );
    }
    fn app_menu(&mut self, ui: &mut Ui, a: &CatalogApp) {
        ui.set_min_width(200.0);
        if ui.button(self.t("Details")).clicked() {
            self.page = Some(a.id.clone());
            ui.close_menu();
        }
        if ui.button(self.t("Release history")).clicked() {
            self.open_history(&a.id);
            ui.close_menu();
        }
        if let Some(installed) = self.state.installed.get(&a.id).cloned() {
            ui.add_enabled(
                !self.state.pending_msi_removals.contains(&a.id),
                Button::new(self.t("Open")),
            )
            .clicked()
            .then(|| {
                self.open_installed(&a.id);
                ui.close_menu();
            });
            if ui.button("Open install folder").clicked() {
                self.open_path(&installed.root);
                ui.close_menu();
            }
            ui.add_enabled(
                !self.state.pending_msi_removals.contains(&a.id) && !self.jobs.contains_key(&a.id),
                Button::new(self.t("Remove")),
            )
            .clicked()
            .then(|| {
                self.dialog = Some(Dialog::Remove(a.id.clone()));
                ui.close_menu();
            });
            ui.separator();
        }
        let hidden = self.state.settings.hidden.contains(&a.id);
        if ui
            .button(self.t(if hidden { "Unhide" } else { "Hide" }))
            .clicked()
        {
            if hidden {
                self.state.settings.hidden.remove(&a.id);
            } else {
                self.state.settings.hidden.insert(a.id.clone());
            }
            ui.close_menu();
        }
    }
    fn progress(&mut self, ui: &mut Ui, id: &str, width: f32) {
        let lang = self.language.clone();
        let j = self.jobs.get_mut(id).unwrap();
        let paused = j.control.paused.load(Ordering::Relaxed);
        let fraction = if j.total > 0 {
            j.downloaded as f32 / j.total as f32
        } else {
            0.0
        };
        let text = if paused {
            i18n::tr(&lang, "Pause").to_string()
        } else if j.total > 0 {
            format!("{:.0}% · {}", fraction * 100.0, j.phase)
        } else {
            j.phase.clone()
        };
        let bar_width = if j.cancellable {
            (width - 104.0).max(60.0)
        } else {
            width
        };
        ui.add_sized([bar_width, 34.0], ProgressBar::new(fraction).text(text));
        if j.cancellable {
            if ui
                .add_sized([48.0, 34.0], Button::new(if paused { "▶" } else { "Ⅱ" }))
                .on_hover_text(i18n::tr(&lang, if paused { "Resume" } else { "Pause" }))
                .clicked()
            {
                j.control.paused.store(!paused, Ordering::Relaxed);
            }
            if style::icon_button(
                ui,
                Glyph::Close,
                i18n::tr(&lang, "Cancel"),
                vec2(32.0, 34.0),
                false,
            )
            .clicked()
            {
                j.control.cancelled.store(true, Ordering::Relaxed);
                j.phase = "Cancelling…".into();
            }
        }
    }
    fn table(&mut self, ui: &mut Ui, apps: &[CatalogApp]) {
        let p = Palette::get(ui.ctx());
        let width = ui.available_width();
        let name_w = (width * 0.34).max(230.0);
        let col = (width - name_w - 160.0) / 3.0;
        let (r, _) = ui.allocate_exact_size(vec2(width, 40.0), Sense::hover());
        ui.painter().rect_filled(r, 12, p.surface_hi);
        ui.painter()
            .rect_stroke(r, 12, Stroke::new(1.0_f32, p.line), StrokeKind::Inside);
        for (x, label, sort) in [
            (20.0, "Application", "name"),
            (name_w, "Installed", "status"),
            (name_w + col, "Latest", "released"),
            (name_w + 2.0 * col, "Status", "status"),
        ] {
            let resp = ui.interact(
                Rect::from_min_size(
                    r.min + vec2(x - 8.0, 0.0),
                    vec2((col - 4.0).max(90.0), 40.0),
                ),
                ui.id().with(label),
                Sense::click(),
            );
            style::paint_hud(ui, r.min + vec2(x, 14.0), self.t(label), p.muted);
            if resp.clicked() {
                self.state.settings.sort =
                    if sort == "name" && self.state.settings.sort == "name" {
                        "name-desc"
                    } else {
                        sort
                    }
                    .into();
            }
        }
        for a in apps {
            ui.push_id(&a.id, |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(width, 76.0), Sense::hover());
                let hovered = ui.rect_contains_pointer(r);
                ui.painter()
                    .rect_filled(r, 10, if hovered { p.surface_hi } else { p.surface });
                ui.painter().rect_stroke(
                    r,
                    10,
                    Stroke::new(1.0_f32, if hovered { p.strong } else { p.line }),
                    StrokeKind::Inside,
                );
                let idx = model::catalog()
                    .iter()
                    .position(|x| x.id == a.id)
                    .unwrap_or(0);
                style::app_icon(
                    ui.painter(),
                    Rect::from_min_size(r.min + vec2(16.0, 16.0), vec2(44.0, 44.0)),
                    a.color,
                    idx,
                );
                ui.painter().text(
                    r.min + vec2(74.0, 25.0),
                    Align2::LEFT_CENTER,
                    &a.name,
                    style::display(18.0),
                    p.text,
                );
                ui.painter().text(
                    r.min + vec2(74.0, 49.0),
                    Align2::LEFT_CENTER,
                    &a.id,
                    FontId::proportional(12.0),
                    p.muted,
                );
                if ui
                    .interact(
                        Rect::from_min_size(r.min, vec2(name_w - 8.0, 76.0)),
                        ui.id().with("name"),
                        Sense::click(),
                    )
                    .clicked()
                {
                    self.page = Some(a.id.clone());
                }
                ui.painter().text(
                    r.min + vec2(name_w, 38.0),
                    Align2::LEFT_CENTER,
                    self.state
                        .installed
                        .get(&a.id)
                        .map(|i| i.version.as_str())
                        .filter(|v| !v.is_empty())
                        .unwrap_or("—"),
                    style::mono(12.0),
                    p.muted,
                );
                ui.painter().text(
                    r.min + vec2(name_w + col, 38.0),
                    Align2::LEFT_CENTER,
                    self.state
                        .releases
                        .get(&a.id)
                        .map(|i| i.tag.as_str())
                        .unwrap_or("—"),
                    style::mono(12.0),
                    p.muted,
                );
                let installed = self.state.installed.contains_key(&a.id);
                let update = self.update_available(&a.id);
                let pending = self.state.pending_msi_removals.contains(&a.id);
                let status = self.t(if pending {
                    "Restart required"
                } else if update {
                    "Update"
                } else if installed {
                    "Installed"
                } else {
                    "Not installed"
                });
                ui.painter().text(
                    r.min + vec2(name_w + 2.0 * col, 38.0),
                    Align2::LEFT_CENTER,
                    status,
                    FontId::proportional(12.0),
                    if pending {
                        p.error
                    } else if update {
                        p.accent
                    } else if installed {
                        p.good
                    } else {
                        p.muted
                    },
                );
                let rect =
                    Rect::from_min_size(r.right_top() - vec2(152.0, -21.0), vec2(140.0, 34.0));
                ui.scope_builder(
                    UiBuilder::new()
                        .max_rect(rect)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| {
                        if self.jobs.contains_key(&a.id) {
                            ui.spinner();
                            ui.label("Working…");
                        } else {
                            if style::button(
                                ui,
                                self.t(if pending {
                                    "Restart required"
                                } else if update {
                                    "Update"
                                } else if installed {
                                    "Open"
                                } else {
                                    "Install"
                                }),
                                100.0,
                                !installed,
                            )
                            .clicked()
                            {
                                self.primary(&a.id);
                            }
                            ui.menu_button("…", |ui| self.app_menu(ui, a));
                        }
                    },
                );
            });
        }
    }
    fn details(&mut self, ui: &mut Ui, id: &str) {
        let Some(a) = model::app(id) else {
            return;
        };
        let p = Palette::get(ui.ctx());
        ui.horizontal(|ui| {
            if style::icon_button(ui, Glyph::Back, self.t("Back"), vec2(34.0, 34.0), false)
                .clicked()
            {
                self.page = None;
            }
            ui.label(style::hud("ALL APPLICATIONS", p.muted, false));
        });
        ui.add_space(18.0);
        ScrollArea::vertical()
            .id_salt("detail-page")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                style::surface_frame(p)
                    .inner_margin(Margin::same(24))
                    .show(ui, |ui| {
                        style::paint_orbit(
                            ui.painter(),
                            ui.max_rect().right_center() + vec2(-24.0, 0.0),
                            88.0,
                            p,
                        );
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(80.0, 80.0), Sense::hover());
                            let idx = model::catalog()
                                .iter()
                                .position(|x| x.id == id)
                                .unwrap_or(0);
                            style::app_icon(ui.painter(), r, a.color, idx);
                            ui.add_space(8.0);
                            ui.vertical(|ui| {
                                ui.label(RichText::new(a.name.as_str()).font(style::display(32.0)));
                                ui.label(RichText::new(a.tagline.as_str()).color(p.muted));
                                ui.label(style::hud(&self.version_label(id), p.accent, false));
                            });
                        });
                        ui.add_space(24.0);
                        ui.separator();
                        ui.add_space(16.0);
                        ui.horizontal_wrapped(|ui| {
                            if self.jobs.contains_key(id) {
                                self.progress(ui, id, 400.0);
                            } else if style::button(
                                ui,
                                self.t(if self.state.pending_msi_removals.contains(id) {
                                    "Restart required"
                                } else if self.update_available(id) {
                                    "Update"
                                } else if self.state.installed.contains_key(id) {
                                    "Open"
                                } else {
                                    "Install"
                                }),
                                180.0,
                                true,
                            )
                            .clicked()
                            {
                                self.primary(id);
                            }
                            if style::button(ui, self.t("Release history"), 190.0, false).clicked()
                            {
                                self.open_history(id);
                            }
                            if style::button(ui, "GitHub ↗", 130.0, false).clicked() {
                                self.open_url(&format!("https://github.com/{}", a.repo));
                            }
                            ui.menu_button("More…", |ui| self.app_menu(ui, &a));
                        });
                        ui.add_space(24.0);
                        if ui.available_width() > 800.0 {
                            ui.columns(2, |cols| {
                                self.detail_facts(&mut cols[0], &a);
                                self.notes(&mut cols[1], id);
                            });
                        } else {
                            self.detail_facts(ui, &a);
                            self.notes(ui, id);
                        }
                    });
            });
    }
    fn detail_facts(&mut self, ui: &mut Ui, a: &CatalogApp) {
        let p = Palette::get(ui.ctx());
        style::section(ui, self.t("About"), |ui| {
            ui.label(a.description.as_str());
            ui.add_space(12.0);
            ui.label(
                RichText::new(format!(
                    "Package: {}\nRepository: {}\nWindows · x64",
                    a.id, a.repo
                ))
                .color(p.muted),
            );
        });
        let installed = self.state.installed.get(&a.id).cloned();
        style::section(ui, self.t("Installed"), |ui| {
            if let Some(i) = installed {
                ui.label(format!(
                    "{} · {}",
                    if i.version.is_empty() {
                        "Version not reported"
                    } else {
                        &i.version
                    },
                    i.kind.to_uppercase()
                ));
                ui.add(Label::new(RichText::new(i.root.to_string_lossy()).size(12.0)).wrap());
                if let Some(error) = pending_msi_removal_error(&self.state, &a.id) {
                    ui.label(RichText::new(error).color(p.error));
                }
            } else {
                ui.label(self.t("Not installed"));
            }
        });
        let title = self.t("Version track").to_string();
        style::section(ui, &title, |ui| self.track(ui, &a.id));
    }
    fn notes(&self, ui: &mut Ui, id: &str) {
        style::section(ui, self.t("Release notes"), |ui| {
            if let Some(r) = self.state.releases.get(id) {
                ui.label(RichText::new(&r.tag).strong());
                ui.add_space(8.0);
                notes_text(ui, &r.notes);
            } else {
                ui.label(if self.checking {
                    "Fetching release information…"
                } else {
                    "No release information is cached. Refresh to check again."
                });
            }
        });
    }
    fn track(&mut self, ui: &mut Ui, id: &str) {
        let mut track = self
            .state
            .settings
            .tracks
            .get(id)
            .cloned()
            .unwrap_or_else(|| "stable".into());
        let old = track.clone();
        let lang = self.language.clone();
        let combo = ComboBox::from_id_salt(("track", id))
            .width(ui.available_width())
            .selected_text(i18n::tr(
                &lang,
                match track.as_str() {
                    "nightly" => "Nightly",
                    "pinned" => "Pinned",
                    _ => "Stable",
                },
            ))
            .show_ui(ui, |ui| {
                for (v, l) in [
                    ("stable", "Stable"),
                    ("nightly", "Nightly"),
                    ("pinned", "Pinned"),
                ] {
                    ui.selectable_value(&mut track, v.into(), i18n::tr(&lang, l));
                }
            });
        if combo.response.has_focus() {
            style::focus_ring(ui, combo.response.rect);
        }
        self.state.settings.tracks.insert(id.into(), track.clone());
        if track == "pinned" {
            let label = ui.label("Release tag");
            ui.add(
                TextEdit::singleline(self.state.settings.pinned.entry(id.into()).or_default())
                    .hint_text("v1.2.3")
                    .desired_width(ui.available_width()),
            )
            .labelled_by(label.id);
            if style::button(ui, "Apply version", 150.0, false).clicked() {
                self.check();
            }
        }
        if old != track && track != "pinned" {
            self.check();
        }
    }

    fn dialogs(&mut self, ctx: &Context) {
        let Some(dialog) = self.dialog.clone() else {
            return;
        };
        let p = Palette::get(ctx);
        let frame = Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0_f32, p.strong))
            .corner_radius(CornerRadius::same(20))
            .inner_margin(Margin::ZERO)
            .shadow(Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 0,
                color: Color32::from_black_alpha(45),
            });
        let modal=Modal::new(Id::new("launcher-modal")).frame(frame).show(ctx,|ui|{
            match dialog.clone() {
                Dialog::Settings=>self.settings(ui),
                Dialog::History(id)=>self.history_dialog(ui,&id),
                Dialog::Remove(id)=>{
                    Frame::new().inner_margin(Margin::same(24)).show(ui,|ui|{
                        ui.set_width(480.0_f32.min(ctx.screen_rect().width()-88.0));
                        ui.label(RichText::new(format!("{} {}?",self.t("Remove"),model::app(&id).map_or_else(|| id.clone(),|a|a.name))).font(style::display(22.0)));
                        ui.add_space(16.0);ui.label("The application will be uninstalled. Documents stored outside its installation folder are kept.");ui.add_space(20.0);
                        let pending = pending_msi_removal_error(&self.state,&id);
                        let busy = self.jobs.contains_key(&id);
                        if let Some(error) = &pending { ui.label(RichText::new(error).color(p.error)); }
                        ui.horizontal(|ui|{
                            if style::button(ui,self.t("Cancel"),110.0,false).clicked(){self.dialog=None;}
                            ui.add_enabled(pending.is_none() && !busy, |ui: &mut Ui| {
                                style::button(ui, self.t("Remove"), 130.0, true)
                            }).clicked().then(||{
                                self.remove(&id);
                                self.dialog=None;
                            });
                        });
                    });
                }
                Dialog::Rollback(tag) => {
                    Frame::new().inner_margin(Margin::same(24)).show(ui, |ui| {
                        ui.set_width(520.0_f32.min(ctx.screen_rect().width() - 88.0));
                        ui.heading(format!("Roll back to {tag}?"));
                        ui.add_space(16.0);
                        ui.label(
                            "This rolls back only to the immediately previous stable release (N-1).",
                        );
                        ui.add_space(10.0);
                        ui.label("Your preferences, state, and user apps will be preserved.");
                        ui.add_space(10.0);
                        ui.label("Rollback is not automatic.");
                        ui.add_space(10.0);
                        ui.label(
                            "The rollback MSI will be downloaded and verified with SHA-256 before installation.",
                        );
                        ui.add_space(20.0);
                        ui.horizontal(|ui| {
                            let cancel = ui
                                .add_sized([110.0, style::CONTROL], Button::new(self.t("Cancel")));
                            if cancel.has_focus() {
                                style::focus_ring(ui, cancel.rect);
                            }
                            if cancel.clicked() {
                                self.dialog = None;
                            }
                            let can_prepare =
                                self.self_update
                                    .can_prepare(updater::UpdateIntent::Rollback);
                            let confirm = ui.add_enabled(can_prepare, |ui: &mut Ui| {
                                ui.add_sized(
                                    [180.0, style::CONTROL],
                                    Button::new(
                                        RichText::new("Confirm rollback").color(p.on_inverted),
                                    )
                                    .fill(p.blue)
                                    .corner_radius(CornerRadius::same(10)),
                                )
                            });
                            if confirm.has_focus() {
                                style::focus_ring(ui, confirm.rect);
                            }
                            if confirm.clicked() {
                                match self.self_update.prepare(
                                    &self.state.settings.self_update_repo,
                                    &self.data,
                                    updater::UpdateIntent::Rollback,
                                ) {
                                    Ok(true) => self.dialog = None,
                                    Ok(false) => {}
                                    Err(error) => self.message(error, true),
                                }
                            }
                        });
                    });
                }
                Dialog::About=>{
                    Frame::new().inner_margin(Margin::same(24)).show(ui,|ui|{
                        ui.set_width(480.0_f32.min(ctx.screen_rect().width()-88.0));
                        ui.heading(format!("Xinghe Launcher {}", env!("CARGO_PKG_VERSION")));ui.add_space(14.0);
                        ui.label("An independently implemented Windows application catalog and package manager. Geometric artwork and interface branding created for Xinghe.");
                        ui.add_space(10.0);ui.label("The listed packages are supplied by their respective upstream developers. Package IDs and repository links identify the actual software.");
                        ui.add_space(10.0);ui.label("Built with Rust and egui. Typography: Inter, Archivo and Geist Mono (SIL Open Font License). See CREDITS.md for attribution.");
                        ui.add_space(18.0);if style::button(ui,self.t("Done"),100.0,true).clicked(){self.dialog=None;}
                    });
                }
                Dialog::TrayHint=>{
                    Frame::new().inner_margin(Margin::same(24)).show(ui,|ui|{
                        ui.set_width(450.0_f32.min(ctx.screen_rect().width()-88.0));ui.heading(self.t("Running in the background"));ui.add_space(12.0);
                        ui.label("Xinghe Launcher can keep checking for updates in the system tray. Use the tray menu to reopen it or quit.");ui.add_space(20.0);
                        ui.horizontal(|ui|{
                            if style::button(ui,self.t("Done"),100.0,true).clicked(){
                                self.state.settings.dismissed_notices.insert("tray-hint".into());
                                self.dirty=true;
                                self.dialog=None;
                                self.set_window_hidden(ctx,true);
                                self.save_now();
                            }
                            if style::button(ui,self.t("Quit launcher"),180.0,false).clicked(){self.quit(ctx);}
                        });
                    });
                }
            }
        });
        if self.dialog.as_ref() == Some(&dialog) && modal.should_close() {
            if matches!(dialog, Dialog::Settings) {
                self.save_now();
            }
            self.dialog = None;
        }
    }
    fn settings(&mut self, ui: &mut Ui) {
        let p = Palette::get(ui.ctx());
        let size = ui.ctx().screen_rect().size();
        let width = (size.x - 64.0).min(1000.0);
        let height = (size.y - 64.0).min(820.0);
        ui.set_width(width);
        Frame::new().inner_margin(Margin::same(24)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(60.0, 56.0), Sense::hover());
                style::paint_logo(ui.painter(), r.center(), 56.0);
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(self.t("Settings")).font(style::display(26.0)));
                    ui.label(
                        RichText::new(format!("Xinghe Launcher {}", env!("CARGO_PKG_VERSION")))
                            .color(p.muted),
                    );
                });
            });
        });
        ui.separator();
        ScrollArea::vertical()
            .id_salt("settings-scroll")
            .max_height((height - 186.0).max(180.0))
            .min_scrolled_height((height - 186.0).max(180.0))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                Frame::new().inner_margin(Margin::same(24)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if width >= 760.0 {
                        ui.columns(2, |cols| {
                            self.settings_left(&mut cols[0]);
                            self.settings_right(&mut cols[1]);
                        });
                    } else {
                        self.settings_left(ui);
                        self.settings_right(ui);
                    }
                });
            });
        ui.separator();
        Frame::new()
            .inner_margin(Margin::symmetric(24, 16))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if style::button(ui, self.t("Quit launcher"), 220.0, false).clicked() {
                        self.quit(ui.ctx());
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if style::button(ui, self.t("Done"), 90.0, true).clicked() {
                            self.dialog = None;
                            self.save_now();
                        }
                    });
                });
            });
    }
    fn settings_left(&mut self, ui: &mut Ui) {
        let lang = self.language.clone();
        let t = |k| i18n::tr(&lang, k);
        let p = Palette::get(ui.ctx());
        style::section(ui, t("Language"), |ui| {
            let combo = ComboBox::from_id_salt("language")
                .width(ui.available_width())
                .selected_text(
                    i18n::LANGUAGES
                        .iter()
                        .find(|(c, _)| *c == self.state.settings.language)
                        .map_or("Auto", |(_, l)| *l),
                )
                .show_ui(ui, |ui| {
                    for (code, label) in i18n::LANGUAGES {
                        ui.selectable_value(
                            &mut self.state.settings.language,
                            code.to_string(),
                            *label,
                        );
                    }
                });
            if combo.response.has_focus() {
                style::focus_ring(ui, combo.response.rect);
            }
        });
        style::section(ui, t("Diagnostics"), |ui| {
            let status = diagnostics::status();
            ui.label(diagnostics_status_text(&status, &lang));
            ui.horizontal_wrapped(|ui| {
                if style::button(ui, t("Copy diagnostics"), 190.0, false).clicked() {
                    self.copy_diagnostics();
                }
                if style::button(ui, t("Open log folder"), 190.0, false).clicked() {
                    self.open_log_folder();
                }
            });
        });
        style::section(ui, t("Updates"), |ui| {
            ui.label(t("Check for updates"));
            let schedule = ComboBox::from_id_salt("check-schedule")
                .width(ui.available_width())
                .selected_text(t(if self.state.settings.automatic_checks {
                    "Automatically"
                } else {
                    "Only when I ask"
                }))
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.state.settings.automatic_checks,
                        true,
                        t("Automatically"),
                    );
                    ui.selectable_value(
                        &mut self.state.settings.automatic_checks,
                        false,
                        t("Only when I ask"),
                    );
                });
            if schedule.response.has_focus() {
                style::focus_ring(ui, schedule.response.rect);
            }
            let auto_install = ui.checkbox(
                &mut self.state.settings.auto_install,
                t("Automatic installation"),
            );
            if auto_install.has_focus() {
                style::focus_ring(ui, auto_install.rect);
            }
            if auto_install.changed() && self.state.settings.auto_install {
                self.update_all();
            }
            let notifications = ui.checkbox(
                &mut self.state.settings.notifications,
                t("Update notifications"),
            );
            if notifications.has_focus() {
                style::focus_ring(ui, notifications.rect);
            }
            let prereleases = ui.checkbox(
                &mut self.state.settings.prereleases,
                t("Include pre-releases"),
            );
            if prereleases.has_focus() {
                style::focus_ring(ui, prereleases.rect);
            }
            if prereleases.changed() {
                self.check();
            }
            ui.add_space(8.0);
            ui.label(t("Version track"));
            self.track(ui, model::LAUNCHER_ID);
            ui.add_space(6.0);
            ui.label(
                RichText::new(t("Automatic checks run every 12 minutes."))
                    .size(12.0)
                    .color(p.muted),
            );
        });
        style::section(ui, t("Appearance"), |ui| {
            ui.horizontal_wrapped(|ui| {
                for (id, key) in [
                    ("system", "Match system"),
                    ("light", "Light"),
                    ("dark", "Dark"),
                ] {
                    let theme =
                        ui.selectable_value(&mut self.state.settings.theme, id.into(), t(key));
                    if theme.has_focus() {
                        style::focus_ring(ui, theme.rect);
                    }
                }
            });
            let hide_community = ui.checkbox(
                &mut self.state.settings.hide_community,
                t("Hide community apps"),
            );
            if hide_community.has_focus() {
                style::focus_ring(ui, hide_community.rect);
            }
        });
    }
    fn settings_right(&mut self, ui: &mut Ui) {
        let lang = self.language.clone();
        let t = |k| i18n::tr(&lang, k);
        let p = Palette::get(ui.ctx());
        style::section(ui, t("Default install folder"), |ui| {
            ui.horizontal(|ui| {
                if ui
                    .add_sized(
                        [(ui.available_width() - 46.0).max(100.0), 34.0],
                        TextEdit::singleline(&mut self.folder_text)
                            .hint_text(t("System default"))
                            .margin(vec2(8.0, 8.0)),
                    )
                    .changed()
                {
                    self.state.settings.install_dir = PathBuf::from(self.folder_text.trim());
                }
                if style::icon_button(ui, Glyph::Folder, t("Browse"), vec2(34.0, 34.0), false)
                    .clicked()
                {
                    if let Err(error) = self.capabilities.require_package_mutation() {
                        self.message(error, true);
                    } else if let Some(path) = rfd::FileDialog::new()
                        .set_title(t("Default install folder"))
                        .pick_folder()
                    {
                        self.folder_text = path.to_string_lossy().into_owned();
                        self.state.settings.install_dir = path;
                    }
                }
            });
            ui.label(
                RichText::new(t(
                    "New installs use this folder. Updates stay in their current location.",
                ))
                .size(12.0)
                .color(p.muted),
            );
        });
        style::section(ui, t("Installing on Windows"), |ui| {
            let format = ComboBox::from_id_salt("package-format")
                .width(ui.available_width())
                .selected_text(if self.state.settings.package_format == "portable" {
                    t("Portable ZIP")
                } else {
                    t("Windows installer (MSI)")
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut self.state.settings.package_format,
                        "msi".into(),
                        t("Windows installer (MSI)"),
                    );
                    ui.selectable_value(
                        &mut self.state.settings.package_format,
                        "portable".into(),
                        t("Portable ZIP"),
                    );
                });
            if format.response.has_focus() {
                style::focus_ring(ui, format.response.rect);
            }
            ui.label(
                RichText::new(t("Updates keep the format used by the installed app."))
                    .size(12.0)
                    .color(p.muted),
            );
        });
        style::section(ui, t("Running in the background"), |ui| {
            let tray = ui.add_enabled(
                self.desktop.is_some() || self.options.screenshot.is_some(),
                Checkbox::new(&mut self.state.settings.close_to_tray, t("Close to tray")),
            );
            if tray.has_focus() {
                style::focus_ring(ui, tray.rect);
            }
            let old = self.state.settings.start_at_login;
            let login = ui.add_enabled(
                self.capabilities.allows_package_mutation(),
                Checkbox::new(&mut self.state.settings.start_at_login, t("Start at login")),
            );
            if login.has_focus() {
                style::focus_ring(ui, login.rect);
            }
            if login.changed()
                && let Err(e) = desktop::set_start_at_login(
                    self.state.settings.start_at_login,
                    self.capabilities,
                )
            {
                self.state.settings.start_at_login = old;
                self.message(e, true);
            }
        });
        style::section(ui, t("Xinghe Launcher updates"), |ui| {
            let label = ui.label(t("GitHub repository (owner/repository)"));
            ui.add(
                TextEdit::singleline(&mut self.state.settings.self_update_repo)
                    .desired_width(ui.available_width())
                    .hint_text(t("Configure your Xinghe release source")),
            )
            .labelled_by(label.id);
            ui.label(RichText::new(t("Set this after publishing Xinghe Launcher builds. Application updates use the repositories configured in the catalog.")).size(12.0).color(p.muted));
            if style::button(ui, t("Check for updates"), 230.0, false).clicked() {
                if self.state.settings.self_update_repo.trim().is_empty() {
                    self.message(
                        t("Enter the repository that publishes your Xinghe Launcher releases.")
                            .into(),
                        false,
                    );
                } else {
                    self.check();
                }
            }
            if !self.self_update.status.is_empty() {
                ui.label(&self.self_update.status);
            }
            let rollback_tag = self.self_update.rollback_tag().map(str::to_owned);
            if self
                .self_update
                .can_prepare(updater::UpdateIntent::Rollback)
                && let Some(tag) = rollback_tag
            {
                ui.add_space(6.0);
                let label = format!("{} {tag}", t("Rollback to"));
                if ui
                    .add_sized(
                        [230.0, style::CONTROL],
                        Button::new(&label)
                            .fill(p.surface)
                            .stroke(Stroke::new(1.0_f32, p.strong))
                            .corner_radius(CornerRadius::same(10)),
                    )
                    .clicked()
                {
                    self.dialog = Some(Dialog::Rollback(tag));
                }
            }
        });
    }
    fn history_dialog(&mut self, ui: &mut Ui, id: &str) {
        let p = Palette::get(ui.ctx());
        let size = ui.ctx().screen_rect().size();
        Frame::new().inner_margin(Margin::same(24)).show(ui, |ui| {
            ui.set_width((size.x - 112.0).min(850.0));
            ui.label(
                RichText::new(format!(
                    "{} · {}",
                    model::app(id).map_or_else(|| id.to_owned(), |a| a.name),
                    self.t("Release history")
                ))
                .font(style::display(26.0)),
            );
            ui.add_space(16.0);
            self.track(ui, id);
            ui.add_space(16.0);
            if self.history_loading.contains(id) {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Loading releases from GitHub…");
                });
            }
            let releases = self.history.get(id).cloned().unwrap_or_default();
            ScrollArea::vertical()
                .id_salt("release-history")
                .max_height((size.y - 290.0).max(150.0))
                .show(ui, |ui| {
                    if releases.is_empty() && !self.history_loading.contains(id) {
                        ui.label(
                            "No releases available. Refresh or open the upstream release page.",
                        );
                    }
                    for r in releases {
                        Frame::new()
                            .fill(p.surface)
                            .stroke(Stroke::new(1.0_f32, p.line))
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(Margin::same(14))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(&r.tag).font(style::display(20.0)));
                                    if r.prerelease {
                                        ui.label(style::hud("PRE-RELEASE", p.accent, false));
                                    }
                                    if style::button(ui, "Install this version", 210.0, false)
                                        .clicked()
                                    {
                                        self.install(id, r.clone());
                                        self.dialog = None;
                                    }
                                    if ui.button("Pin").clicked() {
                                        self.state
                                            .settings
                                            .tracks
                                            .insert(id.into(), "pinned".into());
                                        self.state.settings.pinned.insert(id.into(), r.tag.clone());
                                        self.state.releases.insert(id.into(), r.clone());
                                        self.dirty = true;
                                    }
                                });
                                ui.label(RichText::new(&r.published_at).size(12.0).color(p.muted));
                                CollapsingHeader::new(self.t("Release notes"))
                                    .id_salt(&r.tag)
                                    .show(ui, |ui| notes_text(ui, &r.notes));
                            });
                        ui.add_space(8.0);
                    }
                });
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                if style::button(ui, self.t("Done"), 100.0, true).clicked() {
                    self.dialog = None;
                }
                if !self.history_loading.contains(id)
                    && style::button(ui, "Refresh releases", 170.0, false).clicked()
                {
                    self.history.remove(id);
                    self.load_history(id);
                }
                if style::button(ui, "Releases on GitHub ↗", 230.0, false).clicked()
                    && let Some(a) = model::app(id)
                {
                    self.open_url(&format!("https://github.com/{}/releases", a.repo));
                }
            });
        });
    }
    fn toast(&mut self, ctx: &Context) {
        let Some((text, error, at)) = &self.toast else {
            return;
        };
        if !*error && at.elapsed() > Duration::from_secs(7) {
            self.toast = None;
            return;
        }
        let text = text.clone();
        let error = *error;
        let p = Palette::get(ctx);
        let mut dismiss = false;
        Area::new(Id::new("toast"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -46.0))
            .order(Order::Tooltip)
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, if error { p.error } else { p.accent }))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_max_width((ctx.screen_rect().width() - 90.0).min(640.0));
                        ui.horizontal(|ui| {
                            ui.add(Label::new(RichText::new(&text).size(13.0)).wrap());
                            dismiss = style::icon_button(
                                ui,
                                Glyph::Close,
                                "Dismiss message",
                                vec2(26.0, 26.0),
                                false,
                            )
                            .clicked();
                        });
                    });
            });
        if dismiss {
            self.toast = None;
        }
    }
    fn capture(&mut self, ctx: &Context) {
        // The requested screenshot is an explicit diagnostic output, not launcher persistence.
        if self.options.screenshot.is_none() {
            return;
        }
        self.frame += 1;
        if self.frame == 120 {
            ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
            self.screenshot_requested = true;
        }
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let path = self.options.screenshot.as_ref().unwrap();
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            let pixels: Vec<u8> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
            match image::save_buffer(
                path,
                &pixels,
                image.width() as u32,
                image.height() as u32,
                image::ColorType::Rgba8,
            ) {
                Ok(()) => {
                    println!(
                        "Screenshot: {} ({} × {}, frame {})",
                        path.display(),
                        image.width(),
                        image.height(),
                        self.frame
                    );
                }
                Err(e) => {
                    eprintln!("Screenshot failed: {e}");
                    drop(self.diagnostic.take());
                    std::process::exit(3);
                }
            }
            self.exit = true;
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if self.frame > 240 && self.screenshot_requested {
            eprintln!("Screenshot event timed out");
            drop(self.diagnostic.take());
            std::process::exit(4);
        }
        ctx.request_repaint_after(Duration::from_millis(16));
    }
}

fn window_menu_popup_id() -> Id {
    Id::new("window-menu-popup")
}

fn preserved_paths_text(preserved: &[PathBuf]) -> String {
    preserved
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

fn portable_installed_message(name: &str, preserved: &[PathBuf]) -> String {
    if preserved.is_empty() {
        format!("{name} is ready to open.")
    } else {
        format!(
            "{name} is ready to open. Previous installation preserved at: {}",
            preserved_paths_text(preserved)
        )
    }
}

fn installed_message(
    name: &str,
    preserved: &[PathBuf],
    recovery: &[backend::RecoveryNotice],
) -> (String, bool) {
    let mut message = portable_installed_message(name, preserved);
    let mut warning = false;
    if let Some((recovery_message, recovery_warning)) = discovery_recovery_message(recovery) {
        message.push(' ');
        message.push_str(&recovery_message);
        warning |= recovery_warning;
    }
    (message, warning)
}

fn portable_removed_message(preserved: &[PathBuf], warning: Option<&str>) -> (String, bool) {
    let mut message = "Application removed.".to_owned();
    if !preserved.is_empty() {
        message.push_str(&format!(
            " Preserved data: {}",
            preserved_paths_text(preserved)
        ));
    }
    let is_warning = warning.is_some();
    if let Some(warning) = warning {
        message.push_str(&format!(" Warning: {warning}"));
    }
    (message, is_warning)
}

fn error_message(mut message: String, recovery: &[backend::RecoveryNotice]) -> String {
    if let Some((recovery_message, _)) = discovery_recovery_message(recovery) {
        message.push(' ');
        message.push_str(&recovery_message);
    }
    message
}

fn mark_msi_removal_pending(state: &mut State, id: &str) -> String {
    state.pending_msi_removals.insert(id.to_owned());
    "Removal is pending and will complete after you restart Windows.".to_owned()
}

fn apply_discovered_installed(
    state: &mut State,
    installed: BTreeMap<String, model::Installed>,
    confirmed_removed: BTreeSet<String>,
) -> Vec<String> {
    let completed = state
        .pending_msi_removals
        .iter()
        .filter(|id| confirmed_removed.contains(*id))
        .cloned()
        .collect::<Vec<_>>();
    let mut merged = installed;
    for id in &state.pending_msi_removals {
        if !completed.contains(id)
            && let Some(existing) = state.installed.get(id)
        {
            merged.insert(id.clone(), existing.clone());
        }
    }
    state.installed = merged;
    for id in &completed {
        state.pending_msi_removals.remove(id);
        state.installed.remove(id);
    }
    completed
}

fn spawn_catalog_fetch(
    dir: PathBuf,
    tx: Sender<Result<Vec<CatalogApp>, String>>,
    inflight: Arc<AtomicBool>,
) {
    if inflight.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        let result = catalog::fetch().and_then(|(apps, bytes)| {
            catalog::save_cache(&dir, &bytes)
                .map(|()| apps)
                .map_err(|error| format!("Could not cache catalog: {error}"))
        });
        inflight.store(false, Ordering::Release);
        let _ = tx.send(result);
    });
}

fn pending_msi_removal_error(state: &State, id: &str) -> Option<String> {
    state
        .pending_msi_removals
        .contains(id)
        .then(|| "Restart Windows to finish removing this application.".to_owned())
}

fn discovery_recovery_message(recovery: &[backend::RecoveryNotice]) -> Option<(String, bool)> {
    if recovery.is_empty() {
        return None;
    }
    let mut message = String::from("Package recovery:");
    let mut warning = false;
    for notice in recovery {
        message.push_str(&format!(" {}", notice.id));
        if !notice.preserved.is_empty() {
            message.push_str(&format!(
                " (preserved at {})",
                preserved_paths_text(&notice.preserved)
            ));
        }
        if let Some(error) = &notice.error {
            warning = true;
            message.push_str(&format!(" (recovery error: {error})"));
        }
        message.push(';');
    }
    Some((message, warning))
}

impl eframe::App for Launcher {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        let dialog_before = self.dialog.is_some();
        let focus_before = ctx.memory(|m| m.focused());
        let minimized = ctx.input(|i| i.viewport().minimized).unwrap_or(false);
        if minimized != self.window_minimized {
            self.window_minimized = minimized;
            log::info!(target: "lifecycle", "window_minimize_changed minimized={minimized}");
        }
        if !self.exit && self.quit_requested.load(Ordering::Acquire) {
            self.quit(ctx);
        }
        self.events(ctx);
        self.poll_catalog(ctx);
        let before = serde_json::to_vec(&self.state.settings).unwrap_or_default();
        if self.last_theme != self.state.settings.theme
            || self.system_theme_check.elapsed() > Duration::from_secs(2)
        {
            style::apply(ctx, &self.state.settings.theme);
            self.last_theme = self.state.settings.theme.clone();
            self.system_theme_check = Instant::now();
        }
        self.language = i18n::effective(&self.state.settings.language);
        let desktop_available = self.desktop.is_some();
        self.apply_background_mode(ctx, desktop_available);
        self.handle_close_request(ctx, desktop_available);
        if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::F)) {
            ctx.memory_mut(|m| m.request_focus(self.search_id));
            self.page = None;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F5)) {
            self.check();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Comma)) {
            self.dialog = Some(Dialog::Settings);
        }
        if self.dialog.is_none() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if ctx.memory(|m| m.is_popup_open(window_menu_popup_id())) {
                ctx.memory_mut(|m| m.close_popup());
            } else {
                self.page = None;
            }
        }
        if self.should_render(minimized) {
            style::paint_background(ctx);
            self.header(ctx);
            self.footer(ctx);
            CentralPanel::default()
                .frame(
                    Frame::new()
                        .fill(Color32::TRANSPARENT)
                        .inner_margin(Margin {
                            left: 20,
                            right: 20,
                            top: 18,
                            bottom: 0,
                        }),
                )
                .show(ctx, |ui| {
                    if let Some(id) = self.page.clone() {
                        self.details(ui, &id);
                    } else {
                        self.catalog(ui);
                    }
                });
            self.dialogs(ctx);
            self.toast(ctx);
        }
        if before != serde_json::to_vec(&self.state.settings).unwrap_or_default() {
            self.dirty = true;
        }
        self.autosave_if_due();
        if self.periodic_check_due() {
            self.check();
        }
        if self.options.smoke {
            self.smoke(ctx);
        }
        self.capture(ctx);
        let dialog_after = self.dialog.is_some();
        if dialog_after && !dialog_before {
            self.focus_return = focus_before;
        } else if !dialog_after
            && dialog_before
            && let Some(id) = self.focus_return.take()
        {
            ctx.memory_mut(|m| m.request_focus(id));
        }
        if let Some(delay) = self.next_repaint_delay(minimized) {
            ctx.request_repaint_after(delay);
        }
    }
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        log::info!(target: "lifecycle", "process_exit");
        for j in self.jobs.values() {
            j.control.cancelled.store(true, Ordering::Relaxed);
        }
        self.save_now();
    }
}

impl Launcher {
    fn smoke(&mut self, ctx: &Context) {
        self.frame += 1;
        match self.frame {
            10 => {
                self.dialog = Some(Dialog::Settings);
            }
            15 => {
                if matches!(self.dialog, Some(Dialog::Settings)) {
                    self.smoke_checks.insert("settings");
                }
                self.dialog = None;
                self.state.settings.view = "table".into();
            }
            20 => {
                assert!(model::catalog().is_empty(), "catalog must start empty");
                assert!(
                    self.filtered().is_empty(),
                    "empty catalog must have no apps"
                );
                self.smoke_checks.insert("empty-catalog");
                self.smoke_checks.insert("table");
                self.state.settings.view = "grid".into();
                self.search = "missing-app".into();
            }
            25 => {
                assert!(self.filtered().is_empty(), "search must not create apps");
                self.smoke_checks.insert("search");
                self.search.clear();
                self.state.settings.hidden.insert("removed-app".into());
                self.hidden = true;
            }
            30 => {
                assert!(
                    self.filtered().is_empty(),
                    "stale hidden IDs must be harmless"
                );
                self.smoke_checks.insert("hidden");
                self.hidden = false;
                self.state.settings.hidden.remove("removed-app");
            }
            40 => {
                self.state.settings.theme = "dark".into();
            }
            45 => {
                assert!(ctx.style().visuals.dark_mode);
                self.smoke_checks.insert("theme");
                self.state.settings.theme = "light".into();
            }
            50 => {
                self.state.settings.language = "zh-CN".into();
            }
            55 => {
                assert_eq!(self.t("Settings"), "设置");
                self.smoke_checks.insert("language");
                self.state.settings.language = "en".into();
            }
            120 => {
                self.save_now();
                assert!(self.capabilities.is_diagnostic());
                let temporary = self.diagnostic.as_ref().expect("diagnostic temp directory");
                assert_eq!(self.data, temporary.path());
                assert!(
                    !self.data.join("state.json").exists(),
                    "diagnostic state must not be saved"
                );
                assert!(self.state.installed.is_empty());
                assert!(self.state.releases.is_empty());
                assert!(!self.state.settings.auto_install);
                assert!(self.state.settings.self_update_repo.is_empty());
                let real_data = model::data_dir();
                assert_ne!(self.data, real_data);
                let current_real_files = real_state_files(&real_data)
                    .expect("could not snapshot real launcher state during diagnostic smoke");
                assert_eq!(
                    &current_real_files,
                    self.diagnostic_real_files
                        .as_ref()
                        .expect("real-state baseline"),
                    "diagnostic mode must not create or modify real-state files"
                );
                self.smoke_checks.insert("diagnostic-isolation");
                println!("UI smoke passed: {:?}", self.smoke_checks);
                let report = serde_json::json!({"passed":self.smoke_checks,"installed":self.state.installed.keys().collect::<Vec<_>>(),"cached_releases":self.state.releases.len()});
                println!(
                    "UI smoke report: {}",
                    serde_json::to_string(&report).unwrap()
                );
                self.exit = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            _ => {}
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

fn notes_text(ui: &mut Ui, text: &str) {
    if text.trim().is_empty() {
        ui.label("No release notes were published.");
        return;
    }
    for line in text.lines().take(500) {
        let text = line.trim();
        if let Some(heading) = text
            .strip_prefix("### ")
            .or_else(|| text.strip_prefix("## "))
            .or_else(|| text.strip_prefix("# "))
        {
            ui.add_space(8.0);
            ui.label(RichText::new(heading).strong().size(16.0));
        } else if let Some(item) = text.strip_prefix("- ").or_else(|| text.strip_prefix("* ")) {
            ui.label(format!("• {item}"));
        } else {
            ui.add(Label::new(text).wrap());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn h4r_a_installed_message_includes_recovery_paths_and_errors() {
        let quarantine = PathBuf::from("fixtures/apps/.other-app-quarantine-123");
        let recovery = vec![
            backend::RecoveryNotice {
                id: "other-app".into(),
                preserved: vec![quarantine.clone()],
                error: None,
            },
            backend::RecoveryNotice {
                id: "broken-app".into(),
                preserved: Vec::new(),
                error: Some("recovery failed".into()),
            },
        ];

        let (message, warning) = installed_message("Test App", &[], &recovery);

        assert!(message.contains("Test App is ready to open."));
        assert!(message.contains(&quarantine.display().to_string()));
        assert!(message.contains("broken-app"));
        assert!(message.contains("recovery failed"));
        assert!(warning);
    }

    #[test]
    fn h4r_a_error_message_includes_recovery_paths_and_errors() {
        let quarantine = PathBuf::from("fixtures/apps/.other-app-quarantine-123");
        let recovery = vec![
            backend::RecoveryNotice {
                id: "other-app".into(),
                preserved: vec![quarantine.clone()],
                error: None,
            },
            backend::RecoveryNotice {
                id: "broken-app".into(),
                preserved: Vec::new(),
                error: Some("recovery failed".into()),
            },
        ];

        let message = error_message(
            "Installer completed but no executable was detected.".to_owned(),
            &recovery,
        );

        assert!(message.contains("no executable was detected"));
        assert!(message.contains(&quarantine.display().to_string()));
        assert!(message.contains("broken-app"));
        assert!(message.contains("recovery failed"));
    }

    fn m1_pending_state() -> State {
        let id = "test-app";
        let installed = model::Installed {
            version: "1.0.0".into(),
            exe: PathBuf::from("fixtures/test-app/TestApp.exe"),
            root: PathBuf::from("fixtures/test-app"),
            kind: "msi".into(),
            product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
            managed: false,
        };
        let mut state = State::default();
        state.installed.insert(id.into(), installed.clone());
        mark_msi_removal_pending(&mut state, id);
        state
    }

    fn m1_launcher_fixture(state: State, data: PathBuf) -> Launcher {
        let capabilities = Capabilities::ordinary(false);
        let (tx, rx) = mpsc::channel();
        let (catalog_tx, catalog_rx) = mpsc::channel();
        Launcher {
            last_theme: state.settings.theme.clone(),
            folder_text: state.settings.install_dir.to_string_lossy().into_owned(),
            state,
            data,
            capabilities,
            diagnostic: None,
            diagnostic_real_files: None,
            tx,
            rx,
            catalog_tx,
            catalog_rx,
            catalog_inflight: Arc::new(AtomicBool::new(false)),
            desktop: None,
            quit_requested: Arc::new(AtomicBool::new(false)),
            show_requested: Arc::new(AtomicBool::new(false)),
            options: Options::default(),
            frame: 0,
            screenshot_requested: false,
            exit: false,
            search: String::new(),
            search_id: Id::new("m1-test-search"),
            hidden: false,
            window_hidden: false,
            window_minimized: false,
            page: None,
            dialog: None,
            focus_return: None,
            checking: false,
            checked: Instant::now(),
            check_generation: 0,
            check_inflight: None,
            discovered: false,
            installed_revision: 0,
            discovery_revision: None,
            discovery_retry: false,
            pending_auto_install: None,
            system_theme_check: Instant::now(),
            language: "en".into(),
            jobs: BTreeMap::new(),
            history: BTreeMap::new(),
            history_loading: BTreeSet::new(),
            errors: BTreeMap::new(),
            toast: None,
            dirty: false,
            saved: Instant::now(),
            noted_updates: BTreeSet::new(),
            self_update: updater::Updater::new(capabilities),
            smoke_checks: BTreeSet::new(),
            #[cfg(test)]
            auto_install_calls: 0,
            #[cfg(test)]
            discovery_spawn: None,
        }
    }

    fn close_request_input() -> RawInput {
        let mut input = header_input(Vec::new());
        input.viewports.insert(
            ViewportId::ROOT,
            ViewportInfo {
                events: vec![ViewportEvent::Close],
                ..ViewportInfo::default()
            },
        );
        input
    }

    #[test]
    fn viewport_lifecycle_background_start_hides_only_without_an_early_show_request() {
        for show_requested in [false, true] {
            let (mut launcher, ctx, _temp) = header_fixture("dark");
            launcher.options.background = true;
            launcher.window_hidden = true;
            launcher
                .show_requested
                .store(show_requested, Ordering::Release);

            let output = ctx.run(header_input(Vec::new()), |ctx| {
                launcher.apply_background_mode(ctx, true);
            });
            let commands = &output.viewport_output[&ViewportId::ROOT].commands;
            assert_eq!(
                commands
                    .iter()
                    .filter(|command| matches!(command, ViewportCommand::Visible(false)))
                    .count(),
                usize::from(!show_requested)
            );
            assert_eq!(launcher.window_hidden, !show_requested);
            assert!(
                !commands
                    .iter()
                    .any(|command| matches!(command, ViewportCommand::Visible(true)))
            );
            assert!(!launcher.options.background);
        }
    }

    #[test]
    fn viewport_lifecycle_show_restores_and_focuses_a_background_viewport() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.options.background = true;
        launcher.window_hidden = true;
        launcher.show_requested.store(true, Ordering::Release);

        let output = ctx.run(header_input(Vec::new()), |ctx| {
            launcher.handle_desktop_event(ctx, DesktopEvent::Show);
            launcher.apply_background_mode(ctx, true);
        });
        let commands = &output.viewport_output[&ViewportId::ROOT].commands;
        assert!(!launcher.window_hidden);
        assert!(!launcher.options.background);
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Visible(true)))
        );
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Minimized(false)))
        );
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Focus))
        );
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Visible(false)))
        );
    }

    #[test]
    fn viewport_lifecycle_ipc_quit_bypasses_close_to_tray() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.state.settings.close_to_tray = true;
        launcher
            .state
            .settings
            .dismissed_notices
            .insert("tray-hint".into());
        launcher.quit_requested.store(true, Ordering::Release);

        let output = ctx.run(close_request_input(), |ctx| {
            launcher.handle_close_request(ctx, true);
        });
        let commands = &output.viewport_output[&ViewportId::ROOT].commands;
        assert!(launcher.exit);
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Close))
        );
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::CancelClose))
        );
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Visible(false)))
        );
    }

    #[test]
    fn viewport_lifecycle_ipc_quit_without_a_close_event_or_tray_exits() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.state.settings.close_to_tray = true;
        launcher.quit_requested.store(true, Ordering::Release);
        let mut frame = eframe::Frame::_new_kittest();

        let output = ctx.run(header_input(Vec::new()), |ctx| {
            eframe::App::update(&mut launcher, ctx, &mut frame)
        });
        let commands = &output.viewport_output[&ViewportId::ROOT].commands;
        assert!(launcher.exit);
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Close))
        );
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::CancelClose))
        );
    }

    #[test]
    fn viewport_lifecycle_ordinary_close_still_hides_to_the_tray() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.state.settings.close_to_tray = true;
        launcher
            .state
            .settings
            .dismissed_notices
            .insert("tray-hint".into());

        let output = ctx.run(close_request_input(), |ctx| {
            launcher.handle_close_request(ctx, true);
        });
        let commands = &output.viewport_output[&ViewportId::ROOT].commands;
        assert!(!launcher.exit);
        assert!(launcher.window_hidden);
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::CancelClose))
        );
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Visible(false)))
        );
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Close))
        );
    }

    fn m1_apply_event(launcher: &mut Launcher, event: Event) {
        if matches!(event, Event::Discovered { .. }) && launcher.discovery_revision.is_none() {
            launcher.discovery_revision = Some(launcher.installed_revision);
        }
        launcher.tx.send(event).unwrap();
        launcher.events(&Context::default());
    }

    fn header_input(events: Vec<egui::Event>) -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 600.0))),
            events,
            ..RawInput::default()
        }
    }

    fn header_fixture(theme: &str) -> (Launcher, Context, tempfile::TempDir) {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut state = State::default();
        state.settings.theme = theme.into();
        let mut launcher = m1_launcher_fixture(state, temp.path().to_owned());
        let ctx = Context::default();
        style::install_fonts(&ctx);
        style::apply(&ctx, theme);
        launcher.last_theme = theme.into();
        (launcher, ctx, temp)
    }

    fn update_input(minimized: bool) -> RawInput {
        let mut input = header_input(Vec::new());
        input.predicted_dt = 0.0;
        if minimized {
            input.viewports.insert(
                ViewportId::ROOT,
                ViewportInfo {
                    minimized: Some(true),
                    ..ViewportInfo::default()
                },
            );
        }
        input
    }

    fn run_update(launcher: &mut Launcher, ctx: &Context, minimized: bool) -> FullOutput {
        let _ = ctx.run(update_input(minimized), |_| {});
        let mut frame = eframe::Frame::_new_kittest();
        ctx.run(update_input(minimized), |ctx| {
            eframe::App::update(launcher, ctx, &mut frame)
        })
    }

    fn assert_deadline_delay(
        actual: Duration,
        deadline: Duration,
        elapsed_before: Duration,
        elapsed_after: Duration,
    ) {
        assert!(
            actual <= deadline.saturating_sub(elapsed_before),
            "delay {actual:?} must not exceed the deadline remaining before sampling"
        );
        assert!(
            actual >= deadline.saturating_sub(elapsed_after),
            "delay {actual:?} must not precede the deadline remaining after sampling"
        );
    }

    #[test]
    fn settings_event_shows_and_focuses_the_window() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.window_hidden = true;
        launcher.options.background = true;

        let output = ctx.run(header_input(Vec::new()), |ctx| {
            launcher.handle_desktop_event(ctx, DesktopEvent::Settings);
        });
        let commands = &output.viewport_output[&ViewportId::ROOT].commands;

        assert!(!launcher.window_hidden);
        assert!(!launcher.options.background);
        assert!(matches!(launcher.dialog, Some(Dialog::Settings)));
        assert_eq!(
            commands
                .iter()
                .filter(|command| matches!(command, ViewportCommand::Visible(true)))
                .count(),
            1
        );
        assert_eq!(
            commands
                .iter()
                .filter(|command| matches!(command, ViewportCommand::Minimized(false)))
                .count(),
            1
        );
        assert_eq!(
            commands
                .iter()
                .filter(|command| matches!(command, ViewportCommand::Focus))
                .count(),
            1
        );
    }

    #[test]
    fn tray_check_keeps_a_hidden_window_background_only() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.capabilities = Capabilities::ordinary(true);
        launcher.window_hidden = true;

        let output = ctx.run(header_input(Vec::new()), |ctx| {
            launcher.handle_desktop_event(ctx, DesktopEvent::Check);
        });
        let commands = &output.viewport_output[&ViewportId::ROOT].commands;

        assert!(launcher.window_hidden);
        assert!(commands.is_empty());
        assert!(launcher.toast.as_ref().is_some());
    }

    #[test]
    fn hidden_or_minimized_window_skips_all_rendering_but_keeps_autosave() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.window_hidden = true;
        assert!(!launcher.should_render(false));
        launcher.window_hidden = false;
        assert!(!launcher.should_render(true));

        for minimized in [false, true] {
            let (mut launcher, ctx, temp) = header_fixture("dark");
            launcher.state.settings.automatic_checks = false;
            launcher.window_hidden = !minimized;
            launcher.dialog = Some(Dialog::About);
            launcher.toast = Some(("background message".into(), false, Instant::now()));
            launcher.dirty = true;
            launcher.saved = Instant::now() - Duration::from_millis(800);

            let output = run_update(&mut launcher, &ctx, minimized);

            assert!(output.shapes.is_empty());
            assert!(!launcher.dirty);
            assert!(temp.path().join("state.json").is_file());
            assert_eq!(launcher.window_hidden, !minimized);
            assert_eq!(
                output.viewport_output[&ViewportId::ROOT].repaint_delay,
                Duration::MAX
            );
        }
    }

    #[test]
    fn visible_window_renders_and_repaints_every_second() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;

        let output = run_update(&mut launcher, &ctx, false);

        assert!(!output.shapes.is_empty());
        assert_eq!(
            output.viewport_output[&ViewportId::ROOT].repaint_delay,
            Duration::from_secs(1)
        );
    }

    #[test]
    fn diagnostic_background_mode_stays_renderable_and_runs_smoke_logic() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.capabilities = Capabilities::diagnostic();
        launcher.options.background = true;
        launcher.options.smoke = true;
        launcher.window_hidden = true;

        let output = run_update(&mut launcher, &ctx, false);
        let commands = &output.viewport_output[&ViewportId::ROOT].commands;

        assert!(!launcher.window_hidden);
        assert!(!launcher.options.background);
        assert_eq!(launcher.frame, 1);
        assert!(!output.shapes.is_empty());
        assert!(commands.is_empty());
        assert_eq!(
            output.viewport_output[&ViewportId::ROOT].repaint_delay,
            Duration::from_millis(100)
        );
    }

    #[test]
    fn hidden_window_processes_release_completion_outside_the_render_guard() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;
        launcher.capabilities = Capabilities::diagnostic();
        launcher.window_hidden = true;
        launcher.checking = true;
        launcher.check_generation = 7;
        launcher.check_inflight = Some(7);
        launcher
            .tx
            .send(Event::CheckFinished {
                generation: 7,
                errors: Vec::new(),
            })
            .unwrap();

        let output = run_update(&mut launcher, &ctx, false);

        assert!(!launcher.checking);
        assert!(launcher.state.last_check.is_some());
        assert!(launcher.dirty);
        assert!(output.shapes.is_empty());
    }

    #[test]
    fn hidden_window_retries_discovery_outside_the_render_guard() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;
        launcher.window_hidden = true;
        launcher.discovery_retry = true;
        let spawned = Arc::new(AtomicBool::new(false));
        let spawned_in_worker = Arc::clone(&spawned);
        launcher.discovery_spawn = Some(Box::new(move |_, _, _| {
            spawned_in_worker.store(true, Ordering::Relaxed);
            Ok(())
        }));

        let output = run_update(&mut launcher, &ctx, false);

        assert!(spawned.load(Ordering::Relaxed));
        assert!(!launcher.discovery_retry);
        assert!(launcher.discovery_revision.is_some());
        assert!(output.shapes.is_empty());
        assert_eq!(
            output.viewport_output[&ViewportId::ROOT].repaint_delay,
            Duration::from_millis(250)
        );
    }

    #[test]
    fn catalog_filter_is_separate_from_window_visibility() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;
        launcher.hidden = true;
        launcher.state.settings.hidden.insert("filtered-app".into());
        launcher.window_hidden = true;

        assert!(!launcher.should_render(false));
        assert_eq!(launcher.next_repaint_delay(false), None);

        launcher.window_hidden = false;
        assert!(launcher.should_render(false));
        assert_eq!(
            launcher.next_repaint_delay(false),
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn minimized_window_uses_hidden_scheduling_without_changing_hidden_state() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;
        launcher.window_hidden = false;

        assert_eq!(launcher.next_repaint_delay(true), None);
        assert_eq!(
            launcher.next_repaint_delay(false),
            Some(Duration::from_secs(1))
        );
        assert!(!launcher.window_hidden);
    }

    #[test]
    fn hidden_catalog_work_polls_every_250_ms() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;
        launcher.window_hidden = true;
        launcher.checking = true;

        assert_eq!(
            launcher.next_repaint_delay(false),
            Some(Duration::from_millis(250))
        );
    }

    #[test]
    fn self_update_work_polls_while_hidden_but_available_candidate_does_not() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;
        launcher.window_hidden = true;
        let package = update_package("v99.0.0");
        seed_cached_package(&launcher.data, &package);
        launcher
            .self_update
            .set_test_candidates(Some(package.clone()), None);

        assert!(!launcher.self_update.is_busy());
        assert_eq!(launcher.next_repaint_delay(false), None);

        assert!(
            launcher
                .self_update
                .prepare(TEST_REPO, &launcher.data, updater::UpdateIntent::Upgrade,)
                .unwrap()
        );
        assert!(launcher.self_update.is_busy());
        assert_eq!(
            launcher.next_repaint_delay(false),
            Some(Duration::from_millis(250))
        );
        launcher.self_update.cancel_download();
    }

    #[test]
    fn prepared_self_update_is_not_scheduler_work() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;
        launcher.window_hidden = true;
        let package = update_package("v99.0.0");
        seed_cached_package(&launcher.data, &package);
        launcher
            .self_update
            .set_test_candidates(Some(package), None);
        assert!(
            launcher
                .self_update
                .prepare(TEST_REPO, &launcher.data, updater::UpdateIntent::Upgrade)
                .unwrap()
        );
        wait_for_updater_phase(&mut launcher, updater::Phase::Ready);

        assert!(launcher.self_update.is_busy());
        assert_eq!(launcher.next_repaint_delay(false), None);

        launcher.window_hidden = false;
        assert_eq!(
            launcher.next_repaint_delay(false),
            Some(Duration::from_secs(1))
        );

        launcher.window_hidden = true;
        launcher.state.settings.automatic_checks = true;
        launcher.checked = Instant::now() - Duration::from_secs(719);
        let before = launcher.checked.elapsed();
        let delay = launcher.next_repaint_delay(false).unwrap();
        let after = launcher.checked.elapsed();
        assert_deadline_delay(delay, Duration::from_secs(720), before, after);
    }

    #[test]
    fn hidden_scheduler_uses_the_autosave_deadline() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;
        launcher.window_hidden = true;
        launcher.dirty = true;
        launcher.saved = Instant::now() - Duration::from_millis(500);
        let before = launcher.saved.elapsed();

        let delay = launcher.next_repaint_delay(false).unwrap();
        let after = launcher.saved.elapsed();

        assert_deadline_delay(delay, Duration::from_millis(750), before, after);
    }

    #[test]
    fn hidden_scheduler_uses_the_automatic_check_deadline() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.window_hidden = true;
        launcher.state.settings.automatic_checks = true;
        launcher.checked = Instant::now() - Duration::from_secs(719);
        let before = launcher.checked.elapsed();

        let delay = launcher.next_repaint_delay(false).unwrap();
        let after = launcher.checked.elapsed();

        assert_deadline_delay(delay, Duration::from_secs(720), before, after);
    }

    #[test]
    fn hidden_scheduler_selects_the_nearest_deadline() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.window_hidden = true;
        launcher.state.settings.automatic_checks = true;
        launcher.dirty = true;
        launcher.saved = Instant::now() - Duration::from_millis(500);
        launcher.checked = Instant::now() - Duration::from_secs(719);
        let before = launcher.saved.elapsed();

        let delay = launcher.next_repaint_delay(false).unwrap();
        let after = launcher.saved.elapsed();

        assert_deadline_delay(delay, Duration::from_millis(750), before, after);
    }

    #[test]
    fn ready_discovery_retry_wakes_a_hidden_window_immediately() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;
        launcher.window_hidden = true;
        launcher.discovery_retry = true;

        assert_eq!(launcher.next_repaint_delay(false), Some(Duration::ZERO));
    }

    #[test]
    fn unavailable_persistence_does_not_schedule_dirty_autosaves() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.capabilities = Capabilities::diagnostic();
        launcher.state.settings.automatic_checks = false;
        launcher.window_hidden = true;
        launcher.dirty = true;
        launcher.saved = Instant::now() - Duration::from_secs(5);

        assert_eq!(launcher.next_repaint_delay(false), None);
        launcher.autosave_if_due();
        assert!(launcher.dirty);
    }

    #[test]
    fn failed_autosave_keeps_dirty_state_and_retries_after_750_ms() {
        let (mut launcher, _ctx, temp) = header_fixture("dark");
        launcher.state.settings.automatic_checks = false;
        launcher.window_hidden = true;
        launcher.dirty = true;
        launcher.saved = Instant::now() - Duration::from_millis(800);
        let blocked = temp.path().join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        launcher.data = blocked;

        launcher.autosave_if_due();

        assert!(launcher.dirty);
        assert!(launcher.toast.as_ref().is_some_and(|(_, error, _)| *error));
        let before = launcher.saved.elapsed();
        let delay = launcher.next_repaint_delay(false).unwrap();
        let after = launcher.saved.elapsed();
        assert_deadline_delay(delay, Duration::from_millis(750), before, after);
    }

    #[test]
    fn save_without_persistence_keeps_dirty_state_and_the_saved_clock() {
        let (mut launcher, _ctx, _temp) = header_fixture("dark");
        launcher.capabilities = Capabilities::diagnostic();
        launcher.dirty = true;
        launcher.saved = Instant::now() - Duration::from_secs(5);
        let saved = launcher.saved;

        assert!(launcher.save_now());
        assert!(launcher.dirty);
        assert_eq!(launcher.saved, saved);
    }

    #[test]
    fn background_fallback_clears_hidden_state_without_show_commands() {
        for (desktop_available, diagnostic) in [(false, false), (true, true), (false, true)] {
            let (mut launcher, ctx, _temp) = header_fixture("dark");
            launcher.options.background = true;
            launcher.options.smoke = diagnostic;
            launcher.window_hidden = true;

            let output = ctx.run(header_input(Vec::new()), |ctx| {
                launcher.apply_background_mode(ctx, desktop_available);
            });
            let commands = &output.viewport_output[&ViewportId::ROOT].commands;

            assert!(!launcher.window_hidden);
            assert!(!launcher.options.background);
            assert!(commands.is_empty());
        }
    }

    #[test]
    fn first_close_to_tray_shows_the_hint_without_hiding() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.state.settings.close_to_tray = true;
        launcher.window_hidden = false;

        let output = ctx.run(close_request_input(), |ctx| {
            launcher.handle_close_request(ctx, true);
        });
        let commands = &output.viewport_output[&ViewportId::ROOT].commands;

        assert!(matches!(launcher.dialog, Some(Dialog::TrayHint)));
        assert!(!launcher.window_hidden);
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::CancelClose))
        );
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Visible(false)))
        );
    }

    #[test]
    fn tray_hint_done_persists_dismissal_and_hides_the_window() {
        let (mut launcher, ctx, temp) = header_fixture("dark");
        launcher.dialog = Some(Dialog::TrayHint);
        launcher.window_hidden = false;
        let output = render_dialog(&mut launcher, &ctx);
        let clicked = click_dialog_text(&mut launcher, &ctx, &output, "DONE", 600.0);
        let commands = &clicked.viewport_output[&ViewportId::ROOT].commands;

        assert!(launcher.dialog.is_none());
        assert!(launcher.window_hidden);
        assert!(
            launcher
                .state
                .settings
                .dismissed_notices
                .contains("tray-hint")
        );
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Visible(false)))
        );
        let saved = State::load(temp.path()).unwrap();
        assert!(saved.settings.dismissed_notices.contains("tray-hint"));
    }

    const TEST_REPO: &str = "owner/launcher";
    const TEST_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn test_asset(tag: &str, name: &str) -> model::Asset {
        model::Asset {
            name: name.into(),
            url: format!("https://github.com/{TEST_REPO}/releases/download/{tag}/{name}"),
            size: 3,
            sha256: Some(TEST_SHA256.into()),
        }
    }

    fn test_release(tag: &str, asset: model::Asset) -> Release {
        Release {
            tag: tag.into(),
            notes: String::new(),
            published_at: String::new(),
            url: String::new(),
            prerelease: false,
            assets: vec![asset],
        }
    }

    fn update_package(tag: &str) -> updater::SelectedPackage {
        let version = tag.strip_prefix('v').unwrap_or(tag);
        let name = format!("xinghe-launcher-windows-x64-{version}.msi");
        let asset = test_asset(tag, &name);
        updater::SelectedPackage {
            release: test_release(tag, asset.clone()),
            asset,
        }
    }

    fn rollback_package(tag: &str) -> updater::SelectedPackage {
        let version = tag.strip_prefix('v').unwrap_or(tag);
        let name = format!("xinghe-launcher-windows-x64-{version}-rollback.msi");
        let asset = test_asset(tag, &name);
        updater::SelectedPackage {
            release: test_release(tag, asset.clone()),
            asset,
        }
    }

    fn has_rendered_text(output: &FullOutput, label: &str) -> bool {
        output.shapes.iter().any(|clipped| match &clipped.shape {
            Shape::Text(text) => text.galley.job.text == label,
            _ => false,
        })
    }

    #[test]
    fn settings_shows_rollback_only_for_previous_stable_candidate() {
        for (update, rollback, visible) in [
            (
                Some(update_package("v0.13.8")),
                Some(rollback_package("v0.13.6")),
                true,
            ),
            (Some(update_package("v0.13.8")), None, false),
            (None, Some(rollback_package("v0.13.6")), true),
            (None, None, false),
        ] {
            let (mut launcher, ctx, _temp) = header_fixture("dark");
            launcher.self_update.set_test_candidates(update, rollback);
            launcher.dialog = Some(Dialog::Settings);
            let output = render_settings_dialog(&mut launcher, &ctx);

            let rendered: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    Shape::Text(text) => Some(text.galley.job.text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                has_rendered_text(&output, "Rollback to v0.13.6"),
                visible,
                "rollback visibility must require an available N-1 candidate; rendered: {rendered:?}"
            );
        }
    }

    fn render_dialog(launcher: &mut Launcher, ctx: &Context) -> FullOutput {
        let _ = ctx.run(header_input(Vec::new()), |ctx| launcher.dialogs(ctx));
        ctx.run(header_input(Vec::new()), |ctx| launcher.dialogs(ctx))
    }

    fn settings_input() -> RawInput {
        let mut input = header_input(Vec::new());
        input.screen_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 1200.0)));
        input
    }

    fn render_settings_dialog(launcher: &mut Launcher, ctx: &Context) -> FullOutput {
        let _ = ctx.run(settings_input(), |ctx| launcher.dialogs(ctx));
        ctx.run(settings_input(), |ctx| launcher.dialogs(ctx))
    }

    #[test]
    fn settings_exposes_diagnostics_controls_and_logger_status() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.dialog = Some(Dialog::Settings);

        let output = render_settings_dialog(&mut launcher, &ctx);
        let rendered: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Text(text) => Some(text.galley.job.text.as_str()),
                _ => None,
            })
            .collect();

        for label in [
            "Diagnostics",
            "Logging unavailable",
            "COPY DIAGNOSTICS",
            "OPEN LOG FOLDER",
        ] {
            assert!(
                has_rendered_text(&output, label),
                "Settings is missing {label}; rendered: {rendered:?}"
            );
        }
    }

    #[test]
    fn settings_header_paints_the_approved_brand_logo() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.dialog = Some(Dialog::Settings);

        let output = render_settings_dialog(&mut launcher, &ctx);
        let logo_id = ctx
            .tex_manager()
            .read()
            .allocated()
            .find(|(_, meta)| meta.name == "xinghe-logo-blue")
            .map(|(&id, _)| id)
            .expect("Settings must load the approved brand logo");
        assert!(
            output.shapes.iter().any(|clipped| matches!(
                &clipped.shape,
                Shape::Mesh(mesh) if mesh.texture_id == logo_id
            )),
            "Settings header must paint the approved brand logo instead of a generic glyph"
        );
    }

    #[test]
    fn vietnamese_settings_renders_translated_labels() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.state.settings.language = "vi".into();
        launcher.language = "vi".into();
        launcher.dialog = Some(Dialog::Settings);

        let output = render_settings_dialog(&mut launcher, &ctx);
        for label in ["Cài đặt", "Ngôn ngữ", "Chẩn đoán", "Cập nhật"] {
            assert!(
                has_rendered_text(&output, label),
                "Vietnamese Settings is missing {label}"
            );
        }
    }

    fn press(key: Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
            modifiers: Modifiers::default(),
        }
    }

    struct ButtonProbe {
        focused: bool,
        clicked: bool,
        output: FullOutput,
    }

    fn button_frame(ctx: &Context, events: Vec<egui::Event>) -> ButtonProbe {
        let mut focused = false;
        let mut clicked = false;
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 200.0))),
            events,
            ..RawInput::default()
        };
        let output = ctx.run(input, |ctx| {
            CentralPanel::default().show(ctx, |ui| {
                let response = style::button(ui, "Play", 120.0, true);
                focused = response.has_focus();
                clicked = response.clicked();
            });
        });
        ButtonProbe {
            focused,
            clicked,
            output,
        }
    }

    fn standalone_context() -> Context {
        let ctx = Context::default();
        style::install_fonts(&ctx);
        style::apply(&ctx, "dark");
        ctx
    }

    #[test]
    fn tab_focuses_the_custom_button_and_enter_activates_it() {
        let ctx = standalone_context();
        assert!(!button_frame(&ctx, Vec::new()).focused);
        assert!(
            button_frame(&ctx, vec![press(Key::Tab)]).focused,
            "Tab must move keyboard focus to the custom button"
        );
        assert!(
            button_frame(&ctx, vec![press(Key::Enter)]).clicked,
            "Enter must activate the focused custom button"
        );
        assert!(
            button_frame(&ctx, vec![press(Key::Space)]).clicked,
            "Space must activate the focused custom button"
        );
    }

    #[test]
    fn focused_custom_button_paints_an_accent_focus_ring() {
        let ctx = standalone_context();
        let _ = button_frame(&ctx, Vec::new());
        let focused = button_frame(&ctx, vec![press(Key::Tab)]);
        let accent = Palette::get(&ctx).accent;
        assert!(
            focused.output.shapes.iter().any(|clipped| matches!(
                &clipped.shape,
                Shape::Rect(rect) if rect.stroke.width == 2.0 && rect.stroke.color == accent
            )),
            "a keyboard-focused button must paint the 2px accent focus ring"
        );
    }

    #[test]
    fn escape_closes_the_settings_dialog_and_saves() {
        let (mut launcher, ctx, temp) = header_fixture("dark");
        launcher.dialog = Some(Dialog::Settings);
        let _ = render_settings_dialog(&mut launcher, &ctx);

        let mut input = settings_input();
        input.events.push(press(Key::Escape));
        let _ = ctx.run(input, |ctx| launcher.dialogs(ctx));

        assert!(launcher.dialog.is_none(), "Escape must close Settings");
        assert!(
            temp.path().join("state.json").exists(),
            "closing Settings with Escape must save state"
        );
    }

    #[test]
    fn settings_layout_fits_at_common_windows_scaling() {
        for scale in [1.25_f32, 1.5, 2.0] {
            let (mut launcher, ctx, _temp) = header_fixture("dark");
            ctx.set_pixels_per_point(scale);
            launcher.dialog = Some(Dialog::Settings);
            let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0 / scale, 800.0 / scale));
            let input = RawInput {
                screen_rect: Some(screen),
                ..RawInput::default()
            };
            let _ = ctx.run(input.clone(), |ctx| launcher.dialogs(ctx));
            let _ = ctx.run(input.clone(), |ctx| launcher.dialogs(ctx));
            let output = ctx.run(input, |ctx| launcher.dialogs(ctx));
            let texts: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    Shape::Text(text) => Some(text.galley.job.text.as_str()),
                    _ => None,
                })
                .collect();
            assert!(
                has_rendered_text(&output, "Settings"),
                "Settings title is missing at {scale}x scaling; rendered: {texts:?}"
            );
            assert!(
                has_rendered_text(&output, "DONE"),
                "Settings footer is missing at {scale}x scaling"
            );
            for clipped in &output.shapes {
                if let Shape::Text(text) = &clipped.shape {
                    let rect = Rect::from_min_size(text.pos, text.galley.size());
                    assert!(
                        rect.right() <= screen.right() + 1.0
                            && rect.bottom() <= screen.bottom() + 1.0,
                        "text left the window at {scale}x scaling: {rect:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn settings_copy_diagnostics_respects_external_action_capabilities() {
        let (mut launcher, ctx, temp) = header_fixture("dark");
        launcher.capabilities = Capabilities::diagnostic();
        launcher.dialog = Some(Dialog::Settings);
        let output = render_settings_dialog(&mut launcher, &ctx);

        let _ = click_dialog_text(&mut launcher, &ctx, &output, "COPY DIAGNOSTICS", 1200.0);

        let (text, error, _) = launcher.toast.expect("Copy diagnostics showed no outcome");
        assert!(error);
        assert!(
            text.contains("external-process actions are disabled"),
            "{text}"
        );
        assert!(!temp.path().join("diagnostics").exists());
    }

    #[test]
    fn settings_open_log_folder_uses_existing_open_path_guard() {
        let (mut launcher, ctx, temp) = header_fixture("dark");
        launcher.capabilities = Capabilities::diagnostic();
        launcher.dialog = Some(Dialog::Settings);
        let output = render_settings_dialog(&mut launcher, &ctx);

        let _ = click_dialog_text(&mut launcher, &ctx, &output, "OPEN LOG FOLDER", 1200.0);

        let (text, error, _) = launcher.toast.expect("Open log folder showed no outcome");
        assert!(error);
        assert!(
            text.contains("external-process actions are disabled"),
            "{text}"
        );
        assert!(!temp.path().join("logs").exists());
    }

    #[test]
    fn diagnostics_status_text_reports_runtime_logger_error_when_initialized() {
        let status = diagnostics::LoggerStatus {
            initialized: true,
            log_dir: Some(PathBuf::from("logs")),
            last_error: Some("log write failed: disk full".to_owned()),
        };

        let rendered = diagnostics_status_text(&status, "en");
        assert!(
            rendered.contains("Logging error"),
            "runtime logger failure rendered without an error label: {rendered}"
        );
        assert!(
            rendered.contains("log write failed: disk full"),
            "missing runtime logger error: {rendered}"
        );
        assert!(
            !rendered.contains("Logging active"),
            "runtime logger failure rendered as active: {rendered}"
        );
        assert_eq!(
            diagnostics_status_text(&status, "vi"),
            "Lỗi ghi log: log write failed: disk full"
        );
    }

    #[test]
    fn settings_diagnostics_status_reports_init_errors_and_log_directory() {
        let temp = tempfile::tempdir().unwrap();
        let blocked = temp.path().join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let valid = temp.path().join("valid");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ui::tests::settings_diagnostics_status_child",
                "--nocapture",
            ])
            .env("XINGHE_TASK8_UI_STATUS_CHILD", "1")
            .env("XINGHE_TASK8_UI_STATUS_BLOCKED", &blocked)
            .env("XINGHE_TASK8_UI_STATUS_VALID", &valid)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "status child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn settings_diagnostics_status_child() {
        if std::env::var_os("XINGHE_TASK8_UI_STATUS_CHILD").is_none() {
            return;
        }
        let blocked = PathBuf::from(std::env::var_os("XINGHE_TASK8_UI_STATUS_BLOCKED").unwrap());
        let valid = PathBuf::from(std::env::var_os("XINGHE_TASK8_UI_STATUS_VALID").unwrap());
        let error = diagnostics::init(&blocked).unwrap_err();

        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.dialog = Some(Dialog::Settings);
        assert_eq!(launcher.diagnostics_log_dir(), launcher.data.join("logs"));
        let output = render_settings_dialog(&mut launcher, &ctx);
        let rendered = rendered_settings_text(&output);
        assert!(rendered.contains("Logging unavailable"), "{rendered}");
        assert!(
            rendered.contains(&error),
            "missing logger error: {rendered}"
        );

        let status = diagnostics::init(&valid).unwrap();
        let log_dir = status.log_dir.clone().unwrap();
        assert_eq!(launcher.diagnostics_log_dir(), log_dir);
        let output = render_settings_dialog(&mut launcher, &ctx);
        let rendered = rendered_settings_text(&output);
        assert!(rendered.contains("Logging active"), "{rendered}");
        assert!(
            rendered.contains(&log_dir.display().to_string()),
            "missing logger directory: {rendered}"
        );
    }

    #[test]
    fn diagnostics_export_toast_reports_all_save_and_clipboard_combinations() {
        let saved = Some(PathBuf::from("diagnostics/diagnostics-test.txt"));
        for (name, result, expect_error, expected_facts) in [
            (
                "full success",
                diagnostics::ExportResult {
                    snapshot_path: saved.clone(),
                    copied: true,
                    error: None,
                },
                false,
                &["copied", "saved"][..],
            ),
            (
                "save failure and clipboard success",
                diagnostics::ExportResult {
                    snapshot_path: None,
                    copied: true,
                    error: Some("save failed: disk full".into()),
                },
                true,
                &["copied", "could not be saved", "disk full"][..],
            ),
            (
                "save success and clipboard failure",
                diagnostics::ExportResult {
                    snapshot_path: saved.clone(),
                    copied: false,
                    error: Some("clipboard failed: unavailable".into()),
                },
                true,
                &["saved", "could not be copied", "unavailable"][..],
            ),
            (
                "both failures",
                diagnostics::ExportResult {
                    snapshot_path: None,
                    copied: false,
                    error: Some("save failed: disk full; clipboard failed: unavailable".into()),
                },
                true,
                &["could not be copied or saved", "disk full", "unavailable"][..],
            ),
        ] {
            let (mut launcher, _ctx, _temp) = header_fixture("dark");
            launcher.handle_diagnostics_export(result);
            let (text, error, _) = launcher.toast.unwrap();
            assert_eq!(error, expect_error, "{name}: {text}");
            for fact in expected_facts {
                assert!(text.contains(fact), "{name} is missing {fact}: {text}");
            }
            if expect_error {
                assert!(
                    !text.contains("success"),
                    "{name} falsely claims success: {text}"
                );
            }
        }
    }

    #[test]
    fn diagnostics_snapshot_projects_current_in_memory_state_and_log_tail() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = State::default();
        state.settings.theme = "dark".into();
        state.settings.language = "zh-CN".into();
        state.settings.automatic_checks = false;
        state.settings.close_to_tray = false;
        state
            .settings
            .tracks
            .insert(model::LAUNCHER_ID.into(), "beta".into());
        state.last_check = Some(1_700_000_000);
        state.pending_msi_removals.insert("first-app".into());
        state.pending_msi_removals.insert("second-app".into());
        let mut launcher = m1_launcher_fixture(state, temp.path().to_path_buf());
        let package = update_package("v0.13.8");
        seed_cached_package(&launcher.data, &package);
        launcher
            .self_update
            .set_test_candidates(Some(package), None);
        assert!(
            launcher
                .self_update
                .prepare(TEST_REPO, &launcher.data, updater::UpdateIntent::Upgrade)
                .unwrap()
        );
        wait_for_updater_phase(&mut launcher, updater::Phase::Ready);
        std::fs::create_dir_all(launcher.data.join("logs")).unwrap();
        std::fs::write(launcher.data.join("logs/launcher.log"), b"first\nlast\n").unwrap();

        let snapshot = launcher.diagnostics_snapshot();

        assert_eq!(snapshot.app_version, env!("CARGO_PKG_VERSION"));
        assert!(snapshot.os.contains(std::env::consts::OS));
        assert_eq!(snapshot.architecture, std::env::consts::ARCH);
        assert_eq!(
            snapshot.settings,
            "theme=dark; language=zh-CN; automatic_checks=false; track=beta; close_to_tray=false"
        );
        assert!(!snapshot.settings.contains("install_dir"));
        assert_eq!(snapshot.updater_intent, "Upgrade");
        assert_eq!(snapshot.updater_phase, "Ready");
        assert_eq!(
            snapshot.updater_status,
            "Update downloaded. Restart to install it."
        );
        assert_eq!(snapshot.updater_tag, "v0.13.8");
        assert_eq!(snapshot.last_check, "2023-11-14T22:13:20Z");
        assert_eq!(snapshot.pending_msi_removals, "2");
        assert_eq!(snapshot.log_tail, "first\nlast\n");
    }

    fn rendered_settings_text(output: &FullOutput) -> String {
        output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Text(text) => Some(text.galley.job.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn click_dialog_text(
        launcher: &mut Launcher,
        ctx: &Context,
        output: &FullOutput,
        label: &str,
        screen_height: f32,
    ) -> FullOutput {
        let pos = rendered_text_center(output, label);
        let mut pressed = pointer_frame(pos, true);
        let mut released = pointer_frame(pos, false);
        for input in [&mut pressed, &mut released] {
            input.screen_rect = Some(Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(1100.0, screen_height),
            ));
        }
        let _ = ctx.run(pressed, |ctx| launcher.dialogs(ctx));
        ctx.run(released, |ctx| launcher.dialogs(ctx))
    }

    fn render_banner(launcher: &mut Launcher, ctx: &Context) -> FullOutput {
        ctx.run(header_input(Vec::new()), |ctx| {
            CentralPanel::default().show(ctx, |ui| launcher.banner(ui));
        })
    }

    fn wait_for_updater_phase(launcher: &mut Launcher, phase: updater::Phase) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let _ = launcher.self_update.tick();
            if launcher.self_update.phase() == phase {
                return;
            }
            assert!(Instant::now() < deadline, "updater did not reach {phase:?}");
            std::thread::yield_now();
        }
    }

    fn block_updater_cache_directory(launcher: &Launcher) {
        std::fs::write(launcher.data.join("updates"), b"not a directory").unwrap();
    }

    fn cached_package_path(data: &Path, package: &updater::SelectedPackage) -> PathBuf {
        let mut hash = Sha256::new();
        for field in [
            TEST_REPO,
            package.release.tag.as_str(),
            package.asset.url.as_str(),
            package.asset.name.as_str(),
        ] {
            hash.update((field.len() as u64).to_le_bytes());
            hash.update(field.as_bytes());
        }
        let digest = package.asset.sha256.as_deref().unwrap();
        hash.update([1_u8]);
        hash.update((digest.len() as u64).to_le_bytes());
        hash.update(digest.as_bytes());
        data.join("updates")
            .join(format!("{:x}.msi", hash.finalize()))
    }

    fn seed_cached_package(data: &Path, package: &updater::SelectedPackage) {
        let path = cached_package_path(data, package);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"abc").unwrap();
    }

    #[test]
    fn rollback_confirmation_can_be_cancelled_without_preparing() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.dialog = Some(Dialog::Rollback("v0.13.6".into()));
        let output = render_dialog(&mut launcher, &ctx);
        let _ = click_dialog_text(&mut launcher, &ctx, &output, "Cancel", 600.0);

        assert!(launcher.dialog.is_none());
        assert_eq!(launcher.self_update.intent(), None);
        assert_eq!(launcher.self_update.phase(), updater::Phase::Idle);
        assert!(launcher.self_update.verified_download_path().is_none());
    }

    #[test]
    fn settings_rollback_opens_confirmation() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher
            .self_update
            .set_test_candidates(None, Some(rollback_package("v0.13.6")));
        launcher.dialog = Some(Dialog::Settings);
        let output = render_settings_dialog(&mut launcher, &ctx);
        let _ = click_dialog_text(&mut launcher, &ctx, &output, "Rollback to v0.13.6", 1200.0);

        assert!(matches!(
            launcher.dialog,
            Some(Dialog::Rollback(tag)) if tag == "v0.13.6"
        ));
    }

    #[test]
    fn rollback_confirmation_describes_safety_and_starts_rollback_download() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.state.settings.self_update_repo = TEST_REPO.into();
        block_updater_cache_directory(&launcher);
        launcher.self_update.set_test_candidates(
            Some(update_package("v0.13.8")),
            Some(rollback_package("v0.13.6")),
        );
        launcher.dialog = Some(Dialog::Rollback("v0.13.6".into()));
        let output = render_dialog(&mut launcher, &ctx);

        for text in [
            "Roll back to v0.13.6?",
            "This rolls back only to the immediately previous stable release (N-1).",
            "Your preferences, state, and user apps will be preserved.",
            "Rollback is not automatic.",
            "The rollback MSI will be downloaded and verified with SHA-256 before installation.",
        ] {
            assert!(
                has_rendered_text(&output, text),
                "missing safety copy: {text}"
            );
        }
        let _ = click_dialog_text(&mut launcher, &ctx, &output, "Confirm rollback", 600.0);

        assert!(launcher.dialog.is_none());
        assert_eq!(
            launcher.self_update.intent(),
            Some(updater::UpdateIntent::Rollback)
        );
        assert_eq!(launcher.self_update.intent_tag(), Some("v0.13.6"));
        assert_eq!(launcher.self_update.phase(), updater::Phase::Downloading);

        let banner = render_banner(&mut launcher, &ctx);
        assert!(has_rendered_text(&banner, "ROLLBACK"));
        assert!(has_rendered_text(&banner, "Download rollback"));
        let action = rendered_text_center(&banner, "Download rollback");
        let dismiss = action + vec2(108.0, 0.0);
        for pressed in [true, false] {
            let _ = ctx.run(pointer_frame(dismiss, pressed), |ctx| {
                CentralPanel::default().show(ctx, |ui| launcher.banner(ui));
            });
        }
        for pressed in [true, false] {
            let _ = ctx.run(pointer_frame(action, pressed), |ctx| {
                CentralPanel::default().show(ctx, |ui| launcher.banner(ui));
            });
        }
        assert!(
            !launcher
                .state
                .settings
                .dismissed_notices
                .contains("welcome")
        );
        assert!(launcher.dialog.is_none());
        assert_eq!(
            launcher.self_update.intent(),
            Some(updater::UpdateIntent::Rollback)
        );
    }

    #[test]
    fn failed_rollback_banner_survives_welcome_dismissal() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher
            .state
            .settings
            .dismissed_notices
            .insert("welcome".into());
        launcher.state.settings.self_update_repo = TEST_REPO.into();
        block_updater_cache_directory(&launcher);
        launcher
            .self_update
            .set_test_candidates(None, Some(rollback_package("v0.13.6")));
        launcher
            .self_update
            .prepare(TEST_REPO, &launcher.data, updater::UpdateIntent::Rollback)
            .unwrap();
        wait_for_updater_phase(&mut launcher, updater::Phase::Failed);

        assert_eq!(
            launcher.self_update.intent(),
            Some(updater::UpdateIntent::Rollback)
        );
        let banner = render_banner(&mut launcher, &ctx);
        assert!(has_rendered_text(&banner, "ROLLBACK"));
        assert!(has_rendered_text(&banner, "Retry rollback"));
    }

    #[test]
    fn dismissed_failed_normal_banner_hides_after_dismissal() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher
            .state
            .settings
            .dismissed_notices
            .insert("welcome".into());
        launcher.state.settings.self_update_repo = TEST_REPO.into();
        block_updater_cache_directory(&launcher);
        launcher
            .self_update
            .set_test_candidates(Some(update_package("v0.13.8")), None);
        launcher
            .self_update
            .prepare(TEST_REPO, &launcher.data, updater::UpdateIntent::Upgrade)
            .unwrap();
        wait_for_updater_phase(&mut launcher, updater::Phase::Failed);

        assert_eq!(
            launcher.self_update.intent(),
            Some(updater::UpdateIntent::Upgrade)
        );
        let banner = render_banner(&mut launcher, &ctx);
        assert!(has_rendered_text(&banner, "RETRY DOWNLOAD"));
        let dismiss = rendered_text_center(&banner, "RETRY DOWNLOAD") + vec2(108.0, 0.0);
        for pressed in [true, false] {
            let _ = ctx.run(pointer_frame(dismiss, pressed), |ctx| {
                CentralPanel::default().show(ctx, |ui| launcher.banner(ui));
            });
        }

        assert!(!launcher.self_update.has_update());
        assert_eq!(
            launcher.self_update.intent(),
            Some(updater::UpdateIntent::Upgrade)
        );
        assert!(
            launcher
                .state
                .settings
                .dismissed_notices
                .contains("welcome")
        );
        let banner = render_banner(&mut launcher, &ctx);
        let rendered: Vec<_> = banner
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Text(text) => Some(text.galley.job.text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            rendered.is_empty(),
            "dismissed failed Normal update must leave the banner hidden; rendered: {rendered:?}"
        );
    }

    #[test]
    fn prepared_rollback_banner_blocks_other_actions() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        launcher.state.settings.self_update_repo = TEST_REPO.into();
        let rollback = rollback_package("v0.13.6");
        seed_cached_package(&launcher.data, &rollback);
        launcher
            .self_update
            .set_test_candidates(Some(update_package("v0.13.8")), Some(rollback));
        launcher
            .self_update
            .prepare(TEST_REPO, &launcher.data, updater::UpdateIntent::Rollback)
            .unwrap();
        wait_for_updater_phase(&mut launcher, updater::Phase::Ready);

        assert!(launcher.self_update.is_busy());
        assert!(
            !launcher
                .self_update
                .can_prepare(updater::UpdateIntent::Upgrade)
        );
        assert!(
            !launcher
                .self_update
                .can_prepare(updater::UpdateIntent::Rollback)
        );
        launcher.dialog = Some(Dialog::Settings);
        let settings = render_settings_dialog(&mut launcher, &ctx);
        assert!(!has_rendered_text(&settings, "Rollback to v0.13.6"));
        launcher.dialog = None;

        let banner = render_banner(&mut launcher, &ctx);
        assert!(has_rendered_text(&banner, "ROLLBACK"));
        assert!(has_rendered_text(&banner, "Restart to roll back"));
        let action = rendered_text_center(&banner, "Restart to roll back");
        let dismiss = action + vec2(108.0, 0.0);
        for pressed in [true, false] {
            let _ = ctx.run(pointer_frame(dismiss, pressed), |ctx| {
                CentralPanel::default().show(ctx, |ui| launcher.banner(ui));
            });
        }
        assert!(
            !launcher
                .state
                .settings
                .dismissed_notices
                .contains("welcome")
        );
        assert_eq!(
            launcher.self_update.intent(),
            Some(updater::UpdateIntent::Rollback)
        );
    }

    #[test]
    fn quit_cancels_updater_download_and_catalog_jobs() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let catalog_control = Arc::new(TransferControl::default());
        launcher.jobs.insert(
            "catalog-app".into(),
            Job {
                control: Arc::clone(&catalog_control),
                downloaded: 0,
                total: 0,
                phase: "Downloading".into(),
                cancellable: true,
            },
        );
        launcher.state.settings.self_update_repo = TEST_REPO.into();
        block_updater_cache_directory(&launcher);
        launcher
            .self_update
            .set_test_candidates(None, Some(rollback_package("v0.13.6")));
        launcher
            .self_update
            .prepare(TEST_REPO, &launcher.data, updater::UpdateIntent::Rollback)
            .unwrap();

        let output = ctx.run(header_input(Vec::new()), |ctx| launcher.quit(ctx));
        assert!(launcher.exit);
        assert!(catalog_control.cancelled.load(Ordering::Relaxed));
        assert!(
            output.viewport_output[&ViewportId::ROOT]
                .commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Close))
        );
        wait_for_updater_phase(&mut launcher, updater::Phase::Failed);
        assert_eq!(launcher.self_update.status, "Download cancelled.");
    }

    #[test]
    fn header_uses_one_compact_window_menu_button_in_both_themes() {
        for theme in ["dark", "light"] {
            let (mut launcher, ctx, _temp) = header_fixture(theme);
            let output = ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx));
            let controls: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    Shape::Rect(rect)
                        if rect.rect.top() >= 0.0
                            && rect.rect.bottom() <= style::HEADER
                            && rect.rect.right() >= 900.0
                            && rect.rect.width() < 200.0
                            && rect.rect.height() >= 30.0 =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                })
                .collect();

            assert_eq!(
                controls.len(),
                1,
                "{theme} header must have exactly one window control"
            );
            assert_eq!(controls[0].size(), vec2(32.0, 36.0));
            assert_eq!(controls[0].center(), pos2(1072.0, 24.0));
        }
    }

    fn pointer_frame(pos: Pos2, pressed: bool) -> RawInput {
        header_input(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::default(),
            },
        ])
    }

    fn open_window_menu(launcher: &mut Launcher, ctx: &Context) -> FullOutput {
        let menu_pos = pos2(1072.0, 24.0);
        let _ = ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx));
        let _ = ctx.run(pointer_frame(menu_pos, true), |ctx| launcher.header(ctx));
        let _ = ctx.run(pointer_frame(menu_pos, false), |ctx| launcher.header(ctx));
        let _ = ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx));
        ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx))
    }

    fn rendered_text_center(output: &FullOutput, label: &str) -> Pos2 {
        output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                Shape::Text(text) if text.galley.job.text == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing rendered text: {label}"))
    }

    #[test]
    fn footer_shows_the_running_version_and_opens_about() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let output = ctx.run(header_input(Vec::new()), |ctx| launcher.footer(ctx));
        let version = format!("V{}", env!("CARGO_PKG_VERSION"));
        let center = rendered_text_center(&output, &version);
        assert!(center.x > 900.0);
        assert!(
            !output.shapes.iter().any(|clipped| match &clipped.shape {
                Shape::Rect(rect) => {
                    rect.rect.width() < 60.0
                        && rect.rect.height() < 40.0
                        && rect.rect.right() > 900.0
                }
                _ => false,
            }),
            "the footer must not render the old icon button"
        );

        let _ = ctx.run(pointer_frame(center, true), |ctx| launcher.footer(ctx));
        let _ = ctx.run(pointer_frame(center, false), |ctx| launcher.footer(ctx));
        assert!(matches!(launcher.dialog, Some(Dialog::About)));
    }

    fn click_rendered_text(
        launcher: &mut Launcher,
        ctx: &Context,
        output: &FullOutput,
        label: &str,
    ) -> FullOutput {
        let pos = rendered_text_center(output, label);
        let _ = ctx.run(pointer_frame(pos, true), |ctx| launcher.header(ctx));
        ctx.run(pointer_frame(pos, false), |ctx| launcher.header(ctx))
    }

    fn assert_menu_action_is_visible(output: &FullOutput, label: &str) {
        let clipped = output
            .shapes
            .iter()
            .find(|clipped| match &clipped.shape {
                Shape::Text(text) => text.galley.job.text == label,
                _ => false,
            })
            .unwrap_or_else(|| panic!("window menu is missing {label}"));
        let Shape::Text(text) = &clipped.shape else {
            unreachable!();
        };
        let text_rect = Rect::from_min_size(text.pos, text.galley.size());
        assert!(
            clipped.clip_rect.contains_rect(text_rect),
            "{label} must not be clipped: text={text_rect:?} clip={:?}",
            clipped.clip_rect
        );
        assert!(
            clipped.clip_rect.width() >= 160.0,
            "{label} must have a usable menu width: {:?}",
            clipped.clip_rect
        );
    }

    #[test]
    fn window_menu_opens_with_settings_and_window_actions() {
        for theme in ["dark", "light"] {
            let (mut launcher, ctx, _temp) = header_fixture(theme);
            let output = open_window_menu(&mut launcher, &ctx);

            for label in ["Settings", "Minimize", "Maximize / restore", "Close"] {
                assert_menu_action_is_visible(&output, label);
            }
        }
    }

    #[test]
    fn window_menu_closes_when_pressing_escape() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let _ = open_window_menu(&mut launcher, &ctx);
        let _ = ctx.run(
            header_input(vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: Some(Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::default(),
            }]),
            |ctx| launcher.header(ctx),
        );
        let after = ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx));

        assert!(!after.shapes.iter().any(|clipped| match &clipped.shape {
            Shape::Text(text) => text.galley.job.text == "Settings",
            _ => false,
        }));
    }

    #[test]
    fn settings_window_menu_action_opens_the_settings_dialog() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let output = open_window_menu(&mut launcher, &ctx);
        let settings = rendered_text_center(&output, "Settings");
        let _ = ctx.run(pointer_frame(settings, true), |ctx| launcher.header(ctx));
        let _ = ctx.run(pointer_frame(settings, false), |ctx| launcher.header(ctx));

        assert!(matches!(launcher.dialog, Some(Dialog::Settings)));
    }

    #[test]
    fn window_menu_closes_when_clicking_the_header_outside_it() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let _ = open_window_menu(&mut launcher, &ctx);
        let outside = pos2(500.0, 24.0);
        let _ = ctx.run(pointer_frame(outside, true), |ctx| launcher.header(ctx));
        let _ = ctx.run(pointer_frame(outside, false), |ctx| launcher.header(ctx));
        let after = ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx));

        assert!(!after.shapes.iter().any(|clipped| match &clipped.shape {
            Shape::Text(text) => text.galley.job.text == "Settings",
            _ => false,
        }));
    }

    #[test]
    fn window_menu_closes_after_an_action() {
        for action in ["Settings", "Minimize", "Maximize / restore", "Close"] {
            let (mut launcher, ctx, _temp) = header_fixture("dark");
            let menu = open_window_menu(&mut launcher, &ctx);
            let _ = click_rendered_text(&mut launcher, &ctx, &menu, action);
            let after = ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx));

            for label in ["Settings", "Minimize", "Maximize / restore", "Close"] {
                assert!(
                    !after.shapes.iter().any(|clipped| match &clipped.shape {
                        Shape::Text(text) => text.galley.job.text == label,
                        _ => false,
                    }),
                    "{action} must close the window menu"
                );
            }
        }
    }

    fn full_catalog_input(events: Vec<egui::Event>) -> RawInput {
        let mut input = header_input(events);
        input.screen_rect = Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1120.0, 760.0)));
        input
    }

    fn open_full_catalog_window_menu(
        launcher: &mut Launcher,
        ctx: &Context,
        frame: &mut eframe::Frame,
    ) -> FullOutput {
        let _ = ctx.run(full_catalog_input(Vec::new()), |ctx| {
            eframe::App::update(launcher, ctx, frame)
        });
        let pos = pos2(1098.0, 24.0);
        let _ = ctx.run(
            full_catalog_input(vec![egui::Event::PointerMoved(pos)]),
            |ctx| eframe::App::update(launcher, ctx, frame),
        );
        for pressed in [true, false] {
            let _ = ctx.run(
                full_catalog_input(vec![egui::Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::default(),
                }]),
                |ctx| eframe::App::update(launcher, ctx, frame),
            );
        }
        let _ = ctx.run(full_catalog_input(Vec::new()), |ctx| {
            eframe::App::update(launcher, ctx, frame)
        });
        ctx.run(full_catalog_input(Vec::new()), |ctx| {
            eframe::App::update(launcher, ctx, frame)
        })
    }

    #[test]
    fn full_catalog_ui_opens_the_window_menu_at_the_production_size() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let mut frame = eframe::Frame::_new_kittest();
        let output = open_full_catalog_window_menu(&mut launcher, &ctx, &mut frame);

        for label in ["Settings", "Minimize", "Maximize / restore", "Close"] {
            assert_menu_action_is_visible(&output, label);
        }
    }

    #[test]
    fn full_catalog_ui_closes_the_window_menu_when_pressing_escape() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let mut frame = eframe::Frame::_new_kittest();
        let _ = open_full_catalog_window_menu(&mut launcher, &ctx, &mut frame);
        let _ = ctx.run(
            full_catalog_input(vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: Some(Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::default(),
            }]),
            |ctx| eframe::App::update(&mut launcher, ctx, &mut frame),
        );
        let after = ctx.run(full_catalog_input(Vec::new()), |ctx| {
            eframe::App::update(&mut launcher, ctx, &mut frame)
        });

        assert!(!after.shapes.iter().any(|clipped| match &clipped.shape {
            Shape::Text(text) => text.galley.job.text == "Settings",
            _ => false,
        }));
    }

    #[test]
    fn full_catalog_ui_escape_closes_the_window_menu_without_closing_settings() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let mut frame = eframe::Frame::_new_kittest();
        let _ = open_full_catalog_window_menu(&mut launcher, &ctx, &mut frame);
        let _ = ctx.run(
            full_catalog_input(vec![egui::Event::Key {
                key: Key::Comma,
                physical_key: Some(Key::Comma),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::CTRL,
            }]),
            |ctx| eframe::App::update(&mut launcher, ctx, &mut frame),
        );
        assert!(matches!(launcher.dialog, Some(Dialog::Settings)));
        assert!(ctx.memory(|m| m.is_popup_open(window_menu_popup_id())));

        let _ = ctx.run(
            full_catalog_input(vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: Some(Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::default(),
            }]),
            |ctx| eframe::App::update(&mut launcher, ctx, &mut frame),
        );

        assert!(!ctx.memory(|m| m.is_popup_open(window_menu_popup_id())));
        assert!(matches!(launcher.dialog, Some(Dialog::Settings)));
    }

    #[test]
    fn minimize_window_menu_action_minimizes_the_viewport() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let menu = open_window_menu(&mut launcher, &ctx);
        let output = click_rendered_text(&mut launcher, &ctx, &menu, "Minimize");

        assert!(
            output.viewport_output[&ViewportId::ROOT]
                .commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Minimized(true)))
        );
    }

    #[test]
    fn maximize_window_menu_action_toggles_the_viewport_state() {
        for maximized in [false, true] {
            let (mut launcher, ctx, _temp) = header_fixture("dark");
            let menu = open_window_menu(&mut launcher, &ctx);
            let pos = rendered_text_center(&menu, "Maximize / restore");
            let mut pressed = pointer_frame(pos, true);
            let mut released = pointer_frame(pos, false);
            for input in [&mut pressed, &mut released] {
                input
                    .viewports
                    .get_mut(&ViewportId::ROOT)
                    .unwrap()
                    .maximized = Some(maximized);
            }
            let _ = ctx.run(pressed, |ctx| launcher.header(ctx));
            let output = ctx.run(released, |ctx| launcher.header(ctx));

            assert!(output.viewport_output[&ViewportId::ROOT]
                .commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Maximized(value) if *value == !maximized)));
        }
    }

    #[test]
    fn close_window_menu_action_closes_the_viewport() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let menu = open_window_menu(&mut launcher, &ctx);
        let output = click_rendered_text(&mut launcher, &ctx, &menu, "Close");

        assert!(
            output.viewport_output[&ViewportId::ROOT]
                .commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Close))
        );
    }

    #[test]
    fn header_paints_the_cached_wide_brand_logo_in_both_themes() {
        for theme in ["dark", "light"] {
            let (mut launcher, ctx, _temp) = header_fixture(theme);
            let first = ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx));
            let (logo_id, logo_meta) = ctx
                .tex_manager()
                .read()
                .allocated()
                .find(|(_, meta)| meta.name == "xinghe-logo-blue")
                .map(|(&id, meta)| (id, meta.clone()))
                .expect("the header must load the approved brand logo");
            assert!(logo_meta.size[0] as f32 / logo_meta.size[1] as f32 > 1.5);

            let logo = first
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    Shape::Mesh(mesh) if mesh.texture_id == logo_id => Some(mesh),
                    _ => None,
                })
                .expect("the header must paint the approved brand logo");
            let bounds = logo.vertices.iter().fold(Rect::NOTHING, |bounds, vertex| {
                bounds.union(Rect::from_center_size(vertex.pos, Vec2::ZERO))
            });
            assert!(bounds.width() / bounds.height() > 1.5);
            assert!(bounds.center().distance(pos2(28.0, 24.0)) < 0.1);
            assert!(bounds.left() >= 10.0 && bounds.right() <= 46.0);
            assert!(bounds.top() >= 12.0 && bounds.bottom() <= 36.0);

            let second = ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx));
            assert!(
                !second
                    .textures_delta
                    .set
                    .iter()
                    .any(|(id, _)| *id == logo_id)
            );
            let manager = ctx.tex_manager();
            let textures = manager.read();
            let logo_textures: Vec<_> = textures
                .allocated()
                .filter(|(_, meta)| meta.name == "xinghe-logo-blue")
                .collect();
            assert_eq!(logo_textures.len(), 1, "the logo texture must be cached");
            assert_eq!(*logo_textures[0].0, logo_id);
            assert!(second.shapes.iter().any(|clipped| matches!(
                &clipped.shape,
                Shape::Mesh(mesh) if mesh.texture_id == logo_id
            )));
        }
    }

    #[test]
    fn expanded_header_drag_region_starts_dragging_beside_the_menu() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let start = pos2(1000.0, 24.0);
        let _ = ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx));
        let _ = ctx.run(
            header_input(vec![egui::Event::PointerMoved(start)]),
            |ctx| launcher.header(ctx),
        );
        let _ = ctx.run(pointer_frame(start, true), |ctx| launcher.header(ctx));
        let output = ctx.run(
            header_input(vec![egui::Event::PointerMoved(start + vec2(12.0, 0.0))]),
            |ctx| launcher.header(ctx),
        );

        assert!(
            output.viewport_output[&ViewportId::ROOT]
                .commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::StartDrag))
        );
    }

    #[test]
    fn expanded_header_drag_region_preserves_double_click_maximize() {
        let (mut launcher, ctx, _temp) = header_fixture("dark");
        let pos = pos2(1000.0, 24.0);
        let _ = ctx.run(header_input(Vec::new()), |ctx| launcher.header(ctx));
        let mut hover = header_input(vec![egui::Event::PointerMoved(pos)]);
        hover.time = Some(0.9);
        let _ = ctx.run(hover, |ctx| launcher.header(ctx));

        let mut first_down = pointer_frame(pos, true);
        first_down.time = Some(1.0);
        let _ = ctx.run(first_down, |ctx| launcher.header(ctx));
        let mut first_up = pointer_frame(pos, false);
        first_up.time = Some(1.05);
        let _ = ctx.run(first_up, |ctx| launcher.header(ctx));
        let mut second_down = pointer_frame(pos, true);
        second_down.time = Some(1.1);
        let _ = ctx.run(second_down, |ctx| launcher.header(ctx));
        let mut second_up = pointer_frame(pos, false);
        second_up.time = Some(1.15);
        let output = ctx.run(second_up, |ctx| launcher.header(ctx));

        assert!(
            output.viewport_output[&ViewportId::ROOT]
                .commands
                .iter()
                .any(|command| matches!(command, ViewportCommand::Maximized(true)))
        );
    }

    #[test]
    fn h5_check_results_are_generation_scoped_and_latest_request_is_queued() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut launcher = m1_launcher_fixture(State::default(), temp.path().to_owned());
        launcher.check_generation = 7;
        launcher.check_inflight = Some(7);
        launcher.checking = true;
        let stale_release = Release {
            tag: "v9.9.9".into(),
            notes: String::new(),
            published_at: String::new(),
            url: String::new(),
            prerelease: false,
            assets: Vec::new(),
        };

        m1_apply_event(
            &mut launcher,
            Event::Release {
                generation: 6,
                id: "stale-app".into(),
                release: Some(stale_release.clone()),
                error: None,
            },
        );
        assert!(!launcher.state.releases.contains_key("stale-app"));

        m1_apply_event(
            &mut launcher,
            Event::CheckFinished {
                generation: 6,
                errors: vec!["stale check".into()],
            },
        );
        assert!(launcher.checking);
        assert_eq!(launcher.check_inflight, Some(7));
        assert_eq!(launcher.check_generation, 7);
        assert!(launcher.toast.is_none());

        launcher.check();

        assert_eq!(launcher.check_generation, 8);
        assert_eq!(launcher.check_inflight, Some(7));
        assert!(launcher.checking);

        m1_apply_event(
            &mut launcher,
            Event::Release {
                generation: 7,
                id: "current-old".into(),
                release: Some(stale_release),
                error: None,
            },
        );
        assert!(!launcher.state.releases.contains_key("current-old"));
        assert!(launcher.errors.is_empty());

        m1_apply_event(
            &mut launcher,
            Event::CheckFinished {
                generation: 7,
                errors: vec!["stale active check".into()],
            },
        );

        assert!(!launcher.checking);
        assert_eq!(launcher.check_inflight, None);
        assert_eq!(launcher.check_generation, 8);
        assert!(launcher.toast.is_none());
        assert!(launcher.errors.is_empty());
    }

    #[test]
    fn h5_discovery_arming_rejects_overlap() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut launcher = m1_launcher_fixture(State::default(), temp.path().to_owned());
        launcher.installed_revision = 4;

        assert_eq!(launcher.arm_discovery(), Some(4));
        assert_eq!(launcher.discovery_revision, Some(4));
        assert_eq!(launcher.arm_discovery(), None);
        assert_eq!(launcher.discovery_revision, Some(4));
    }

    #[test]
    fn h5_stale_discovery_retry_is_job_gated_and_coalesced() {
        use std::sync::atomic::AtomicUsize;

        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut launcher = m1_launcher_fixture(State::default(), temp.path().to_owned());
        let calls = Arc::new(AtomicUsize::new(0));

        let idle = Arc::clone(&calls);
        let mut spawn = move |_, _, _| {
            idle.fetch_add(1, Ordering::Relaxed);
            Ok(())
        };
        launcher.retry_discovery_using(&mut spawn);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(launcher.discovery_revision, None);

        launcher.discovery_retry = true;
        let first = Arc::clone(&calls);
        let mut spawn = move |_, _, _| {
            first.fetch_add(1, Ordering::Relaxed);
            Ok(())
        };
        launcher.retry_discovery_using(&mut spawn);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(launcher.discovery_revision, Some(0));
        assert!(!launcher.discovery_retry);

        let second = Arc::clone(&calls);
        let mut spawn = move |_, _, _| {
            second.fetch_add(1, Ordering::Relaxed);
            Ok(())
        };
        launcher.retry_discovery_using(&mut spawn);
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        launcher.discovery_revision = None;
        launcher.discovery_retry = true;
        launcher.jobs.insert(
            "test-app".into(),
            Job {
                control: Arc::new(TransferControl::default()),
                downloaded: 0,
                total: 0,
                phase: "Installing".into(),
                cancellable: true,
            },
        );
        let blocked = Arc::clone(&calls);
        let mut spawn = move |_, _, _| {
            blocked.fetch_add(1, Ordering::Relaxed);
            Ok(())
        };
        launcher.retry_discovery_using(&mut spawn);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(launcher.discovery_retry);
        assert_eq!(launcher.discovery_revision, None);

        launcher.jobs.clear();
        let retried = Arc::clone(&calls);
        let mut spawn = move |_, _, _| {
            retried.fetch_add(1, Ordering::Relaxed);
            Ok(())
        };
        launcher.retry_discovery_using(&mut spawn);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert!(!launcher.discovery_retry);
        assert_eq!(launcher.discovery_revision, Some(0));

        let overlap = Arc::clone(&calls);
        let mut spawn = move |_, _, _| {
            overlap.fetch_add(1, Ordering::Relaxed);
            Ok(())
        };
        launcher.start_discovery_using(&mut spawn);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn h5_stale_discovery_cannot_replace_newer_installed_state() {
        use std::sync::atomic::AtomicUsize;

        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let installed = model::Installed {
            version: "v2.0.0".into(),
            exe: PathBuf::from("fixtures/test-app/TestApp.exe"),
            root: PathBuf::from("fixtures/test-app"),
            kind: "portable".into(),
            product_code: None,
            managed: true,
        };
        let mut state = State::default();
        state.installed.insert("test-app".into(), installed.clone());
        mark_msi_removal_pending(&mut state, "test-app");
        let mut launcher = m1_launcher_fixture(state, temp.path().to_owned());
        let retries = Arc::new(AtomicUsize::new(0));
        let retry_count = Arc::clone(&retries);
        launcher.discovery_spawn = Some(Box::new(move |_, _, _| {
            retry_count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }));
        launcher.discovery_revision = Some(0);

        m1_apply_event(
            &mut launcher,
            Event::Installed {
                id: "test-app".into(),
                installed: installed.clone(),
                preserved: Vec::new(),
                recovery: Vec::new(),
            },
        );
        assert_eq!(launcher.installed_revision, 1);
        launcher.toast = None;

        m1_apply_event(
            &mut launcher,
            Event::Discovered {
                installed: BTreeMap::new(),
                recovery: Vec::new(),
                complete: true,
                confirmed_removed: BTreeSet::from(["test-app".into()]),
            },
        );

        assert_eq!(launcher.installed_revision, 1);
        assert_eq!(launcher.discovery_revision, Some(1));
        assert_eq!(retries.load(Ordering::Relaxed), 1);
        assert!(!launcher.discovery_retry);
        assert!(launcher.state.installed.contains_key("test-app"));
        assert!(launcher.state.pending_msi_removals.contains("test-app"));
        assert!(launcher.toast.is_none());
        assert!(!launcher.discovered);

        m1_apply_event(
            &mut launcher,
            Event::Discovered {
                installed: BTreeMap::from([("test-app".into(), installed)]),
                recovery: Vec::new(),
                complete: true,
                confirmed_removed: BTreeSet::new(),
            },
        );

        assert_eq!(launcher.installed_revision, 2);
        assert!(launcher.state.installed.contains_key("test-app"));
        assert!(launcher.state.pending_msi_removals.contains("test-app"));
        assert!(!launcher.discovery_retry);
        assert!(launcher.discovered);
    }

    #[test]
    fn h5_removal_events_advance_installed_revision() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let installed = model::Installed {
            version: "v1.0.0".into(),
            exe: PathBuf::from("fixtures/test-app/TestApp.exe"),
            root: PathBuf::from("fixtures/test-app"),
            kind: "portable".into(),
            product_code: None,
            managed: true,
        };
        let mut launcher = m1_launcher_fixture(State::default(), temp.path().to_owned());

        m1_apply_event(
            &mut launcher,
            Event::Installed {
                id: "test-app".into(),
                installed,
                preserved: Vec::new(),
                recovery: Vec::new(),
            },
        );
        assert_eq!(launcher.installed_revision, 1);

        m1_apply_event(
            &mut launcher,
            Event::Removed {
                id: "test-app".into(),
                preserved: Vec::new(),
                warning: None,
            },
        );
        assert_eq!(launcher.installed_revision, 2);

        m1_apply_event(
            &mut launcher,
            Event::MsiRemovalPending {
                id: "test-app".into(),
            },
        );
        assert_eq!(launcher.installed_revision, 3);
        assert!(launcher.state.pending_msi_removals.contains("test-app"));
    }

    #[test]
    fn h5_active_removal_job_blocks_duplicate_remove() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let root = temp.path().join("test-app");
        let mut state = State::default();
        state.installed.insert(
            "test-app".into(),
            model::Installed {
                version: "v1.0.0".into(),
                exe: root.join("TestApp.exe"),
                root,
                kind: "portable".into(),
                product_code: None,
                managed: true,
            },
        );
        let mut launcher = m1_launcher_fixture(state, temp.path().to_owned());
        launcher.jobs.insert(
            "test-app".into(),
            Job {
                control: Arc::new(TransferControl::default()),
                downloaded: 0,
                total: 0,
                phase: "Active removal".into(),
                cancellable: false,
            },
        );

        launcher.remove("test-app");

        assert_eq!(launcher.jobs.len(), 1);
        assert_eq!(
            launcher.jobs.get("test-app").unwrap().phase,
            "Active removal"
        );
    }

    #[test]
    fn h5_discovery_completion_applies_deferred_auto_install() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut state = State::default();
        state.settings.auto_install = true;
        let mut launcher = m1_launcher_fixture(state, temp.path().to_owned());
        launcher.check_generation = 1;
        launcher.check_inflight = Some(1);
        launcher.checking = true;

        m1_apply_event(
            &mut launcher,
            Event::CheckFinished {
                generation: 1,
                errors: vec![],
            },
        );
        assert_eq!(launcher.pending_auto_install, Some(1));
        assert_eq!(launcher.auto_install_calls, 0);
        assert!(!launcher.discovered);

        launcher.check();
        assert_eq!(launcher.pending_auto_install, None);
        assert_eq!(launcher.check_generation, 2);
        assert_eq!(launcher.check_inflight, Some(2));
        assert_eq!(launcher.auto_install_calls, 0);

        launcher.events(&Context::default());
        assert_eq!(launcher.pending_auto_install, Some(2));
        assert!(!launcher.discovered);

        m1_apply_event(
            &mut launcher,
            Event::Discovered {
                installed: BTreeMap::new(),
                recovery: Vec::new(),
                complete: true,
                confirmed_removed: BTreeSet::new(),
            },
        );

        assert_eq!(launcher.pending_auto_install, None);
        assert_eq!(launcher.auto_install_calls, 1);
        assert!(launcher.discovered);

        launcher.state.settings.auto_install = false;
        launcher.pending_auto_install = Some(launcher.check_generation);
        m1_apply_event(
            &mut launcher,
            Event::Discovered {
                installed: BTreeMap::new(),
                recovery: Vec::new(),
                complete: true,
                confirmed_removed: BTreeSet::new(),
            },
        );

        assert_eq!(launcher.pending_auto_install, None);
        assert_eq!(launcher.auto_install_calls, 1);
        assert!(launcher.discovered);
    }

    #[test]
    fn m1_pending_event_persists_marker_and_retains_installed_state() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut state = State::default();
        state.installed.insert(
            "test-app".into(),
            model::Installed {
                version: "1.0.0".into(),
                exe: PathBuf::from("fixtures/test-app/TestApp.exe"),
                root: PathBuf::from("fixtures/test-app"),
                kind: "msi".into(),
                product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
                managed: false,
            },
        );
        let mut launcher = m1_launcher_fixture(state, temp.path().to_owned());
        launcher.jobs.insert(
            "test-app".into(),
            Job {
                control: Arc::new(TransferControl::default()),
                downloaded: 0,
                total: 0,
                phase: "Removing…".into(),
                cancellable: false,
            },
        );

        m1_apply_event(
            &mut launcher,
            Event::MsiRemovalPending {
                id: "test-app".into(),
            },
        );

        assert!(!launcher.jobs.contains_key("test-app"));
        assert!(launcher.state.installed.contains_key("test-app"));
        assert!(launcher.state.pending_msi_removals.contains("test-app"));
        assert!(!launcher.dirty);
        assert!(
            launcher
                .toast
                .as_ref()
                .is_some_and(|(text, error, _)| { text.contains("restart Windows") && !error })
        );
        let persisted: State =
            serde_json::from_slice(&std::fs::read(temp.path().join("state.json")).unwrap())
                .unwrap();
        assert!(persisted.pending_msi_removals.contains("test-app"));
        assert!(persisted.installed.contains_key("test-app"));
    }

    #[test]
    fn m1_pending_event_surfaces_save_failure_and_keeps_dirty_state() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let blocked = temp.path().join("blocked-data");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let mut launcher = m1_launcher_fixture(State::default(), blocked);

        m1_apply_event(
            &mut launcher,
            Event::MsiRemovalPending {
                id: "test-app".into(),
            },
        );

        assert!(launcher.state.pending_msi_removals.contains("test-app"));
        assert!(launcher.dirty);
        assert!(launcher.toast.as_ref().is_some_and(|(text, error, _)| {
            text.contains("Could not save") && text.contains("pending-removal") && *error
        }));
    }

    #[test]
    fn m1_discovery_event_requires_complete_confirmed_absence() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut launcher = m1_launcher_fixture(m1_pending_state(), temp.path().to_owned());

        m1_apply_event(
            &mut launcher,
            Event::Discovered {
                installed: BTreeMap::new(),
                recovery: Vec::new(),
                complete: true,
                confirmed_removed: BTreeSet::new(),
            },
        );
        assert!(launcher.state.pending_msi_removals.contains("test-app"));
        assert!(launcher.state.installed.contains_key("test-app"));
        assert!(launcher.toast.as_ref().is_none());
        assert!(launcher.discovered);

        m1_apply_event(
            &mut launcher,
            Event::Discovered {
                installed: BTreeMap::new(),
                recovery: Vec::new(),
                complete: false,
                confirmed_removed: BTreeSet::new(),
            },
        );
        assert!(launcher.state.pending_msi_removals.contains("test-app"));
        assert!(launcher.state.installed.contains_key("test-app"));
        assert!(launcher.discovered);
        assert!(launcher.toast.as_ref().is_some_and(|(text, error, _)| {
            text.contains("incomplete") && text.contains("Restart Xinghe Launcher") && *error
        }));

        m1_apply_event(
            &mut launcher,
            Event::Discovered {
                installed: BTreeMap::new(),
                recovery: Vec::new(),
                complete: true,
                confirmed_removed: BTreeSet::from(["test-app".into()]),
            },
        );
        assert!(!launcher.state.pending_msi_removals.contains("test-app"));
        assert!(!launcher.state.installed.contains_key("test-app"));
        assert!(launcher.discovered);
        assert!(launcher.toast.as_ref().is_some_and(|(text, _, _)| {
            text.contains("Removal completed after Windows restarted")
        }));
        let persisted: State =
            serde_json::from_slice(&std::fs::read(temp.path().join("state.json")).unwrap())
                .unwrap();
        assert!(!persisted.pending_msi_removals.contains("test-app"));

        launcher.toast = None;
        m1_apply_event(
            &mut launcher,
            Event::Discovered {
                installed: BTreeMap::new(),
                recovery: Vec::new(),
                complete: true,
                confirmed_removed: BTreeSet::from(["test-app".into()]),
            },
        );
        assert!(
            launcher.toast.is_none(),
            "duplicate completion must be silent"
        );
    }

    #[test]
    fn m1_pending_open_action_uses_the_primary_guard() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut launcher = m1_launcher_fixture(m1_pending_state(), temp.path().to_owned());

        launcher.open_installed("test-app");

        assert!(!launcher.state.settings.launches.contains_key("test-app"));
        assert!(
            launcher
                .toast
                .as_ref()
                .is_some_and(|(text, error, _)| { text.contains("Restart Windows") && *error })
        );
    }

    #[test]
    fn m1_pending_msi_removal_survives_until_discovery_confirms_removal() {
        let id = "test-app";
        let installed = model::Installed {
            version: "1.0.0".into(),
            exe: PathBuf::from("fixtures/test-app/TestApp.exe"),
            root: PathBuf::from("fixtures/test-app"),
            kind: "msi".into(),
            product_code: Some("{12345678-1234-1234-ABCD-123456789012}".into()),
            managed: false,
        };
        let mut state = State::default();
        state.installed.insert(id.into(), installed.clone());

        let message = mark_msi_removal_pending(&mut state, id);

        assert!(message.contains("restart Windows"));
        assert!(state.pending_msi_removals.contains(id));
        assert!(state.installed.contains_key(id));
        assert!(pending_msi_removal_error(&state, id).is_some());

        let completed = apply_discovered_installed(
            &mut state,
            BTreeMap::from([(id.into(), installed.clone())]),
            BTreeSet::new(),
        );
        assert!(completed.is_empty());
        assert!(state.pending_msi_removals.contains(id));
        assert!(state.installed.contains_key(id));

        let completed =
            apply_discovered_installed(&mut state, BTreeMap::new(), BTreeSet::from([id.into()]));
        assert_eq!(completed, vec![id]);
        assert!(!state.pending_msi_removals.contains(id));
        assert!(!state.installed.contains_key(id));
        assert!(pending_msi_removal_error(&state, id).is_none());
        assert!(
            apply_discovered_installed(&mut state, BTreeMap::new(), BTreeSet::from([id.into()]))
                .is_empty(),
            "duplicate discovery must not report completion twice"
        );
    }

    #[test]
    fn startup_network_check_respects_setting_and_capabilities() {
        assert!(startup_checks_enabled(Capabilities::ordinary(false), true));
        assert!(!startup_checks_enabled(
            Capabilities::ordinary(false),
            false
        ));
        assert!(!startup_checks_enabled(Capabilities::ordinary(true), true));
        assert!(!startup_checks_enabled(Capabilities::diagnostic(), true));
    }

    #[test]
    fn low_history_failure_is_not_cached_and_success_clears_error() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut launcher = m1_launcher_fixture(State::default(), temp.path().to_owned());

        m1_apply_event(
            &mut launcher,
            Event::History {
                id: "test-app".into(),
                releases: Vec::new(),
                error: Some("history unavailable".into()),
            },
        );

        assert!(!launcher.history.contains_key("test-app"));
        assert!(launcher.errors.contains_key("test-app"));

        m1_apply_event(
            &mut launcher,
            Event::History {
                id: "test-app".into(),
                releases: vec![Release {
                    tag: "v1.0.0".into(),
                    notes: String::new(),
                    published_at: String::new(),
                    url: String::new(),
                    prerelease: false,
                    assets: Vec::new(),
                }],
                error: None,
            },
        );

        assert_eq!(launcher.history["test-app"].len(), 1);
        assert!(!launcher.errors.contains_key("test-app"));
    }

    #[test]
    fn m4_startup_check_wiring_respects_setting_and_capabilities() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut state = State::default();
        state.settings.automatic_checks = false;
        let mut launcher = m1_launcher_fixture(state, temp.path().to_owned());

        launcher.start_startup_work();
        assert_eq!(launcher.check_inflight, None);

        launcher.state.settings.automatic_checks = true;
        launcher.capabilities = Capabilities::ordinary(true);
        launcher.start_startup_work();
        assert_eq!(launcher.check_inflight, None);

        launcher.capabilities = Capabilities::diagnostic();
        launcher.start_startup_work();
        assert_eq!(launcher.check_inflight, None);

        launcher.capabilities = Capabilities::ordinary(false);
        launcher.start_startup_work();
        assert_eq!(launcher.check_inflight, Some(1));
    }

    #[test]
    fn m4_periodic_check_gate_respects_setting_capabilities_and_busy_state() {
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut launcher = m1_launcher_fixture(State::default(), temp.path().to_owned());
        launcher.checked = Instant::now() - Duration::from_secs(721);

        launcher.state.settings.automatic_checks = false;
        assert!(!launcher.periodic_check_due());

        launcher.state.settings.automatic_checks = true;
        launcher.capabilities = Capabilities::ordinary(true);
        assert!(!launcher.periodic_check_due());

        launcher.capabilities = Capabilities::ordinary(false);
        assert!(launcher.periodic_check_due());

        launcher.checking = true;
        assert!(!launcher.periodic_check_due());

        launcher.checking = false;
        launcher.checked = Instant::now();
        assert!(!launcher.periodic_check_due());
    }

    #[test]
    fn h4r_a_ui_messages_format_zero_one_and_many_preserved_paths() {
        let previous = PathBuf::from("fixtures/apps/.test-app-previous");
        let quarantine = PathBuf::from("fixtures/apps/.test-app-quarantine-123");

        assert_eq!(
            portable_installed_message("Test App", &[]),
            "Test App is ready to open."
        );
        let one = portable_installed_message("Test App", std::slice::from_ref(&previous));
        assert!(one.contains(&previous.display().to_string()));
        let many = portable_installed_message("Test App", &[quarantine.clone(), previous.clone()]);
        assert!(many.contains(&quarantine.display().to_string()));
        assert!(many.contains(&previous.display().to_string()));

        assert_eq!(
            portable_removed_message(&[], None),
            ("Application removed.".into(), false)
        );
        let (one, warning) = portable_removed_message(std::slice::from_ref(&previous), None);
        assert!(!warning);
        assert!(one.contains(&previous.display().to_string()));
        let (many, warning) =
            portable_removed_message(&[quarantine.clone(), previous.clone()], None);
        assert!(!warning);
        assert!(many.contains(&quarantine.display().to_string()));
        assert!(many.contains(&previous.display().to_string()));
    }

    #[test]
    fn h4r_a_ui_recovery_messages_include_every_path_and_warn_on_errors() {
        assert_eq!(discovery_recovery_message(&[]), None);
        let quarantine = PathBuf::from("fixtures/apps/.test-app-quarantine-123");
        let other_quarantine = PathBuf::from("fixtures/apps/.other-app-quarantine-456");
        let notices = vec![
            backend::RecoveryNotice {
                id: "test-app".into(),
                preserved: vec![quarantine.clone()],
                error: None,
            },
            backend::RecoveryNotice {
                id: "other-app".into(),
                preserved: vec![other_quarantine.clone()],
                error: Some("Package ownership marker does not match this application".into()),
            },
        ];

        let (message, warning) = discovery_recovery_message(&notices).unwrap();

        assert!(warning, "recovery errors must be displayed as warnings");
        assert!(message.contains("test-app"));
        assert!(message.contains("other-app"));
        assert!(message.contains(&quarantine.display().to_string()));
        assert!(message.contains(&other_quarantine.display().to_string()));
        assert!(message.contains("Package ownership marker does not match"));
        let (preserved_only, warning) = discovery_recovery_message(&notices[..1]).unwrap();
        assert!(!warning);
        assert!(preserved_only.contains(&quarantine.display().to_string()));
    }

    #[test]
    fn h4_portable_ui_messages_include_preserved_paths_and_cleanup_warning() {
        let previous = PathBuf::from("fixtures/apps/.test-app-previous");
        let quarantine = PathBuf::from("fixtures/apps/.test-app-uninstalled-123");

        let installed = portable_installed_message("Test App", std::slice::from_ref(&previous));
        assert!(installed.contains("ready to open"));
        assert!(installed.contains(&previous.display().to_string()));
        assert_eq!(
            portable_installed_message("Test App", &[]),
            "Test App is ready to open."
        );

        let (removed, warning) = portable_removed_message(
            std::slice::from_ref(&quarantine),
            Some("Managed cleanup was partial: locked.txt could not be removed."),
        );
        assert!(warning);
        assert!(removed.contains(&quarantine.display().to_string()));
        assert!(removed.contains("Warning:"));
        assert!(removed.contains("Managed cleanup was partial"));
        let (clean_removal, clean_warning) =
            portable_removed_message(std::slice::from_ref(&quarantine), None);
        assert!(!clean_warning);
        assert!(clean_removal.contains(&quarantine.display().to_string()));
        let (msi_removal, msi_warning) = portable_removed_message(&[], None);
        assert!(!msi_warning);
        assert_eq!(msi_removal, "Application removed.");
    }

    #[test]
    fn real_state_snapshot_detects_nested_same_length_overwrite() {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let nested = root.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let file = nested.join("settings.json");
        std::fs::write(&file, b"before").unwrap();
        let before = real_state_files(root.path()).unwrap();

        std::fs::write(&file, b"after!").unwrap();

        assert_ne!(
            real_state_files(root.path()).unwrap(),
            before,
            "same-length nested file changes must alter the snapshot"
        );
    }

    #[test]
    fn real_state_snapshot_detects_nested_directory_and_file_creation() {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let before = real_state_files(root.path()).unwrap();

        let nested = root.path().join("nested");
        std::fs::create_dir_all(nested.join("deeper")).unwrap();
        std::fs::write(nested.join("deeper").join("created.txt"), b"created").unwrap();

        assert_ne!(
            real_state_files(root.path()).unwrap(),
            before,
            "nested directory and file creation must alter the snapshot"
        );
    }

    #[test]
    fn real_state_snapshot_detects_nested_file_deletion() {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let nested = root.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let file = nested.join("settings.json");
        std::fs::write(&file, b"settings").unwrap();
        let before = real_state_files(root.path()).unwrap();
        assert!(before.contains_key(Path::new("nested/settings.json")));

        std::fs::remove_file(&file).unwrap();

        assert_ne!(real_state_files(root.path()).unwrap(), before);
    }

    #[test]
    fn real_state_snapshot_detects_empty_directory_creation_and_deletion() {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let before = real_state_files(root.path()).unwrap();
        let directory = root.path().join("empty");

        std::fs::create_dir(&directory).unwrap();
        let created = real_state_files(root.path()).unwrap();
        assert_ne!(created, before, "empty directory creation must be visible");
        assert!(created.contains_key(Path::new("empty")));

        std::fs::remove_dir(&directory).unwrap();
        let deleted = real_state_files(root.path()).unwrap();
        assert_ne!(deleted, created, "empty directory deletion must be visible");
        assert!(!deleted.contains_key(Path::new("empty")));
    }

    #[cfg(unix)]
    #[test]
    fn real_state_snapshot_records_links_without_following_targets() {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let outside = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let target = outside.path().join("target");
        let other = outside.path().join("other");
        std::fs::create_dir(&target).unwrap();
        std::fs::create_dir(&other).unwrap();
        std::fs::write(target.join("outside.txt"), b"before").unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let before = real_state_files(root.path()).unwrap();

        assert!(before.contains_key(Path::new("link")));
        assert!(
            !before
                .keys()
                .any(|path| path != Path::new("link") && path.starts_with("link"))
        );
        std::fs::write(target.join("outside.txt"), b"after!").unwrap();
        assert_eq!(
            real_state_files(root.path()).unwrap(),
            before,
            "changes beyond a symlink must not be followed"
        );

        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&other, &link).unwrap();
        assert_ne!(
            real_state_files(root.path()).unwrap(),
            before,
            "changing a symlink target must alter the snapshot"
        );
    }

    #[cfg(unix)]
    #[test]
    fn real_state_snapshot_rejects_a_symlink_root() {
        let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let target = parent.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("state.json"), b"real state").unwrap();
        let link = parent.path().join("root-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let error = real_state_files(&link).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(windows)]
    fn create_directory_junction(link: &Path, target: &Path) -> bool {
        match std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
        {
            Ok(output) if output.status.success() => true,
            Ok(output) => {
                eprintln!(
                    "Windows junction creation unavailable: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
                false
            }
            Err(error) => {
                eprintln!("Windows junction creation unavailable: {error}");
                false
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn real_state_snapshot_rejects_a_directory_junction_root() {
        let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let target = parent.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("state.json"), b"real state").unwrap();
        let link = parent.path().join("root-link");
        if !create_directory_junction(&link, &target) {
            return;
        }

        let error = real_state_files(&link).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(windows)]
    #[test]
    fn real_state_snapshot_records_windows_junctions_without_following_targets() {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let outside = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let target = outside.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("outside.txt"), b"before").unwrap();
        let link = root.path().join("link");
        if !create_directory_junction(&link, &target) {
            return;
        }

        let before = real_state_files(root.path()).unwrap();
        assert!(matches!(
            before.get(Path::new("link")),
            Some(RealStateSnapshot {
                kind: RealStateEntryKind::Symlink { .. },
                ..
            })
        ));
        assert!(
            !before
                .keys()
                .any(|path| path != Path::new("link") && path.starts_with("link"))
        );

        std::fs::write(target.join("outside.txt"), b"after!").unwrap();
        assert_eq!(
            real_state_files(root.path()).unwrap(),
            before,
            "changes beyond a Windows junction must not be followed"
        );
    }

    #[test]
    fn real_state_snapshot_treats_a_missing_root_as_empty() {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();

        assert!(
            real_state_files(&root.path().join("missing"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn real_state_snapshot_reports_an_invalid_root() {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let file = root.path().join("not-a-directory");
        std::fs::write(&file, b"file").unwrap();

        assert!(
            real_state_files(&file).is_err(),
            "a non-directory state root must not be silently treated as empty"
        );
    }

    #[test]
    fn diagnostic_state_ignores_real_state_and_denies_persistence() {
        for mode in ["smoke", "screenshot"] {
            let real = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
            let mut persisted = State::default();
            persisted.settings.theme = "dark".into();
            persisted.settings.language = "zh-CN".into();
            persisted.settings.auto_install = true;
            persisted.settings.self_update_repo = "owner/launcher".into();
            persisted.save(real.path()).unwrap();
            let real_bytes = std::fs::read(real.path().join("state.json")).unwrap();
            let real_files = real_state_files(real.path()).unwrap();

            let mut options = Options::default();
            if mode == "smoke" {
                options.smoke = true;
            } else {
                options.screenshot = Some(PathBuf::from("capture.png"));
            }
            options.view = Some("table".into());
            options.theme = Some("light".into());
            options.language = Some("en".into());

            let initial = InitialState::load(&options, real.path().to_path_buf()).unwrap();
            let temporary = initial.diagnostic.as_ref().unwrap();
            assert_eq!(initial.data, temporary.path());
            assert_ne!(initial.data, real.path());
            assert_eq!(initial.state.settings.view, "table");
            assert_eq!(initial.state.settings.theme, "light");
            assert_eq!(initial.state.settings.language, "en");
            assert!(!initial.state.settings.auto_install);
            assert!(initial.state.settings.self_update_repo.is_empty());
            assert!(initial.state.installed.is_empty());
            assert!(initial.state.releases.is_empty());
            assert!(initial.state.last_check.is_none());
            assert!(initial.error.is_none());

            assert!(save_state(&initial.state, &initial.data, options.capabilities()).is_err());
            assert!(!initial.data.join("state.json").exists());
            assert_eq!(real_state_files(real.path()).unwrap(), real_files);
            assert_eq!(
                std::fs::read(real.path().join("state.json")).unwrap(),
                real_bytes
            );

            let temporary_path = temporary.path().to_path_buf();
            drop(initial);
            assert!(
                !temporary_path.exists(),
                "diagnostic temp state must be owned"
            );
        }
    }

    fn assert_diagnostic_temp_dir_rejected(temp_base: &Path, real_data: &Path) {
        let before = real_state_files(real_data).unwrap();
        let result = diagnostic_temp_dir(temp_base, real_data);
        assert!(
            result.is_err(),
            "temp base {} must be rejected for real data {}",
            temp_base.display(),
            real_data.display()
        );
        assert_eq!(
            real_state_files(real_data).unwrap(),
            before,
            "rejection must happen before creating diagnostic entries"
        );
    }

    #[test]
    fn diagnostic_temp_dir_rejects_temp_base_inside_real_root_without_creating_entries() {
        let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let real = parent.path().join("real");
        let temp_base = real.join("temp");
        std::fs::create_dir_all(&temp_base).unwrap();

        assert_diagnostic_temp_dir_rejected(&temp_base, &real);
    }

    #[test]
    fn diagnostic_temp_dir_rejects_temp_base_equal_to_real_root() {
        let real = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();

        assert_diagnostic_temp_dir_rejected(real.path(), real.path());
    }

    #[cfg(unix)]
    #[test]
    fn diagnostic_temp_dir_rejects_a_symlink_alias_into_real_root() {
        let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let real = parent.path().join("real");
        let temp_base = real.join("temp");
        std::fs::create_dir_all(&temp_base).unwrap();
        let alias = parent.path().join("temp-alias");
        std::os::unix::fs::symlink(&temp_base, &alias).unwrap();

        assert_diagnostic_temp_dir_rejected(&alias, &real);
    }

    #[cfg(windows)]
    #[test]
    fn diagnostic_temp_dir_rejects_a_junction_alias_into_real_root() {
        let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let real = parent.path().join("real");
        let temp_base = real.join("temp");
        std::fs::create_dir_all(&temp_base).unwrap();
        let alias = parent.path().join("temp-alias");
        if !create_directory_junction(&alias, &temp_base) {
            return;
        }

        assert_diagnostic_temp_dir_rejected(&alias, &real);
    }

    #[test]
    fn diagnostic_temp_dir_uses_an_outside_base_and_owns_its_directory() {
        let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let real = parent.path().join("real");
        let temp_base = parent.path().join("temp");
        std::fs::create_dir(&real).unwrap();
        std::fs::create_dir(&temp_base).unwrap();
        let canonical_temp_base = temp_base.canonicalize().unwrap();
        let real_before = real_state_files(&real).unwrap();

        let temporary = diagnostic_temp_dir(&temp_base, &real).unwrap();

        assert!(temporary.path().starts_with(&canonical_temp_base));
        assert_eq!(real_state_files(&real).unwrap(), real_before);
        let temporary_path = temporary.path().to_path_buf();
        drop(temporary);
        assert!(!temporary_path.exists());
    }

    #[test]
    fn diagnostic_temp_dir_allows_a_missing_real_root() {
        let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let real = parent.path().join("missing-real");
        let temp_base = parent.path().join("temp");
        std::fs::create_dir(&temp_base).unwrap();

        let temporary = diagnostic_temp_dir(&temp_base, &real).unwrap();

        assert!(temporary.path().is_dir());
        assert!(!real.exists());
    }

    #[test]
    fn diagnostic_temp_dir_fails_closed_when_temp_base_canonicalization_fails() {
        let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let real = parent.path().join("missing-real");
        let temp_base = parent.path().join("missing-temp");
        let before = real_state_files(parent.path()).unwrap();

        let error = diagnostic_temp_dir(&temp_base, &real).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(!temp_base.exists());
        assert_eq!(real_state_files(parent.path()).unwrap(), before);
    }

    #[test]
    fn diagnostic_state_rejects_environment_temp_inside_real_root() {
        const REAL_DATA_ENV: &str = "XINGHE_TEST_DIAGNOSTIC_REAL_DATA";
        if let Some(real_data) = std::env::var_os(REAL_DATA_ENV) {
            let options = Options {
                smoke: true,
                ..Options::default()
            };
            InitialState::load(&options, PathBuf::from(real_data))
                .err()
                .expect("diagnostic load must reject an environment temp base inside real state");
            return;
        }

        let parent = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let real = parent.path().join("real");
        let temp_base = real.join("temp");
        std::fs::create_dir_all(&temp_base).unwrap();
        let before = real_state_files(&real).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "ui::tests::diagnostic_state_rejects_environment_temp_inside_real_root",
                "--nocapture",
            ])
            .env(REAL_DATA_ENV, &real)
            .env("TMP", &temp_base)
            .env("TEMP", &temp_base)
            .env("TMPDIR", &temp_base)
            .output()
            .unwrap();

        assert!(
            output.status.success(),
            "diagnostic child failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            real_state_files(&real).unwrap(),
            before,
            "diagnostic load must not mutate real state before rejecting the temp base"
        );
    }

    #[test]
    fn ordinary_state_still_loads_and_persists_real_preferences() {
        let real = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut persisted = State::default();
        persisted.settings.theme = "dark".into();
        persisted.settings.auto_install = true;
        persisted.save(real.path()).unwrap();

        let options = Options::default();
        let mut initial = InitialState::load(&options, real.path().to_path_buf()).unwrap();
        assert!(initial.diagnostic.is_none());
        assert_eq!(initial.data, real.path());
        assert_eq!(initial.state.settings.theme, "dark");
        assert!(initial.state.settings.auto_install);
        assert_eq!(
            initial.state.settings.self_update_repo,
            model::DEFAULT_SELF_UPDATE_REPO
        );

        initial.state.settings.theme = "light".into();
        save_state(&initial.state, &initial.data, Capabilities::ordinary(true)).unwrap();
        assert_eq!(State::load(real.path()).unwrap().settings.theme, "light");
    }

    #[test]
    fn ordinary_state_preserves_a_custom_update_repository() {
        let real = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let mut persisted = State::default();
        persisted.settings.self_update_repo = "owner/custom-launcher".into();
        persisted.save(real.path()).unwrap();

        let initial = InitialState::load(&Options::default(), real.path().to_path_buf()).unwrap();

        assert_eq!(
            initial.state.settings.self_update_repo,
            "owner/custom-launcher"
        );
    }
}
