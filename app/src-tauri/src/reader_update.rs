//! Keeps the reader (Suwayomi) and FlareSolverr on their release channels instead of a
//! digest fixed at build time. The translator and watcher images stay tied to Biboo
//! releases.
//!
//! A check pulls the channel tag; when the pulled image differs from the one the stack
//! runs, the service is recreated on it. For the reader the database is backed up first
//! and restored, together with the old image, when the new one fails its health check.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::core::Core;
use crate::error::{AppError, AppResult};
use crate::fsutil;
use crate::install_state;
use crate::runtime::DockerCli;
use crate::types::{Problem, SetupPhase};
use crate::watcher::WatcherState;

pub const SUWAYOMI_REPO: &str = "ghcr.io/suwayomi/suwayomi-server";
pub const FLARESOLVERR_CHANNEL: &str = "ghcr.io/flaresolverr/flaresolverr:latest";
/// Local tags that keep the previous image of each service until the next update.
pub const ROLLBACK_REPO: &str = "biboo-desktop-rollback";
/// Reader database backups kept in `state\backups` (`reader-<version>-<time>`).
pub const KEEP_READER_BACKUPS: usize = 2;
pub const UPDATED_SERVICES: [&str; 2] = ["suwayomi", "flaresolverr"];

/// Every install and every import follows preview unless the user picks stable: stable
/// is far behind (v2.4.2373 cannot read a database v2.4.2512 already migrated).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum ReaderChannel {
    Stable,
    #[default]
    Preview,
}

impl ReaderChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            ReaderChannel::Stable => "stable",
            ReaderChannel::Preview => "preview",
        }
    }
}

/// The moving tag a service follows.
pub fn channel_image(service: &str, channel: ReaderChannel) -> Option<String> {
    match service {
        "suwayomi" => Some(format!("{SUWAYOMI_REPO}:{}", channel.as_str())),
        "flaresolverr" => Some(FLARESOLVERR_CHANNEL.to_string()),
        _ => None,
    }
}

/// A Suwayomi database only migrates forward: a server older than the newest one that
/// has opened it cannot read it. `db_release` is that newest release; `candidate` the
/// release of the image we would switch to (`tachidesk.release_tag`). An unknown
/// candidate is treated as older.
pub fn is_downgrade(db_release: Option<&str>, candidate: Option<&str>) -> bool {
    let Some(db) = db_release.and_then(crate::import::parse_suwayomi_version) else {
        return false;
    };
    match candidate.and_then(crate::import::parse_suwayomi_version) {
        Some(c) => c < db,
        None => true,
    }
}

/// The newer of two releases (the one a database has been opened by).
pub fn newest_release(a: Option<&str>, b: &str) -> String {
    match a {
        Some(a) if is_downgrade(Some(a), Some(b)) => a.to_string(),
        _ => b.to_string(),
    }
}

/// Switching to stable goes through the downgrade guard: refused while stable's release is
/// older than the newest Suwayomi that has opened the library's database.
pub fn check_channel_change(
    new: ReaderChannel,
    candidate: Option<&str>,
    db_release: Option<&str>,
) -> AppResult<()> {
    if new == ReaderChannel::Stable && is_downgrade(db_release, candidate) {
        return Err(AppError::invalid(format!(
            "Stable ({}) is older than the reader that last opened your library ({}), so it can't read it yet.",
            candidate.unwrap_or("unknown version"),
            db_release.unwrap_or("?")
        ))
        .with_field("advanced.readerChannel"));
    }
    Ok(())
}

/// After an update the library must still be there: Biboo reads it, and a server on a
/// database it cannot read answers with errors or fewer series.
pub fn library_kept(before: Option<usize>, after: usize) -> Result<(), String> {
    match before {
        Some(b) if after < b => Err(format!(
            "the library has {after} series, {b} before the update"
        )),
        _ => Ok(()),
    }
}

