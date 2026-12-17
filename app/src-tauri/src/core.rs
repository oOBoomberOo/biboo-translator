//! Shared backend state and the status/overview pipeline.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Mutex, Notify, RwLock};

use crate::compose;
use crate::engine::{Engine, Sink};
use crate::error::AppResult;
use crate::import::FoundSetup;
use crate::paths::AppPaths;
use crate::series;
use crate::suwayomi::{LibraryManga, LocalEntry};
use crate::types::*;
use crate::watcher::{self, WatcherState, WatcherStatus};

pub use crate::engine::{Persisted, DEFAULT_WATCHER_PORT};

/// Setup progress for the window.
struct AppSink(AppHandle);

impl Sink for AppSink {
    fn setup_changed(&self, state: &SetupState) {
        let _ = self.0.emit("setup-progress", state);
    }
}

/// The running app: the engine plus what only the app has (window events, notifications,
/// status polling, the library view, long-operation coordination).
pub struct Core {
    pub app: AppHandle,
    pub engine: Arc<Engine>,
    pub watcher_status: RwLock<Option<WatcherStatus>>,
    pub library: RwLock<Vec<LibraryManga>>,
    pub library_loaded_at: Mutex<Option<Instant>>,
    pub rows: RwLock<Vec<SeriesRow>>,
    /// Local-source manga (translated copies), refreshed when a series isn't found.
    pub local_entries: RwLock<Vec<LocalEntry>>,
    pub import_progress: RwLock<ImportProgress>,
    pub move_progress: RwLock<ImportProgress>,
    pub candidates: RwLock<Vec<(ImportCandidate, FoundSetup)>>,
    pub service_problems: RwLock<Vec<Problem>>,
    /// A reader/FlareSolverr update whose rollback failed (`update:<service>`).
    pub update_problems: RwLock<Vec<Problem>>,
    pub service_failures: Mutex<HashMap<String, u32>>,
    pub seen_recent: Mutex<Option<HashSet<String>>>,
    pub seen_problems: Mutex<Option<HashSet<String>>>,
    pub checked_chapters: Mutex<HashMap<PathBuf, SystemTime>>,
    /// Held by long operations (start, repair, import, library move, reader updates).
    pub long_op: Mutex<()>,
    pub watchdog_kick: Notify,
    pub refresh_kick: Notify,
    pub cancel_copy: AtomicBool,
    pub window_visible: AtomicBool,
    /// Set right before this process hands over to an installer.
    pub exiting: AtomicBool,
    /// Set once the start (bringing up the provisioned stack) has finished.
    pub started: AtomicBool,
    /// Rate limit of `log_window_error`.
    pub window_errors: std::sync::Mutex<crate::window_log::Limiter>,
    /// Held while an error report is written (one at a time).
    pub report_lock: Mutex<()>,
}

impl std::ops::Deref for Core {
    type Target = Engine;
    fn deref(&self) -> &Engine {
        &self.engine
    }
}

pub type CoreRef = Arc<Core>;

