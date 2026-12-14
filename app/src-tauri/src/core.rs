//! Shared backend state and the status/overview pipeline.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Mutex, Notify, RwLock};

use crate::compose;
use crate::error::{AppError, AppResult};
use crate::fsutil;
use crate::gpu::GpuVerification;
use crate::import::FoundSetup;
use crate::install_state;
use crate::paths::AppPaths;
use crate::ports;
use crate::runtime::DockerCli;
use crate::series;
use crate::settings::{self, Settings};
use crate::suwayomi::{LibraryManga, LocalEntry, Schema, Suwayomi};
use crate::types::*;
use crate::watcher::{self, WatcherClient, WatcherState, WatcherStatus};

/// Internal state in `state\app-state.json` (not user settings).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Persisted {
    pub setup_completed: bool,
    pub watcher_port: u16,
    pub gpu_verification: Option<GpuVerification>,
    pub declined_imports: Vec<String>,
    pub imported: Vec<String>,
    pub manual_imports: Vec<String>,
    pub paused_for_update: bool,
    pub paused_for_disk: bool,
    pub user_paused: bool,
    /// An upgrade to this app version failed its health check and was rolled back.
    pub failed_upgrade_to: Option<String>,
    pub gpu_fallback_notified: bool,
    /// Suwayomi release the stack runs, and when Biboo last looked for a newer one.
    pub reader_version: Option<String>,
    pub updates_checked_at: Option<String>,
    /// Newest Suwayomi release that has opened this library's database: the reader is
    /// never switched to an older one (the database only migrates forward).
    pub reader_db_release: Option<String>,
    /// The imported setup's Suwayomi environment (extension repositories, TZ, ...) has
    /// been carried into server.conf. Installs that imported before this existed get it
    /// once at the next Repair.
    pub import_settings_carried: bool,
}

pub const DEFAULT_WATCHER_PORT: u16 = 4590;

pub struct Core {
    pub app: AppHandle,
    pub paths: AppPaths,
    pub app_version: String,
    pub settings: RwLock<Settings>,
    pub persisted: Mutex<Persisted>,
    pub runtime: RwLock<RuntimeStatus>,
    pub cli: RwLock<Option<DockerCli>>,
    pub gpu: RwLock<GpuStatus>,
    pub setup: RwLock<SetupState>,
    pub watcher_status: RwLock<Option<WatcherStatus>>,
    pub library: RwLock<Vec<LibraryManga>>,
    pub library_loaded_at: Mutex<Option<Instant>>,
    pub rows: RwLock<Vec<SeriesRow>>,
    pub schema: RwLock<Option<Schema>>,
    /// Local-source manga (translated copies), refreshed when a series isn't found.
    pub local_entries: RwLock<Vec<LocalEntry>>,
    pub import_progress: RwLock<ImportProgress>,
    pub move_progress: RwLock<ImportProgress>,
    pub candidates: RwLock<Vec<(ImportCandidate, FoundSetup)>>,
    pub service_problems: RwLock<Vec<Problem>>,
    /// A reader/FlareSolverr update whose rollback failed (`update:<service>`).
    pub update_problems: RwLock<Vec<Problem>>,
    pub service_failures: Mutex<HashMap<String, u32>>,
    pub notified: Mutex<HashSet<String>>,
    pub seen_recent: Mutex<Option<HashSet<String>>>,
    pub seen_problems: Mutex<Option<HashSet<String>>>,
    pub checked_chapters: Mutex<HashMap<PathBuf, SystemTime>>,
    /// Held by long operations (setup, upgrade, repair, import, library move).
    pub long_op: Mutex<()>,
    pub overview_dirty: AtomicBool,
    pub watchdog_kick: Notify,
    pub refresh_kick: Notify,
    pub cancel_copy: AtomicBool,
    pub window_visible: AtomicBool,
    /// Set right before this process hands over to an installer.
    pub exiting: AtomicBool,
    /// Set once the start-up work (setup, upgrade or repair) has finished.
    pub started: AtomicBool,
    pub settings_backup_before_migration: Option<PathBuf>,
}

pub type CoreRef = Arc<Core>;

