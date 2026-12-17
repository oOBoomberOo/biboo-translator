//! The stack and its configuration, without Tauri: settings, app state, the Docker
//! runtime, generated files, images and containers. The app (`Core`) wraps it; the
//! installer's headless `--provision` run uses it on its own, with no window or WebView.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};

use crate::compose;
use crate::error::{AppError, AppResult};
use crate::fsutil;
use crate::gpu::GpuVerification;
use crate::install_state;
use crate::paths::AppPaths;
use crate::ports;
use crate::runtime::DockerCli;
use crate::settings::{self, Settings};
use crate::suwayomi::{Schema, Suwayomi};
use crate::types::*;
use crate::watcher::WatcherClient;

/// Internal state in `state\app-state.json` (not user settings).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct Persisted {
    pub watcher_port: u16,
    pub gpu_verification: Option<GpuVerification>,
    pub declined_imports: Vec<String>,
    pub imported: Vec<String>,
    pub manual_imports: Vec<String>,
    pub paused_for_update: bool,
    pub paused_for_disk: bool,
    pub user_paused: bool,
    pub gpu_fallback_notified: bool,
    /// Suwayomi release the stack runs, and when Biboo last looked for a newer one.
    pub reader_version: Option<String>,
    pub updates_checked_at: Option<String>,
    /// Newest Suwayomi release that has opened this library's database: the reader is
    /// never switched to an older one (the database only migrates forward).
    pub reader_db_release: Option<String>,
    /// The imported setup's Suwayomi environment (extension repositories, TZ, ...) has
    /// been carried into server.conf. Installs that imported before this existed get it
    /// once, when the installer (or Repair) provisions the stack.
    pub import_settings_carried: bool,
    /// Release of the user's own Suwayomi, when Biboo uses one (never Biboo's database).
    pub external_reader_version: Option<String>,
}

pub const DEFAULT_WATCHER_PORT: u16 = 4590;

/// Where setup progress goes: the window (`setup-progress`) or the installer's log.
pub trait Sink: Send + Sync {
    fn setup_changed(&self, state: &SetupState);
    /// Whether stopping is safe right now (the installer's Cancel button).
    fn cancel_allowed(&self, _allowed: bool) {}
}

/// No progress output (tests, tools).
pub struct NoSink;

impl Sink for NoSink {
    fn setup_changed(&self, _state: &SetupState) {}
}

pub struct Engine {
    pub paths: AppPaths,
    pub app_version: String,
    /// Build contexts (`translator\`, `biboo\`) read for hashing and building.
    pub resources: PathBuf,
    /// The same contexts where the installed app keeps them; the compose file names these
    /// once provisioning is committed (the installer builds from its temp folder).
    pub installed_resources: PathBuf,
    pub settings: RwLock<Settings>,
    pub persisted: Mutex<Persisted>,
    pub runtime: Arc<RwLock<RuntimeStatus>>,
    pub cli: RwLock<Option<DockerCli>>,
    pub gpu: RwLock<GpuStatus>,
    pub setup: RwLock<SetupState>,
    pub schema: RwLock<Option<Schema>>,
    /// Login state with the reader (the user's own Suwayomi may need one).
    pub reader_session: crate::suwayomi::SharedSession,
    /// What the last check of the user's own Suwayomi found (`external_reader`).
    pub reader_problems: RwLock<Vec<Problem>>,
    /// Keys of notifications already shown (the app shows them; cleared here).
    pub notified: Mutex<HashSet<String>>,
    pub overview_dirty: Arc<AtomicBool>,
    pub settings_backup_before_migration: Option<PathBuf>,
    /// Stops a provisioning run (the installer's Cancel; reusable for Repair).
    pub cancel: crate::cancel::Cancel,
    sink: Box<dyn Sink>,
}

impl Engine {
    /// Loads (and on first use creates) settings and app state. Writes to Biboo's data
    /// folder, so it is only used once a run is allowed to change things.
    pub fn new(
        paths: AppPaths,
        app_version: String,
        resources: PathBuf,
        installed_resources: PathBuf,
        sink: Box<dyn Sink>,
    ) -> AppResult<Engine> {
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
        Ok(Engine {
            app_version,
            resources,
            installed_resources,
            settings: RwLock::new(settings),
            persisted: Mutex::new(persisted),
            runtime: Arc::new(RwLock::new(RuntimeStatus {
                kind: RuntimeKind::None,
                state: RuntimeState::Starting,
                checks: Vec::new(),
                log_path,
            })),
            cli: RwLock::new(None),
            gpu: RwLock::new(GpuStatus::cpu()),
            setup: RwLock::new(SetupState::ready()),
            schema: RwLock::new(None),
            reader_session: Default::default(),
            reader_problems: RwLock::new(Vec::new()),
            notified: Mutex::new(HashSet::new()),
            overview_dirty: Arc::new(AtomicBool::new(true)),
            settings_backup_before_migration: backup,
            cancel: crate::cancel::Cancel::new(),
            sink,
            paths,
        })
    }

    // ------------------------------------------------------------- state