/// A check runs only after start-up has finished (Docker found, the stack repaired or set
/// up: a finished earlier setup reports Ready before any of that happened) and outside
/// other long operations.
pub fn may_check(started: bool, phase: SetupPhase, busy: bool) -> bool {
    started && phase == SetupPhase::Ready && !busy
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateDecision {
    UpToDate,
    Update,
    /// Try again later.
    Defer(&'static str),
}

/// `running` / `pulled` are image ids (`sha256:...`).
pub fn decide_update(running: &str, pulled: &str, mid_chapter: bool, busy: bool) -> UpdateDecision {
    if pulled.is_empty() || running == pulled {
        return UpdateDecision::UpToDate;
    }
    if busy {
        return UpdateDecision::Defer("another long operation is running");
    }
    if mid_chapter {
        return UpdateDecision::Defer("a chapter is being translated");
    }
    UpdateDecision::Update
}

// ------------------------------------------------------------- reader database backup

/// Top-level files and folders of the reader's data folder that make up its state:
/// the H2 database (`database.mv.db` and Suwayomi's own migration copies), `server.conf`
/// and `settings/`. Downloads, translated chapters, caches and logs are not included.
pub fn reader_state_entries(library: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(library) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir {
                name == "settings"
            } else {
                (name.starts_with("database.")
                    && !name.ends_with(".trace.db")
                    && !name.ends_with(".lock.db"))
                    || name == "server.conf"
            }
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

fn copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        std::fs::create_dir_all(dst)?;
        for e in std::fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(src, dst).map(|_| ())
    }
}

/// Copies the reader's state into `dest` (created).
pub fn backup_reader_state(library: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for p in reader_state_entries(library) {
        let name = p.file_name().expect("entry has a name");
        copy_tree(&p, &dest.join(name))?;
    }
    Ok(())
}

/// Puts a backup back: the state entries now in the library are replaced by the backup's
/// (entries the new version created are removed).
pub fn restore_reader_state(backup: &Path, library: &Path) -> std::io::Result<()> {
    if !backup.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "reader backup is missing",
        ));
    }
    for p in reader_state_entries(library) {
        if p.is_dir() {
            std::fs::remove_dir_all(&p)?;
        } else {
            std::fs::remove_file(&p)?;
        }
    }
    for e in std::fs::read_dir(backup)? {
        let e = e?;
        copy_tree(&e.path(), &library.join(e.file_name()))?;
    }
    Ok(())
}

/// Reader backups to delete so that only the newest `keep` remain. Names are
/// `reader-<version>-<YYYYmmdd-HHMMSS>`; other folders are never touched.
pub fn backups_to_prune(names: &[String], keep: usize) -> Vec<String> {
    let stamp = |n: &str| {
        let parts: Vec<&str> = n.rsplitn(3, '-').collect();
        // [time, date, "reader-<version>"]
        (parts.len() == 3).then(|| format!("{}-{}", parts[1], parts[0]))
    };
    let mut ours: Vec<(String, &String)> = names
        .iter()
        .filter(|n| n.starts_with("reader-"))
        .filter_map(|n| stamp(n).map(|s| (s, n)))
        .collect();
    ours.sort();
    let cut = ours.len().saturating_sub(keep);
    ours[..cut].iter().map(|(_, n)| (*n).clone()).collect()
}

// ------------------------------------------------------------- applying an update

/// The side effects of an update, so the order and the rollback are testable.
#[allow(async_fn_in_trait)]
pub trait UpdateOps {
    /// Tags `image` as this service's rollback image.
    async fn keep_rollback(&mut self, service: &str, image: &str) -> AppResult<()>;
    async fn stop(&mut self, service: &str) -> AppResult<()>;
    /// Backs up the reader's database; returns the backup folder.
    async fn backup_reader(&mut self) -> AppResult<PathBuf>;
    async fn restore_reader(&mut self, backup: &Path) -> AppResult<()>;
    /// Recreates the service on `image` (stack files rewritten with it).
    async fn run_on(&mut self, service: &str, image: &str) -> AppResult<()>;
    /// Reader: answers and has every GraphQL field Biboo uses. FlareSolverr: `/health`.
    async fn healthy(&mut self, service: &str) -> Result<(), String>;
    /// Records `image` in install.json.
    async fn commit(&mut self, service: &str, image: &str) -> AppResult<()>;
    async fn prune_reader_backups(&mut self);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    Updated,
    /// Nothing was changed (the old service kept running or was started again).
    NotStarted(String),
    /// The new image failed; the old image (and database) are back.
    RolledBack(String),
    /// The new image failed and so did going back.
    RollbackFailed(String),
}

fn text(e: &AppError) -> String {
    match &e.detail {
        Some(d) => format!("{}: {d}", e.message),
        None => e.message.clone(),
    }
}