impl Core {
    pub fn new(app: AppHandle, paths: AppPaths) -> AppResult<CoreRef> {
        paths
            .ensure()
            .map_err(|e| AppError::io("creating Biboo's folders", e))?;
        let mut persisted: Persisted = fsutil::read_json(&paths.app_state_file())
            .ok()
            .flatten()
            .unwrap_or_default();

        let mut backup = None;
        let mut settings = match settings::load(&paths.settings_file())? {
            settings::Loaded::Fresh(s) => initial_settings(s, &paths),
            settings::Loaded::Existing { settings, migrated } => {
                if migrated {
                    let dst = paths.backups().join(format!(
                        "settings-before-migration-{}.json",
                        chrono::Utc::now().format("%Y%m%d-%H%M%S")
                    ));
                    let _ = std::fs::copy(paths.settings_file(), &dst);
                    backup = Some(dst);
                }
                settings
            }
        };
        if settings.advanced.library_dir.trim().is_empty() {
            settings.advanced.library_dir = paths.default_library().to_string_lossy().into_owned();
        }
        if settings.advanced.reader_channel.is_none() {
            // Settings from before the channel existed: preview, like every install.
            settings.advanced.reader_channel = Some(settings::ReaderChannel::default());
        }
        if settings.advanced.time_zone.is_none() {
            settings.advanced.time_zone = Some(crate::timezone::default_time_zone());
        }
        settings::save(&paths.settings_file(), &settings)?;

        if persisted.watcher_port == 0 {
            let taken: HashSet<u16> = [
                settings.advanced.reader_port,
                settings.advanced.translator_port,
            ]
            .into_iter()
            .collect();
            persisted.watcher_port =
                ports::pick_free_port(DEFAULT_WATCHER_PORT, &taken, &ports::is_port_free)
                    .unwrap_or(DEFAULT_WATCHER_PORT);
        }
        let _ = fsutil::atomic_write_json(&paths.app_state_file(), &persisted);

        let log_path = paths.logs.to_string_lossy().into_owned();
        let setup = if persisted.setup_completed {
            SetupState::ready()
        } else {
            SetupState::initial()
        };
        let app_version = app.package_info().version.to_string();
        Ok(Arc::new(Core {
            app,
            app_version,
            settings: RwLock::new(settings),
            persisted: Mutex::new(persisted),
            runtime: RwLock::new(RuntimeStatus {
                kind: RuntimeKind::None,
                state: RuntimeState::Starting,
                checks: Vec::new(),
                log_path,
            }),
            cli: RwLock::new(None),
            gpu: RwLock::new(GpuStatus::cpu()),
            setup: RwLock::new(setup),
            watcher_status: RwLock::new(None),
            library: RwLock::new(Vec::new()),
            library_loaded_at: Mutex::new(None),
            rows: RwLock::new(Vec::new()),
            schema: RwLock::new(None),
            local_entries: RwLock::new(Vec::new()),
            import_progress: RwLock::new(ImportProgress::idle()),
            move_progress: RwLock::new(ImportProgress::idle()),
            candidates: RwLock::new(Vec::new()),
            service_problems: RwLock::new(Vec::new()),
            update_problems: RwLock::new(Vec::new()),
            service_failures: Mutex::new(HashMap::new()),
            notified: Mutex::new(HashSet::new()),
            seen_recent: Mutex::new(None),
            seen_problems: Mutex::new(None),
            checked_chapters: Mutex::new(HashMap::new()),
            long_op: Mutex::new(()),
            overview_dirty: AtomicBool::new(true),
            watchdog_kick: Notify::new(),
            refresh_kick: Notify::new(),
            cancel_copy: AtomicBool::new(false),
            window_visible: AtomicBool::new(false),
            exiting: AtomicBool::new(false),
            started: AtomicBool::new(false),
            settings_backup_before_migration: backup,
            paths,
        }))
    }

    // ------------------------------------------------------------- persistence

    pub async fn update_persisted(&self, f: impl FnOnce(&mut Persisted)) {
        let mut p = self.persisted.lock().await;
        f(&mut p);
        if let Err(e) = fsutil::atomic_write_json(&self.paths.app_state_file(), &*p) {
            tracing::warn!(%e, "could not save app state");
        }
    }

    pub async fn reader_info(&self) -> settings::ReaderInfo {
        let p = self.persisted.lock().await;
        settings::ReaderInfo {
            version: p.reader_version.clone(),
            checked_at: p.updates_checked_at.clone(),
        }
    }

    pub async fn library_dir(&self) -> PathBuf {
        PathBuf::from(&self.settings.read().await.advanced.library_dir)
    }

    pub async fn watcher(&self) -> WatcherClient {
        WatcherClient::new(self.persisted.lock().await.watcher_port)
    }