    pub async fn update_persisted(&self, f: impl FnOnce(&mut Persisted)) {
        let mut p = self.persisted.lock().await;
        f(&mut p);
        if let Err(e) = fsutil::atomic_write_json(&self.paths.app_state_file(), &*p) {
            tracing::warn!(%e, "could not save app state");
        }
    }

    pub async fn reader_info(&self) -> settings::ReaderInfo {
        let external = self.external_reader().await;
        let p = self.persisted.lock().await;
        settings::ReaderInfo {
            version: if external {
                p.external_reader_version.clone()
            } else {
                p.reader_version.clone()
            },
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
        let s = self.settings.read().await;
        if !s.uses_external_reader() {
            return Suwayomi::new(s.advanced.reader_port);
        }
        let e = &s.advanced.external_reader;
        let base = settings::normalise_reader_url(&e.url).unwrap_or_else(|_| e.url.clone());
        let credentials = (!e.username.trim().is_empty()).then(|| crate::suwayomi::Credentials {
            username: e.username.trim().to_string(),
            password: e.password.clone(),
        });
        Suwayomi::at(base, credentials, self.reader_session.clone(), true)
    }

    /// Biboo runs the user's own Suwayomi instead of its own.
    pub async fn external_reader(&self) -> bool {
        self.settings.read().await.uses_external_reader()
    }

    pub async fn reader_url(&self) -> String {
        let s = self.settings.read().await;
        if s.uses_external_reader() {
            let url = &s.advanced.external_reader.url;
            return settings::normalise_reader_url(url).unwrap_or_else(|_| url.clone());
        }
        format!("http://localhost:{}", s.advanced.reader_port)
    }

    /// The local source on this PC; `None` when it is in a Docker volume.
    pub async fn local_folder(&self) -> Option<PathBuf> {
        self.reader_folders().await.1.host_folder()
    }

    /// `<downloads>/mangas` on this PC; `None` when it is in a Docker volume.
    pub async fn downloads_mangas(&self) -> Option<PathBuf> {
        self.reader_folders()
            .await
            .0
            .host_folder()
            .map(|d| d.join("mangas"))
    }

    /// Where the watcher finds downloads and writes translations, as Docker mounts them.
    pub async fn reader_folders(&self) -> (settings::Location, settings::Location) {
        let s = self.settings.read().await;
        if s.uses_external_reader() {
            let e = &s.advanced.external_reader;
            return (e.downloads.clone(), e.local.clone());
        }
        let lib = std::path::Path::new(&s.advanced.library_dir);
        (
            settings::Location::folder(lib.join("downloads").to_string_lossy()),
            settings::Location::folder(lib.join("local").to_string_lossy()),
        )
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

    /// Image references of the provisioned stack (install.json).
    pub async fn installed_images(&self) -> AppResult<BTreeMap<String, String>> {
        match install_state::load(&self.paths.install_file())? {
            Some(info) => Ok(info.image_tags),
            None => Err(not_set_up()),
        }
    }

    /// Image references the stack runs. Runtime callers only run on a provisioned stack;
    /// without a record (cannot happen there) this version's images are named.
    pub async fn active_images(&self) -> BTreeMap<String, String> {
        match self.installed_images().await {
            Ok(images) => images,
            Err(_) => compose::image_tags(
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
        self.sink.setup_changed(&snapshot);
        self.mark_dirty();
    }

    pub fn allow_cancel(&self, allowed: bool) {
        self.sink.cancel_allowed(allowed);
    }

    pub async fn clear_notified(&self, key: &str) {
        self.notified.lock().await.remove(key);
    }

    /// Writes an old setup's Suwayomi environment into `<library>/server.conf` and takes
    /// its TZ. The reader must be stopped (it rewrites server.conf).
    pub async fn carry_reader_settings(
        &self,
        env: &crate::suwayomi_conf::Env,
        library: &std::path::Path,
    ) -> AppResult<()> {
        let (e, l) = (env.clone(), library.to_path_buf());
        let written =
            tokio::task::spawn_blocking(move || crate::suwayomi_conf::apply_to_file(&l, &e))
                .await
                .map_err(|e| AppError::internal(e.to_string()))?
                .map_err(|e| AppError::io("writing the reader's settings", e))?;
        let tz = env
            .get("TZ")
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        if let Some(tz) = &tz {
            let mut s = self.settings.write().await;
            if s.advanced.time_zone.as_deref() != Some(tz.as_str()) {
                s.advanced.time_zone = Some(tz.clone());
                settings::save(&self.paths.settings_file(), &s)?;
            }
        }
        tracing::info!(target: "setup", ?written, time_zone = ?tz, "carried the old setup's reader settings over");
        self.update_persisted(|p| p.import_settings_carried = true)
            .await;
        Ok(())
    }
}

/// The app has no provisioned stack: only the installer (or Repair) sets one up.
pub fn not_set_up() -> AppError {
    AppError::new(
        crate::error::ErrorCode::NotSetUp,
        "Biboo isn't set up on this PC. Run the installer again.",
    )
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