pub async fn apply_update(
    ops: &mut impl UpdateOps,
    service: &str,
    old: &str,
    new: &str,
) -> ApplyOutcome {
    let reader = service == "suwayomi";
    if let Err(e) = ops.keep_rollback(service, old).await {
        return ApplyOutcome::NotStarted(format!("keeping the current image: {}", text(&e)));
    }
    if let Err(e) = ops.stop(service).await {
        let _ = ops.run_on(service, old).await;
        return ApplyOutcome::NotStarted(format!("stopping: {}", text(&e)));
    }
    let backup = if reader {
        match ops.backup_reader().await {
            Ok(b) => Some(b),
            Err(e) => {
                let _ = ops.run_on(service, old).await;
                return ApplyOutcome::NotStarted(format!("backing up the database: {}", text(&e)));
            }
        }
    } else {
        None
    };
    let failure = match ops.run_on(service, new).await {
        Err(e) => Some(format!("starting the new version: {}", text(&e))),
        Ok(()) => ops
            .healthy(service)
            .await
            .err()
            .map(|r| format!("health check: {r}")),
    };
    let Some(reason) = failure else {
        if let Err(e) = ops.commit(service, new).await {
            tracing::error!(service, error = ?e, "updated, but install.json could not be written");
        }
        if reader {
            ops.prune_reader_backups().await;
        }
        return ApplyOutcome::Updated;
    };
    // Roll back: old database, old image.
    let back = async {
        let _ = ops.stop(service).await;
        if let Some(b) = &backup {
            ops.restore_reader(b).await.map_err(|e| text(&e))?;
        }
        ops.run_on(service, old).await.map_err(|e| text(&e))?;
        ops.healthy(service).await
    };
    match back.await {
        Ok(()) => ApplyOutcome::RolledBack(reason),
        Err(e) => ApplyOutcome::RollbackFailed(format!("{reason}; going back failed: {e}")),
    }
}

// ------------------------------------------------------------- import

/// Reader for an imported setup: always preview (whatever the source ran), and whether
/// the preview image must be pulled first — when the channel changes or the setup's
/// server is newer than the installed one (its database cannot be opened by an older
/// server).
pub fn import_channel(
    source_version: Option<&str>,
    installed_version: Option<&str>,
    current: ReaderChannel,
) -> (ReaderChannel, bool) {
    let target = ReaderChannel::Preview;
    let too_new =
        installed_version.is_some_and(|v| crate::import::suwayomi_too_new(source_version, v));
    (target, target != current || too_new)
}

// ------------------------------------------------------------- docker helpers

/// Image id (`sha256:...`) of a local image.
pub async fn image_id(cli: DockerCli, image: &str) -> Option<String> {
    match cli
        .run(
            ["image", "inspect", "--format", "{{.Id}}", image],
            Duration::from_secs(30),
        )
        .await
    {
        Ok(o) if o.success() => Some(o.stdout.trim().to_string()).filter(|s| !s.is_empty()),
        _ => None,
    }
}

/// `repo@sha256:...` of a local image pulled from a registry.
pub async fn repo_digest(cli: DockerCli, image: &str) -> Option<String> {
    match cli
        .run(
            [
                "image",
                "inspect",
                "--format",
                "{{index .RepoDigests 0}}",
                image,
            ],
            Duration::from_secs(30),
        )
        .await
    {
        Ok(o) if o.success() => {
            Some(o.stdout.trim().to_string()).filter(|s| s.contains("@sha256:"))
        }
        _ => None,
    }
}

pub async fn pull(cli: DockerCli, image: &str) -> AppResult<()> {
    match cli
        .run(["pull", "--quiet", image], Duration::from_secs(3600))
        .await
    {
        Ok(o) if o.success() => Ok(()),
        Ok(o) => Err(download_error(image, &o.combined())),
        Err(e) => Err(download_error(image, &e.to_string())),
    }
}

fn download_error(image: &str, detail: &str) -> AppError {
    let what = if image.contains("flaresolverr") {
        "Biboo couldn't download FlareSolverr, which the reader uses for some sites."
    } else {
        "Biboo couldn't download the reader."
    };
    AppError::new(crate::error::ErrorCode::Internal, what)
        .with_detail(format!("docker pull {image}: {detail}"))
}

pub async fn release_tag(cli: DockerCli, image: &str) -> Option<String> {
    crate::stack::image_label(cli, image, "tachidesk.release_tag")
        .await
        .filter(|v| !v.is_empty() && v != "<no value>")
}

// ------------------------------------------------------------- Core glue

const RETRY_DEFERRED: Duration = Duration::from_secs(10 * 60);
const CHECK_EVERY: Duration = Duration::from_secs(24 * 3600);

struct CoreOps<'a> {
    core: &'a Arc<Core>,
    cli: DockerCli,
    old_version: String,
    /// Series in the library before the update (None when it couldn't be read).
    library_before: Option<usize>,
}