    pub async fn suwayomi(&self) -> Suwayomi {
        Suwayomi::new(self.settings.read().await.advanced.reader_port)
    }

    pub async fn reader_url(&self) -> String {
        format!(
            "http://localhost:{}",
            self.settings.read().await.advanced.reader_port
        )
    }

    /// Reader page of a series: its translated copy when there is one, else the original.
    /// Never fails; every fallback is logged.
    pub async fn series_reader_url(&self, series_id: i64) -> String {
        let base = self.reader_url().await;
        let page = |id: i64| format!("{base}/manga/{id}");
        let row = self
            .rows
            .read()
            .await
            .iter()
            .find(|r| r.id == series_id)
            .map(|r| (r.title.clone(), r.chapters_translated));
        let Some((title, translated)) = row else {
            tracing::warn!(series_id, "series not in the list; opening it by id");
            return page(series_id);
        };
        if translated == 0 {
            tracing::info!(series_id, "nothing translated yet; opening the original");
            return page(series_id);
        }
        let resolve =
            |local: &[LocalEntry]| series::reader_manga_id(series_id, &title, translated, local);
        if let (id, true) = resolve(&self.local_entries.read().await) {
            return page(id);
        }
        // Not cached: re-read the Local source, then list it so new folders get an id.
        let client = self.suwayomi().await;
        for list_first in [false, true] {
            if list_first {
                if let Err(e) = client.list_local_source().await {
                    tracing::warn!(%e, "could not list the Local source");
                }
            }
            match client.local_entries().await {
                Ok(local) => {
                    let found = resolve(&local);
                    *self.local_entries.write().await = local;
                    if let (id, true) = found {
                        return page(id);
                    }
                }
                Err(e) => tracing::warn!(%e, "could not read the Local source"),
            }
        }
        tracing::warn!(series_id, %title, "translated copy not found in the reader; opening the original");
        page(series_id)
    }

    pub async fn cli(&self) -> Option<DockerCli> {
        *self.cli.read().await
    }

    pub async fn require_cli(&self) -> AppResult<DockerCli> {
        self.cli().await.ok_or_else(|| {
            AppError::new(
                crate::error::ErrorCode::RuntimeStopped,
                "Docker isn't running, so translation is paused.",
            )
        })
    }

    /// Image references the stack should run: install.json's when present (this keeps a
    /// rolled-back stack on its old images), otherwise this version's.
    pub async fn active_images(&self) -> BTreeMap<String, String> {
        match install_state::load(&self.paths.install_file()) {
            Ok(Some(info)) => info.image_tags,
            _ => compose::image_tags(
                &self.app_version,
                self.settings.read().await.reader_channel(),
            ),
        }
    }

    // ------------------------------------------------------------- events

    pub fn mark_dirty(&self) {
        self.overview_dirty.store(true, Ordering::Relaxed);
    }

    pub async fn set_setup(&self, f: impl FnOnce(&mut SetupState)) {
        let snapshot = {
            let mut s = self.setup.write().await;
            f(&mut s);
            s.clone()
        };
        let _ = self.app.emit("setup-progress", &snapshot);
        self.mark_dirty();
    }

    pub async fn overview(&self) -> Overview {
        let setup = self.setup.read().await.clone();
        let runtime = self.runtime.read().await.clone();
        let gpu = self.gpu.read().await.clone();
        let w = self.watcher_status.read().await.clone();
        let library = self.library.read().await;
        let ids = series::title_to_id(&library);
        drop(library);
        let mut problems = w
            .as_ref()
            .map(|w| series::problems(w, &ids))
            .unwrap_or_default();
        problems.extend(self.service_problems.read().await.iter().cloned());
        problems.extend(self.update_problems.read().await.iter().cloned());
        let now = self.now_status(&runtime, &setup, w.as_ref(), &ids).await;
        Overview {
            setup,
            runtime,
            gpu,
            now,
            up_next: w
                .as_ref()
                .map(|w| series::queue_summary(w, &ids))
                .unwrap_or_default(),
            problems,
            recent: w
                .as_ref()
                .map(|w| series::recent_groups(w, &ids))
                .unwrap_or_default(),
            reader_url: self.reader_url().await,
            app_version: self.app_version.clone(),
        }
    }