/// Where the installed app keeps the stack's build contexts.
pub fn installed_resources(app: &AppHandle) -> PathBuf {
    app.path()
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

impl Core {
    pub fn new(app: AppHandle, paths: AppPaths) -> AppResult<CoreRef> {
        let resources = installed_resources(&app);
        let engine = Engine::new(
            paths,
            app.package_info().version.to_string(),
            resources.clone(),
            resources,
            Box::new(AppSink(app.clone())),
        )?;
        let core = Arc::new(Core {
            app,
            engine: Arc::new(engine),
            watcher_status: RwLock::new(None),
            library: RwLock::new(Vec::new()),
            library_loaded_at: Mutex::new(None),
            rows: RwLock::new(Vec::new()),
            local_entries: RwLock::new(Vec::new()),
            import_progress: RwLock::new(ImportProgress::idle()),
            move_progress: RwLock::new(ImportProgress::idle()),
            candidates: RwLock::new(Vec::new()),
            service_problems: RwLock::new(Vec::new()),
            update_problems: RwLock::new(Vec::new()),
            service_failures: Mutex::new(HashMap::new()),
            seen_recent: Mutex::new(None),
            seen_problems: Mutex::new(None),
            checked_chapters: Mutex::new(HashMap::new()),
            long_op: Mutex::new(()),
            watchdog_kick: Notify::new(),
            refresh_kick: Notify::new(),
            cancel_copy: AtomicBool::new(false),
            window_visible: AtomicBool::new(false),
            exiting: AtomicBool::new(false),
            started: AtomicBool::new(false),
            window_errors: std::sync::Mutex::new(Default::default()),
            report_lock: Mutex::new(()),
        });
        let initial = core.initial_setup();
        // No await needed: nobody else holds the lock yet.
        if let Ok(mut s) = core.engine.setup.try_write() {
            *s = initial;
        }
        Ok(core)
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

    /// Writes an error report to the Desktop and shows it in Explorer.
    pub async fn save_error_report(&self) -> AppResult<PathBuf> {
        let _one_at_a_time = self
            .report_lock
            .try_lock()
            .map_err(|_| crate::error::AppError::busy())?;
        let view = crate::report::AppView {
            setup: self.setup.read().await.clone(),
            problems: self.overview().await.problems,
            gpu: self.gpu.read().await.clone(),
            runtime: self.runtime.read().await.clone(),
            cli: self.cli().await,
        };
        let path = crate::report::save(&self.paths, "app", Some(view)).await?;
        use tauri_plugin_opener::OpenerExt;
        if let Err(e) = self.app.opener().reveal_item_in_dir(&path) {
            tracing::warn!(%e, path = %path.display(), "could not show the report in Explorer");
        }
        Ok(path)
    }

    // ------------------------------------------------------------- events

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
        problems.extend(self.reader_problems.read().await.iter().cloned());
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
                fix_in_settings: false,
            };
        }
        let Some(w) = w else {
            // The watcher can't start without the user's Suwayomi folders.
            if setup.phase == SetupPhase::Ready {
                if let Some(p) = self
                    .reader_problems
                    .read()
                    .await
                    .iter()
                    .find(|p| p.id == crate::external_reader::FOLDERS_PROBLEM_ID)
                {
                    return NowStatus {
                        state: NowState::Error,
                        message: Some(p.message.clone()),
                        current: None,
                        fix_in_settings: true,
                    };
                }
            }
            let state =
                if setup.phase == SetupPhase::Ready && runtime.state == RuntimeState::Running {
                    NowStatus {
                        state: NowState::Error,
                        message: Some(
                            "Translation isn't responding. Biboo is trying to fix it.".into(),
                        ),
                        current: None,
                        fix_in_settings: false,
                    }
                } else {
                    NowStatus {
                        state: NowState::Idle,
                        message: None,
                        current: None,
                        fix_in_settings: false,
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
                fix_in_settings: false,
            },
            WatcherState::Translating => NowStatus {
                state: NowState::Translating,
                message: None,
                current,
                fix_in_settings: false,
            },
            WatcherState::Error => NowStatus {
                state: NowState::Error,
                message: Some("The translator isn't responding. Biboo is trying to fix it.".into()),
                current: None,
                fix_in_settings: false,
            },
            WatcherState::Idle => NowStatus {
                state: NowState::Idle,
                message: None,
                current: None,
                fix_in_settings: false,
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
        let translated = match self.local_folder().await {
            Some(local) => {
                tokio::task::spawn_blocking(move || crate::pages::translated_counts(&local))
                    .await
                    .unwrap_or_default()
            }
            // In a Docker volume: only the watcher can look inside.
            None => match self.watcher().await.translated().await {
                Ok(t) => t,
                Err(e) => {
                    tracing::debug!(error = ?e, "translated counts unavailable");
                    Default::default()
                }
            },
        };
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
}