impl UpdateOps for CoreOps<'_> {
    async fn keep_rollback(&mut self, service: &str, image: &str) -> AppResult<()> {
        crate::stack::tag_image(
            self.cli,
            image,
            &format!("{ROLLBACK_REPO}/{service}:previous"),
        )
        .await
    }

    async fn stop(&mut self, service: &str) -> AppResult<()> {
        self.core.stack().await?.stop(&[service]).await
    }

    async fn backup_reader(&mut self) -> AppResult<PathBuf> {
        let library = self.core.library_dir().await;
        let dest = self.core.paths.backups().join(format!(
            "reader-{}-{}",
            self.old_version,
            chrono::Utc::now().format("%Y%m%d-%H%M%S")
        ));
        let d = dest.clone();
        tokio::task::spawn_blocking(move || backup_reader_state(&library, &d))
            .await
            .map_err(|e| AppError::internal(e.to_string()))?
            .map_err(|e| AppError::io("backing up the reader's database", e))?;
        tracing::info!(target: "setup", backup = %dest.display(), "reader database backed up");
        Ok(dest)
    }

    async fn restore_reader(&mut self, backup: &Path) -> AppResult<()> {
        let library = self.core.library_dir().await;
        let b = backup.to_path_buf();
        tokio::task::spawn_blocking(move || restore_reader_state(&b, &library))
            .await
            .map_err(|e| AppError::internal(e.to_string()))?
            .map_err(|e| AppError::io("restoring the reader's database", e))?;
        tracing::info!(target: "setup", backup = %backup.display(), "reader database restored");
        Ok(())
    }

    async fn run_on(&mut self, service: &str, image: &str) -> AppResult<()> {
        let mut images = self.core.active_images().await;
        images.insert(service.into(), image.into());
        self.core.write_stack_files(&images).await?;
        self.core.stack().await?.up(&[service], false).await
    }

    async fn healthy(&mut self, service: &str) -> Result<(), String> {
        if service == "suwayomi" {
            self.core
                .wait_for_reader(Duration::from_secs(300))
                .await
                .map_err(|e| e.detail.unwrap_or(e.message))?;
            let client = self.core.suwayomi().await;
            let (schema, series) = client.health().await.map_err(|e| text(&e))?;
            library_kept(self.library_before, series)?;
            *self.core.schema.write().await = Some(schema);
            if let Ok(v) = client.version().await {
                self.core.note_reader_release(&v).await;
            }
            return Ok(());
        }
        let stack = self.core.stack().await.map_err(|e| text(&e))?;
        let probe = "import urllib.request;urllib.request.urlopen('http://127.0.0.1:8191/health',timeout=5)";
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match stack
                .compose(
                    &["exec", "-T", service, "python", "-c", probe],
                    Duration::from_secs(30),
                )
                .await
            {
                Ok(_) => return Ok(()),
                Err(e) if Instant::now() > deadline => return Err(text(&e)),
                Err(_) => tokio::time::sleep(Duration::from_secs(5)).await,
            }
        }
    }

    async fn commit(&mut self, service: &str, image: &str) -> AppResult<()> {
        let path = self.core.paths.install_file();
        let Some(mut info) = install_state::load(&path)? else {
            return Ok(());
        };
        info.image_tags.insert(service.into(), image.into());
        install_state::save(&path, &info)
    }

    async fn prune_reader_backups(&mut self) {
        let dir = self.core.paths.backups();
        let names: Vec<String> = fsutil::subdirs(&dir);
        for n in backups_to_prune(&names, KEEP_READER_BACKUPS) {
            if let Err(e) = std::fs::remove_dir_all(dir.join(&n)) {
                tracing::warn!(backup = %n, %e, "could not remove an old reader backup");
            }
        }
    }
}

/// What an import changes about the reader: the channel, and the image to run when it
/// differs from the installed one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReader {
    pub channel: ReaderChannel,
    pub image: Option<String>,
}

impl crate::engine::Engine {
    /// Records the release of a running reader: shown in Advanced, and the newest one is
    /// remembered as the release that has opened this library's database.
    pub async fn note_reader_release(&self, version: &str) {
        if self.external_reader().await {
            // Not Biboo's database: only shown and reported.
            let v = version.to_string();
            self.update_persisted(|p| p.external_reader_version = Some(v))
                .await;
            return;
        }
        if crate::import::parse_suwayomi_version(version).is_none() {
            return;
        }
        self.update_persisted(|p| {
            p.reader_version = Some(version.to_string());
            p.reader_db_release = Some(newest_release(p.reader_db_release.as_deref(), version));
        })
        .await;
    }
}