    async fn now_status(
        &self,
        runtime: &RuntimeStatus,
        setup: &SetupState,
        w: Option<&WatcherStatus>,
        ids: &HashMap<String, i64>,
    ) -> NowStatus {
        if runtime.state != RuntimeState::Running && setup.phase == SetupPhase::Ready {
            return NowStatus {
                state: NowState::PausedRuntime,
                message: None,
                current: None,
            };
        }
        let Some(w) = w else {
            let state =
                if setup.phase == SetupPhase::Ready && runtime.state == RuntimeState::Running {
                    NowStatus {
                        state: NowState::Error,
                        message: Some(
                            "Translation isn't responding. Biboo is trying to fix it.".into(),
                        ),
                        current: None,
                    }
                } else {
                    NowStatus {
                        state: NowState::Idle,
                        message: None,
                        current: None,
                    }
                };
            return state;
        };
        let current = w.current.as_ref().map(|c| CurrentWork {
            series_id: ids.get(&c.series).copied().unwrap_or(0),
            series: c.series.clone(),
            chapter: c.chapter.clone(),
            page: c.page,
            pages: c.pages,
            started_at: c.started_at.clone(),
        });
        let disk = self.persisted.lock().await.paused_for_disk;
        match w.state {
            WatcherState::Paused => NowStatus {
                state: NowState::Paused,
                message: disk.then(|| "Your disk is almost full, so translation is paused.".into()),
                current,
            },
            WatcherState::Translating => NowStatus {
                state: NowState::Translating,
                message: None,
                current,
            },
            WatcherState::Error => NowStatus {
                state: NowState::Error,
                message: Some("The translator isn't responding. Biboo is trying to fix it.".into()),
                current: None,
            },
            WatcherState::Idle => NowStatus {
                state: NowState::Idle,
                message: None,
                current: None,
            },
        }
    }

    /// Emits `overview-changed` at most once a second when something changed.
    pub fn spawn_overview_emitter(self: &Arc<Self>) {
        let core = self.clone();
        tauri::async_runtime::spawn(async move {
            let mut last: Option<Overview> = None;
            loop {
                tokio::time::sleep(Duration::from_millis(1000)).await;
                if !core.overview_dirty.swap(false, Ordering::Relaxed) {
                    continue;
                }
                let o = core.overview().await;
                if last.as_ref() != Some(&o) {
                    crate::tray::update(&core.app, &o, core.persisted.lock().await.user_paused);
                    let _ = core.app.emit("overview-changed", &o);
                    last = Some(o);
                }
            }
        });
    }

    // ------------------------------------------------------------- status polling

    pub fn spawn_status_poller(self: &Arc<Self>) {
        let core = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                core.refresh_status().await;
                let wait = if core.window_visible.load(Ordering::Relaxed) {
                    3
                } else {
                    15
                };
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                    _ = core.refresh_kick.notified() => {}
                }
            }
        });
    }

    pub async fn refresh_status(&self) {
        let ready = self.setup.read().await.phase == SetupPhase::Ready;
        if !ready || self.cli().await.is_none() {
            if self.watcher_status.write().await.take().is_some() {
                self.mark_dirty();
            }
            return;
        }
        let client = self.watcher().await;
        let status = client.status().await.ok();
        if let Some(s) = &status {
            self.notify_changes(s).await;
            // Pauses are not persisted by the watcher; re-apply ours after a restart.
            let p = self.persisted.lock().await.clone();
            if p.paused_for_update && !self.exiting.load(Ordering::Relaxed) {
                // Paused by the previous version right before it was replaced.
                if !(p.user_paused || p.paused_for_disk) {
                    let _ = client.resume().await;
                }
                self.update_persisted(|p| p.paused_for_update = false).await;
            } else if (p.user_paused || p.paused_for_disk) && s.state != WatcherState::Paused {
                let _ = client.pause().await;
            }
        }
        let changed = *self.watcher_status.read().await != status;
        if changed {
            *self.watcher_status.write().await = status;
            self.mark_dirty();
        }
        let stale = self
            .library_loaded_at
            .lock()
            .await
            .is_none_or(|t| t.elapsed() > Duration::from_secs(30));
        if stale || changed {
            if stale {
                self.reload_library().await;
            }
            self.rebuild_rows().await;
        }
    }

    pub async fn reload_library(&self) {
        let client = self.suwayomi().await;
        if self.schema.read().await.is_none() {
            match client.introspect().await {
                Ok(s) => *self.schema.write().await = Some(s),
                Err(e) => {
                    tracing::debug!(%e, "suwayomi schema not available yet");
                    return;
                }
            }
        }
        let schema = self.schema.read().await.clone().unwrap_or_default();
        match client.library(&schema).await {
            Ok(lib) => {
                *self.library.write().await = lib;
                *self.library_loaded_at.lock().await = Some(Instant::now());
            }
            Err(e) => tracing::debug!(%e, "could not read the library"),
        }
    }

    pub async fn rebuild_rows(&self) {
        let library = self.library.read().await.clone();
        let local = self.library_dir().await.join("local");
        let translated =
            tokio::task::spawn_blocking(move || crate::pages::translated_counts(&local))
                .await
                .unwrap_or_default();
        let rules = watcher::load_rules(&self.paths.watcher_settings());
        let w = self.watcher_status.read().await.clone();
        let rows = series::build_rows(&series::BuildInput {
            library: &library,
            translated: &translated,
            watcher: w.as_ref(),
            rules: &rules,
            tag: compose::AUTO_TRANSLATE_TAG,
        });
        let changed = {
            let old = self.rows.read().await;
            series::changed_ids(&old, &rows)
        };
        *self.rows.write().await = rows;
        if !changed.is_empty() {
            let _ = self
                .app
                .emit("series-changed", SeriesChanged { ids: changed });
        }
    }

    async fn notify_changes(&self, s: &WatcherStatus) {
        let notify_ready = self.settings.read().await.notify_chapter_translated;
        let ids: HashSet<String> = s.recent.iter().map(|r| r.id.clone()).collect();
        let mut seen = self.seen_recent.lock().await;
        if let Some(prev) = seen.as_ref() {
            if notify_ready {
                for r in s.recent.iter().filter(|r| !prev.contains(&r.id)).take(3) {
                    crate::notify::show(
                        &self.app,
                        &format!("{} is ready", r.chapter),
                        &format!("{} was translated.", r.series),
                        crate::notify::home(),
                    );
                }
            }
        }
        *seen = Some(ids);
        drop(seen);

        let problems: HashSet<String> = s
            .failures
            .iter()
            .filter(|f| f.is_problem())
            .map(|f| f.id.clone())
            .collect();
        let mut seen = self.seen_problems.lock().await;
        if let Some(prev) = seen.as_ref() {
            for f in s
                .failures
                .iter()
                .filter(|f| f.is_problem() && !prev.contains(&f.id))
            {
                crate::notify::show(
                    &self.app,
                    &format!("{} couldn't be translated", f.chapter),
                    &format!(
                        "{}: Biboo tried {} times. Open Biboo to try again.",
                        f.series, f.attempts
                    ),
                    crate::notify::problems(),
                );
            }
        }
        *seen = Some(problems);
    }

    /// Shows a notification once per key until `clear_notified` is called for it.
    pub async fn notify_once(&self, key: &str, title: &str, body: &str, target: Navigate) {
        if self.notified.lock().await.insert(key.to_string()) {
            crate::notify::show(&self.app, title, body, target);
        }
    }

    pub async fn clear_notified(&self, key: &str) {
        self.notified.lock().await.remove(key);
    }

    pub fn resource_stack_dir(&self) -> PathBuf {
        self.app
            .path()
            .resource_dir()
            .unwrap_or_else(|_| {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|p| p.to_path_buf()))
                    .unwrap_or_default()
            })
            .join("resources")
            .join("stack")
    }
}

fn initial_settings(mut s: Settings, paths: &AppPaths) -> Settings {
    s.advanced.library_dir = paths.default_library().to_string_lossy().into_owned();
    let none = HashSet::new();
    s.advanced.reader_port =
        ports::pick_free_port(settings::DEFAULT_READER_PORT, &none, &ports::is_port_free)
            .unwrap_or(settings::DEFAULT_READER_PORT);
    let taken: HashSet<u16> = [s.advanced.reader_port].into_iter().collect();
    s.advanced.translator_port = ports::pick_free_port(
        settings::DEFAULT_TRANSLATOR_PORT,
        &taken,
        &ports::is_port_free,
    )
    .unwrap_or(settings::DEFAULT_TRANSLATOR_PORT);
    s.target_language =
        settings::default_target_language(s.advanced.translator, windows_locale().as_deref());
    s
}

#[cfg(windows)]
fn windows_locale() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
                              // SAFETY: the buffer is valid for its length.
    let n = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    (n > 1).then(|| String::from_utf16_lossy(&buf[..(n as usize - 1)]))
}

#[cfg(not(windows))]
fn windows_locale() -> Option<String> {
    std::env::var("LANG").ok()
}