impl Core {
    /// Decided before anything is copied. Refuses only when even the newest image of the
    /// setup's channel is older than the setup's server.
    pub async fn reader_for_import(
        &self,
        found: &crate::import::FoundSetup,
    ) -> AppResult<ImportReader> {
        let current = self.settings.read().await.reader_channel();
        let cli = self.require_cli().await?;
        let installed = self
            .active_images()
            .await
            .get("suwayomi")
            .cloned()
            .unwrap_or_default();
        let installed_version = release_tag(cli, &installed).await;
        let (channel, pull_first) = import_channel(
            found.suwayomi_version.as_deref(),
            installed_version.as_deref(),
            current,
        );
        if !pull_first {
            return Ok(ImportReader {
                channel,
                image: None,
            });
        }
        let tag = channel_image("suwayomi", channel).expect("reader image");
        pull(cli, &tag).await?;
        let pulled_version = release_tag(cli, &tag).await;
        if pulled_version
            .as_deref()
            .is_some_and(|v| crate::import::suwayomi_too_new(found.suwayomi_version.as_deref(), v))
        {
            return Err(AppError::new(
                crate::error::ErrorCode::Internal,
                "This setup uses a newer version of Suwayomi than Biboo can get right now. Try again later.",
            )
            .with_detail(format!(
                "setup runs Suwayomi {}, the newest {} release is {}",
                found.suwayomi_version.as_deref().unwrap_or("?"),
                channel.as_str(),
                pulled_version.as_deref().unwrap_or("?")
            )));
        }
        let image = repo_digest(cli, &tag).await.unwrap_or(tag);
        tracing::info!(target: "setup", channel = channel.as_str(), %image, "import moves the reader");
        Ok(ImportReader {
            channel,
            image: Some(image),
        })
    }

    /// Preview -> stable: allowed only when stable can read the library's database.
    pub async fn check_stable_allowed(&self) -> AppResult<()> {
        if self.external_reader().await {
            return Ok(());
        }
        let cli = self.require_cli().await?;
        let tag = channel_image("suwayomi", ReaderChannel::Stable).expect("reader image");
        // A failed pull falls back to a local copy; with neither, the release is unknown
        // and the guard refuses.
        if let Err(e) = pull(cli, &tag).await {
            tracing::warn!(target: "setup", error = ?e, "could not pull the stable reader");
        }
        let candidate = release_tag(cli, &tag).await;
        let db = self.persisted.lock().await.reader_db_release.clone();
        check_channel_change(ReaderChannel::Stable, candidate.as_deref(), db.as_deref())
    }

    /// Checks at start-up (once the stack is ready) and every 24 hours; a deferred update
    /// is retried after 10 minutes.
    pub fn spawn_update_checker(self: &Arc<Self>) {
        let core = self.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                loop {
                    let started = core.started.load(std::sync::atomic::Ordering::Relaxed);
                    let phase = core.setup.read().await.phase;
                    let busy = core.long_op.try_lock().is_err();
                    if may_check(started, phase, busy) {
                        break;
                    }
                    tracing::debug!(target: "setup", started, ?phase, busy, "update check waits");
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
                tracing::info!(target: "setup", "checking for reader updates");
                let deferred = core.check_for_updates().await;
                tokio::time::sleep(if deferred {
                    RETRY_DEFERRED
                } else {
                    CHECK_EVERY
                })
                .await;
            }
        });
    }

    /// Pulls each service's channel tag and moves the service to it when it changed.
    /// Returns true when an update had to wait.
    pub async fn check_for_updates(self: &Arc<Self>) -> bool {
        if self.external_reader().await {
            // The user's own Suwayomi is theirs to update; Biboo's reader isn't running.
            tracing::debug!(target: "setup", "own Suwayomi in use; no reader update check");
            return false;
        }
        let Some(cli) = self.cli().await else {
            tracing::info!(target: "setup", "update check waits for Docker");
            return true;
        };
        let channel = self.settings.read().await.reader_channel();
        let mut deferred = false;
        for svc in UPDATED_SERVICES {
            match self.update_service(cli, svc, channel).await {
                Ok(d) => deferred |= d,
                Err(e) => {
                    tracing::warn!(target: "setup", service = svc, error = ?e, "update check failed")
                }
            }
        }
        let version = match self.active_images().await.get("suwayomi") {
            Some(img) => release_tag(cli, img).await,
            None => None,
        };
        self.update_persisted(|p| {
            p.updates_checked_at = Some(fsutil::now_iso());
            if version.is_some() {
                p.reader_version = version;
            }
        })
        .await;
        self.mark_dirty();
        deferred
    }

    async fn update_service(
        self: &Arc<Self>,
        cli: DockerCli,
        svc: &str,
        channel: ReaderChannel,
    ) -> AppResult<bool> {
        let tag = channel_image(svc, channel).expect("updated service");
        pull(cli, &tag).await?;
        let old = self
            .active_images()
            .await
            .get(svc)
            .cloned()
            .unwrap_or_default();
        let running = image_id(cli, &old).await.unwrap_or_default();
        let pulled = image_id(cli, &tag).await.unwrap_or_default();
        let mid_chapter = self
            .watcher_status
            .read()
            .await
            .as_ref()
            .is_some_and(|w| w.current.is_some() && w.state == WatcherState::Translating);
        if svc == "suwayomi" && running != pulled {
            let candidate = release_tag(cli, &tag).await;
            let db = self.persisted.lock().await.reader_db_release.clone();
            if is_downgrade(db.as_deref(), candidate.as_deref()) {
                tracing::warn!(
                    target: "setup",
                    %tag,
                    candidate = candidate.as_deref().unwrap_or("unknown"),
                    database = db.as_deref().unwrap_or("?"),
                    "not switching the reader: that release is older than the one that opened the library; keeping the current image"
                );
                return Ok(false);
            }
        }
        let guard = self.long_op.try_lock();
        match decide_update(&running, &pulled, mid_chapter, guard.is_err()) {
            UpdateDecision::UpToDate => {
                tracing::info!(target: "setup", service = svc, %tag, "up to date");
                return Ok(false);
            }
            UpdateDecision::Defer(why) => {
                tracing::info!(target: "setup", service = svc, why, "update waits");
                return Ok(true);
            }
            UpdateDecision::Update => {}
        }
        let _guard = guard.expect("checked above");
        let new = repo_digest(cli, &tag).await.unwrap_or(tag.clone());
        let old_version = release_tag(cli, &old)
            .await
            .unwrap_or_else(|| "unknown".into());
        tracing::info!(target: "setup", service = svc, from = %old, to = %new, "updating");

        let user_paused = self.persisted.lock().await.user_paused;
        let watcher = self.watcher().await;
        if !user_paused {
            let _ = watcher.pause().await;
        }
        let library_before = if svc == "suwayomi" {
            match self.suwayomi().await.health().await {
                Ok((_, n)) => Some(n),
                Err(e) => {
                    tracing::warn!(target: "setup", error = ?e, "library could not be read before the update");
                    None
                }
            }
        } else {
            None
        };
        let mut ops = CoreOps {
            core: self,
            cli,
            old_version,
            library_before,
        };
        let outcome = apply_update(&mut ops, svc, &old, &new).await;
        if !user_paused {
            let _ = watcher.resume().await;
        }
        let problem_id = format!("update:{svc}");
        self.update_problems
            .write()
            .await
            .retain(|p| p.id != problem_id);
        match &outcome {
            ApplyOutcome::Updated => {
                tracing::info!(target: "setup", service = svc, image = %new, "updated")
            }
            ApplyOutcome::NotStarted(r) => {
                tracing::warn!(target: "setup", service = svc, reason = %r, "update not started")
            }
            ApplyOutcome::RolledBack(r) => {
                tracing::error!(target: "setup", service = svc, reason = %r, "update failed; previous version restored")
            }
            ApplyOutcome::RollbackFailed(r) => {
                tracing::error!(target: "setup", service = svc, reason = %r, "update failed and the previous version could not be restored");
                self.update_problems.write().await.push(Problem {
                    id: problem_id,
                    series_id: 0,
                    series: String::new(),
                    chapter: String::new(),
                    message: "The reader couldn't be updated".into(),
                    detail:
                        "Going back to the previous version didn't work either. Click Repair setup."
                            .into(),
                    attempts: 1,
                    last_attempt_at: fsutil::now_iso(),
                    cover_url: None,
                    fix_in_settings: false,
                });
            }
        }
        *self.library_loaded_at.lock().await = None;
        self.mark_dirty();
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_install_defaults_to_preview() {
        // Fresh installs and settings written before the channel existed.
        assert_eq!(ReaderChannel::default(), ReaderChannel::Preview);
        let s = crate::settings::Settings::default();
        assert_eq!(s.reader_channel(), ReaderChannel::Preview);
        assert_eq!(
            channel_image("suwayomi", ReaderChannel::Preview).as_deref(),
            Some("ghcr.io/suwayomi/suwayomi-server:preview")
        );
        assert_eq!(
            channel_image("flaresolverr", ReaderChannel::Stable).as_deref(),
            Some(FLARESOLVERR_CHANNEL)
        );
        assert_eq!(channel_image("translator", ReaderChannel::Stable), None);
    }

    #[test]
    fn downgrade_guard() {
        // This PC, 2026-12-14: database last opened by v2.4.2512 (preview), stable offers
        // v2.4.2373, which fails with "Column MANGA.IN_LIBRARY not found".
        assert!(is_downgrade(Some("v2.4.2512"), Some("v2.4.2373")));
        assert!(!is_downgrade(Some("v2.4.2512"), Some("v2.4.2512")));
        assert!(!is_downgrade(Some("v2.4.2512"), Some("v2.5.0")));
        // Unknown candidate: refused; nothing recorded yet: allowed.
        assert!(is_downgrade(Some("v2.4.2512"), None));
        assert!(!is_downgrade(None, Some("v2.4.2373")));
        assert_eq!(newest_release(Some("v2.4.2512"), "v2.4.2373"), "v2.4.2512");
        assert_eq!(newest_release(Some("v2.4.2512"), "v2.4.2600"), "v2.4.2600");
        assert_eq!(newest_release(None, "v2.4.2373"), "v2.4.2373");
    }

    #[test]
    fn stable_switch_goes_through_the_guard() {
        let e = check_channel_change(ReaderChannel::Stable, Some("v2.4.2373"), Some("v2.4.2512"))
            .unwrap_err();
        assert_eq!(e.field.as_deref(), Some("advanced.readerChannel"));
        assert!(
            e.message.contains("v2.4.2373") && e.message.contains("v2.4.2512"),
            "{}",
            e.message
        );
        // Once stable has caught up it is allowed.
        check_channel_change(ReaderChannel::Stable, Some("v2.4.2600"), Some("v2.4.2512")).unwrap();
        check_channel_change(ReaderChannel::Preview, Some("v2.4.2373"), Some("v2.4.2512")).unwrap();
    }

    #[test]
    fn imports_go_to_preview() {
        let p = ReaderChannel::Preview;
        let s = ReaderChannel::Stable;
        // From a stable setup, on an install the user had put on stable: preview, pulled.
        assert_eq!(
            import_channel(Some("v2.4.2373"), Some("v2.4.2373"), s),
            (p, true)
        );
        // Already on preview, source not newer: nothing to pull.
        assert_eq!(
            import_channel(Some("v2.4.2512"), Some("v2.4.2512"), p),
            (p, false)
        );
        // Source newer than what is installed: pull and compare again.
        assert_eq!(
            import_channel(Some("v2.4.2600"), Some("v2.4.2512"), p),
            (p, true)
        );
    }

    #[test]
    fn library_must_not_shrink() {
        assert!(library_kept(Some(16), 16).is_ok());
        assert!(library_kept(Some(16), 20).is_ok());
        assert!(library_kept(None, 0).is_ok());
        assert!(library_kept(Some(16), 0).unwrap_err().contains("16"));
    }

    #[test]
    fn checks_wait_for_start_up() {
        // Seen on this PC: Ready from the last run, Docker not detected yet.
        assert!(!may_check(false, SetupPhase::Ready, false));
        assert!(!may_check(true, SetupPhase::StartingReader, false));
        assert!(!may_check(true, SetupPhase::Ready, true));
        assert!(may_check(true, SetupPhase::Ready, false));
    }

    #[test]
    fn update_decisions() {
        assert_eq!(
            decide_update("sha256:a", "sha256:a", false, false),
            UpdateDecision::UpToDate
        );
        assert_eq!(
            decide_update("sha256:a", "sha256:b", false, false),
            UpdateDecision::Update
        );
        assert!(matches!(
            decide_update("sha256:a", "sha256:b", true, false),
            UpdateDecision::Defer(_)
        ));
        assert!(matches!(
            decide_update("sha256:a", "sha256:b", false, true),
            UpdateDecision::Defer(_)
        ));
        // Nothing pulled (offline): nothing to do.
        assert_eq!(
            decide_update("sha256:a", "", false, false),
            UpdateDecision::UpToDate
        );
    }

    #[test]
    fn backup_pruning_keeps_the_newest_two() {
        let names: Vec<String> = [
            "reader-v2.4.2512-20261214-101500",
            "0.1.0-20261214-045721",
            "reader-v2.4.2600-20261220-080000",
            "library-before-import-20261214-051618",
            "reader-v2.4.2700-20261227-080000",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            backups_to_prune(&names, 2),
            vec!["reader-v2.4.2512-20261214-101500".to_string()]
        );
        assert!(backups_to_prune(&names[..1], 2).is_empty());
    }

    #[test]
    fn reader_state_backup_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("library");
        std::fs::create_dir_all(lib.join("settings")).unwrap();
        std::fs::create_dir_all(lib.join("downloads/mangas/x")).unwrap();
        std::fs::write(lib.join("database.mv.db"), b"old db").unwrap();
        std::fs::write(lib.join("database.trace.db"), b"log").unwrap();
        std::fs::write(lib.join("server.conf"), b"conf").unwrap();
        std::fs::write(lib.join("settings/prefs.xml"), b"p").unwrap();
        std::fs::write(lib.join("downloads/mangas/x/1.png"), b"img").unwrap();
        let names: Vec<String> = reader_state_entries(&lib)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["database.mv.db", "server.conf", "settings"]);

        let backup = dir.path().join("reader-v1-20261214-000000");
        backup_reader_state(&lib, &backup).unwrap();
        // The new version migrates the database and adds a file.
        std::fs::write(lib.join("database.mv.db"), b"migrated").unwrap();
        std::fs::write(lib.join("database.new.sql"), b"x").unwrap();
        restore_reader_state(&backup, &lib).unwrap();
        assert_eq!(
            std::fs::read(lib.join("database.mv.db")).unwrap(),
            b"old db"
        );
        assert!(!lib.join("database.new.sql").exists());
        assert_eq!(std::fs::read(lib.join("settings/prefs.xml")).unwrap(), b"p");
        assert!(
            lib.join("downloads/mangas/x/1.png").exists(),
            "downloads are not touched"
        );
    }

    /// Records every step; `fail_*` make steps fail.
    #[derive(Default)]
    struct Fake {
        log: Vec<String>,
        unhealthy_on: Vec<String>,
        fail_restore: bool,
    }

    impl UpdateOps for Fake {
        async fn keep_rollback(&mut self, s: &str, i: &str) -> AppResult<()> {
            self.log.push(format!("keep {s} {i}"));
            Ok(())
        }
        async fn stop(&mut self, s: &str) -> AppResult<()> {
            self.log.push(format!("stop {s}"));
            Ok(())
        }
        async fn backup_reader(&mut self) -> AppResult<PathBuf> {
            self.log.push("backup".into());
            Ok(PathBuf::from("B"))
        }
        async fn restore_reader(&mut self, b: &Path) -> AppResult<()> {
            self.log.push(format!("restore {}", b.display()));
            if self.fail_restore {
                return Err(AppError::internal("disk"));
            }
            Ok(())
        }
        async fn run_on(&mut self, s: &str, i: &str) -> AppResult<()> {
            self.log.push(format!("run {s} {i}"));
            self.log.push(format!("current {i}"));
            Ok(())
        }
        async fn healthy(&mut self, s: &str) -> Result<(), String> {
            let current = self
                .log
                .iter()
                .rev()
                .find_map(|l| l.strip_prefix("current "))
                .unwrap_or("")
                .to_string();
            self.log.push(format!("health {s}"));
            if self.unhealthy_on.contains(&current) {
                return Err(format!("{current} is missing MangaType.inLibrary"));
            }
            Ok(())
        }
        async fn commit(&mut self, s: &str, i: &str) -> AppResult<()> {
            self.log.push(format!("commit {s} {i}"));
            Ok(())
        }
        async fn prune_reader_backups(&mut self) {
            self.log.push("prune".into());
        }
    }

    fn steps(f: &Fake) -> Vec<&str> {
        f.log
            .iter()
            .filter(|l| !l.starts_with("current "))
            .map(String::as_str)
            .collect()
    }

    #[tokio::test]
    async fn healthy_reader_update_backs_up_first_and_commits() {
        let mut f = Fake::default();
        let out = apply_update(&mut f, "suwayomi", "OLD", "NEW").await;
        assert_eq!(out, ApplyOutcome::Updated);
        assert_eq!(
            steps(&f),
            [
                "keep suwayomi OLD",
                "stop suwayomi",
                "backup",
                "run suwayomi NEW",
                "health suwayomi",
                "commit suwayomi NEW",
                "prune"
            ]
        );
    }

    #[tokio::test]
    async fn failed_health_check_restores_database_and_old_image() {
        let mut f = Fake {
            unhealthy_on: vec!["NEW".into()],
            ..Default::default()
        };
        let out = apply_update(&mut f, "suwayomi", "OLD", "NEW").await;
        assert!(
            matches!(&out, ApplyOutcome::RolledBack(r) if r.contains("inLibrary")),
            "{out:?}"
        );
        assert_eq!(
            steps(&f),
            [
                "keep suwayomi OLD",
                "stop suwayomi",
                "backup",
                "run suwayomi NEW",
                "health suwayomi",
                "stop suwayomi",
                "restore B",
                "run suwayomi OLD",
                "health suwayomi"
            ]
        );
        assert!(
            !f.log.iter().any(|l| l.starts_with("commit")),
            "install.json keeps the old image"
        );
    }

    #[tokio::test]
    async fn failed_rollback_is_reported() {
        let mut f = Fake {
            unhealthy_on: vec!["NEW".into()],
            fail_restore: true,
            ..Default::default()
        };
        let out = apply_update(&mut f, "suwayomi", "OLD", "NEW").await;
        assert!(matches!(out, ApplyOutcome::RollbackFailed(_)), "{out:?}");
    }

    #[tokio::test]
    async fn flaresolverr_has_no_database_step() {
        let mut f = Fake {
            unhealthy_on: vec!["NEW".into()],
            ..Default::default()
        };
        let out = apply_update(&mut f, "flaresolverr", "OLD", "NEW").await;
        assert!(matches!(out, ApplyOutcome::RolledBack(_)));
        assert!(!f
            .log
            .iter()
            .any(|l| l == "backup" || l.starts_with("restore")));
        assert!(f.log.iter().any(|l| l == "run flaresolverr OLD"));
    }
}
