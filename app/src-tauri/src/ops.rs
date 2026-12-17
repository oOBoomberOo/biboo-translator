//! Operations behind the window's commands: settings, series switches, retranslate,
//! import and moving the library.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde_json::Value;
use tauri::Emitter;

use crate::compose;
use crate::copy::{self, CopyJob, Phase};
use crate::core::Core;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::fsutil;
use crate::import::{self, FoundSetup};
use crate::install_state;
use crate::ports;
use crate::reader_update::ImportReader;
use crate::series;
use crate::settings::{self, Settings, SettingsWire};
use crate::types::*;
use crate::watcher;

/// A path component that came from outside (series/chapter names) must be one plain name.
pub fn safe_component(name: &str) -> bool {
    let p = Path::new(name);
    !name.is_empty()
        && p.components().count() == 1
        && matches!(p.components().next(), Some(Component::Normal(_)))
}

/// The requested chapters that are known (`(id, series, chapter)` from the watcher's
/// chapter list and recent list), with the Windows folder names of their translated
/// output (`local\<series>\<chapter>`: NTFS-illegal characters as U+F0xx). Unknown ids
/// and names that are not one plain path component are left out.
pub fn retranslate_targets(
    ids: &[String],
    known: &[(String, String, String)],
) -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    for id in ids {
        if out.iter().any(|(i, _, _)| i == id) {
            continue;
        }
        let Some((_, series, chapter)) = known.iter().find(|(k, _, _)| k == id) else {
            continue;
        };
        let (s, c) = (fsutil::host_name(series), fsutil::host_name(chapter));
        if !safe_component(&s) || !safe_component(&c) {
            tracing::warn!(%series, %chapter, "refusing unsafe path");
            continue;
        }
        out.push((id.clone(), s, c));
    }
    out
}

/// Moves `staging` to `library`. If that fails, the library that was set aside is put
/// back, so a failed import never leaves the app with no library.
pub fn swap_in(staging: &Path, library: &Path, set_aside: Option<&Path>) -> std::io::Result<()> {
    match std::fs::rename(staging, library) {
        Ok(()) => Ok(()),
        Err(e) => {
            if let Some(aside) = set_aside {
                if !library.exists() {
                    if let Err(back) = std::fs::rename(aside, library) {
                        tracing::error!(error = %back, aside = %aside.display(), "could not put the previous library back");
                    }
                }
            }
            Err(e)
        }
    }
}

pub fn is_inside(child: &Path, parent: &Path) -> bool {
    let norm = |p: &Path| {
        p.to_string_lossy()
            .to_lowercase()
            .trim_end_matches(['\\', '/'])
            .to_string()
    };
    let (c, p) = (norm(child), norm(parent));
    c == p || c.starts_with(&format!("{p}\\")) || c.starts_with(&format!("{p}/"))
}

impl Core {
    // ------------------------------------------------------------- settings

    pub async fn update_settings(self: &Arc<Self>, patch: Value) -> AppResult<SettingsWire> {
        let current = self.settings.read().await.clone();
        let mut next = settings::apply_patch(&current, &patch)?;
        settings::validate(&next, &current, &ports::is_port_free)?;
        if current.reader_channel() != next.reader_channel() {
            tracing::info!(
                target: "setup",
                from = current.reader_channel().as_str(),
                to = next.reader_channel().as_str(),
                "reader channel changed in settings"
            );
            if next.reader_channel() == settings::ReaderChannel::Stable {
                self.check_stable_allowed().await?;
            }
        }
        let watcher_port = self.persisted.lock().await.watcher_port;
        if next.advanced.reader_port == watcher_port
            || next.advanced.translator_port == watcher_port
        {
            return Err(AppError::new(
                ErrorCode::PortInUse,
                "Biboo already uses that number for something else.",
            )
            .with_field(if next.advanced.reader_port == watcher_port {
                "advanced.readerPort"
            } else {
                "advanced.translatorPort"
            }));
        }

        // A new library folder is a move, not a switch.
        let new_library = next.advanced.library_dir.clone();
        let mut move_to = None;
        if !same_path(&new_library, &current.advanced.library_dir) && next.uses_external_reader() {
            return Err(AppError::invalid(
                "Biboo's library isn't in use while Biboo works with your own Suwayomi.",
            )
            .with_field("advanced.libraryDir"));
        }
        if !same_path(&new_library, &current.advanced.library_dir) {
            self.check_library_target(
                Path::new(&current.advanced.library_dir),
                Path::new(&new_library),
            )?;
            if self.long_op.try_lock().is_err() {
                return Err(AppError::busy().with_field("advanced.libraryDir"));
            }
            move_to = Some(PathBuf::from(&new_library));
            next.advanced.library_dir = current.advanced.library_dir.clone();
        }

        if next != current {
            settings::save(&self.paths.settings_file(), &next)?;
            *self.settings.write().await = next.clone();
            self.apply_settings_side_effects(&current, &next).await?;
        }
        if let Some(target) = move_to {
            let core = self.clone();
            tauri::async_runtime::spawn(async move { core.move_library(target).await });
        }
        self.mark_dirty();
        Ok(next.to_wire(self.reader_info().await))
    }

    async fn apply_settings_side_effects(
        self: &Arc<Self>,
        old: &Settings,
        new: &Settings,
    ) -> AppResult<()> {
        if old.start_with_windows != new.start_with_windows {
            crate::set_autostart(&self.app, new.start_with_windows);
        }
        if old.reader_channel() != new.reader_channel() {
            // Stable -> preview: move the reader over now rather than at the next check.
            let core = self.clone();
            tauri::async_runtime::spawn(async move { core.check_for_updates().await });
        }
        if old.translate_new_series_by_default != new.translate_new_series_by_default {
            let mut rules = watcher::load_rules(&self.paths.watcher_settings());
            let lib: Vec<(String, Vec<String>)> = self
                .library
                .read()
                .await
                .iter()
                .map(|m| (m.title.clone(), m.categories.clone()))
                .collect();
            rules.change_default(
                new.translate_new_series_by_default,
                &lib,
                compose::AUTO_TRANSLATE_TAG,
            );
            watcher::save_rules(&self.paths.watcher_settings(), &rules)?;
            self.rebuild_rows().await;
        }
        let reader_changed = old.advanced.reader_mode != new.advanced.reader_mode
            || (new.uses_external_reader()
                && old.advanced.external_reader != new.advanced.external_reader);
        if reader_changed {
            // A new address or login starts a new session.
            *self.reader_session.lock().await = Default::default();
            *self.schema.write().await = None;
            self.library.write().await.clear();
            self.local_entries.write().await.clear();
            tracing::info!(
                target: "setup",
                mode = ?new.advanced.reader_mode,
                "reader changed in settings"
            );
        }
        let stack_relevant = reader_changed
            || old.advanced.reader_port != new.advanced.reader_port
            || old.advanced.translator_port != new.advanced.translator_port
            || old.advanced.gpu != new.advanced.gpu
            || old.target_language != new.target_language
            || old.text_style != new.text_style
            || old.advanced.detection_sensitivity != new.advanced.detection_sensitivity;
        if stack_relevant && self.setup.read().await.phase == SetupPhase::Ready {
            let core = self.clone();
            let gpu_changed = old.advanced.gpu != new.advanced.gpu;
            tauri::async_runtime::spawn(async move {
                let _guard = core.long_op.lock().await;
                let images = core.active_images().await;
                if gpu_changed {
                    let t = images.get("translator").cloned().unwrap_or_default();
                    core.decide_gpu(&t, true).await;
                }
                let r = async {
                    if reader_changed {
                        // Writes the stack file, brings it up (Biboo's reader comes back or
                        // goes away as an orphan) and checks the user's Suwayomi.
                        core.write_stack_files(&images).await?;
                        core.start_stack().await?;
                        core.check_external_reader().await;
                        core.refresh_kick.notify_one();
                        return Ok(());
                    }
                    core.write_stack_files(&images).await?;
                    // compose recreates only the services whose configuration changed;
                    // the translator config file is re-read per page by the watcher.
                    core.stack().await?.up(&[], false).await
                }
                .await;
                if let Err(e) = r {
                    tracing::error!(error = ?e, "applying settings to the stack failed");
                }
                core.mark_dirty();
            });
        }
        Ok(())
    }

    fn check_library_target(&self, old: &Path, new: &Path) -> AppResult<()> {
        let field = "advanced.libraryDir";
        if !new.is_absolute() {
            return Err(
                AppError::invalid("Choose a full folder path for the library.").with_field(field),
            );
        }
        if is_inside(new, old) || is_inside(old, new) {
            return Err(
                AppError::invalid("Choose a folder outside the current library.").with_field(field),
            );
        }
        if is_inside(new, &self.paths.stack) || is_inside(new, &self.paths.state) {
            return Err(
                AppError::invalid("Choose a different folder for the library.").with_field(field),
            );
        }
        if new.exists()
            && std::fs::read_dir(new)
                .map(|mut d| d.next().is_some())
                .unwrap_or(true)
        {
            return Err(
                AppError::invalid("Choose an empty folder for the library.").with_field(field)
            );
        }
        Ok(())
    }

    async fn set_move_progress(&self, f: impl FnOnce(&mut ImportProgress)) {
        let snap = {
            let mut p = self.move_progress.write().await;
            f(&mut p);
            p.clone()
        };
        let _ = self.app.emit("library-move-progress", &snap);
    }

    /// Pause -> stop the stack -> copy + verify -> switch the setting -> start -> resume.
    /// The old folder is deleted only after everything worked; on failure nothing changes.
    pub async fn move_library(self: &Arc<Self>, target: PathBuf) {
        let _guard = self.long_op.lock().await;
        let old = self.library_dir().await;
        self.set_move_progress(|p| {
            *p = ImportProgress {
                state: ImportState::Copying,
                ..ImportProgress::idle()
            }
        })
        .await;
        let created_target = !target.exists();
        let client = self.watcher().await;
        let _ = client.pause().await;
        let stack = self.stack().await.ok();

        let result: AppResult<()> = async {
            if let Some(s) = &stack {
                s.down(false).await?;
            }
            let manifest = copy::manifest_path(
                &self.paths.import_dir(),
                &format!("move-{}", import::candidate_id(&target)),
            );
            std::fs::create_dir_all(self.paths.import_dir())
                .map_err(|e| AppError::io("preparing the move", e))?;
            let core = self.clone();
            let (src, dst, mp) = (old.clone(), target.clone(), manifest.clone());
            let rt = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || {
                let job = CopyJob {
                    source: &src,
                    target: &dst,
                    manifest_path: &mp,
                    skip: &|_, _| false,
                    margin: 512 << 20,
                    cancel: &core.cancel_copy,
                };
                copy::run(&job, &mut |phase, done, total| {
                    let state = if phase == Phase::Copying {
                        ImportState::Copying
                    } else {
                        ImportState::Verifying
                    };
                    let c = core.clone();
                    rt.spawn(async move {
                        c.set_move_progress(|p| {
                            p.state = state;
                            p.copied_bytes = done;
                            p.total_bytes = total;
                        })
                        .await;
                    });
                })
            })
            .await
            .map_err(|e| AppError::internal(e.to_string()))??;
            let _ = std::fs::remove_file(&manifest);
            {
                let mut s = self.settings.write().await;
                s.advanced.library_dir = target.to_string_lossy().into_owned();
                settings::save(&self.paths.settings_file(), &s)?;
            }
            let images = self.active_images().await;
            self.write_stack_files(&images).await?;
            self.start_stack().await
        }
        .await;

        match result {
            Ok(()) => {
                if !self.persisted.lock().await.user_paused {
                    let _ = self.watcher().await.resume().await;
                }
                let old2 = old.clone();
                let removed =
                    tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&old2)).await;
                if !matches!(removed, Ok(Ok(()))) {
                    tracing::warn!(old = %old.display(), "old library folder could not be fully removed");
                }
                self.checked_chapters.lock().await.clear();
                self.set_move_progress(|p| p.state = ImportState::Done)
                    .await;
                tracing::info!(to = %target.display(), "library moved");
            }
            Err(e) => {
                tracing::error!(error = ?e, "library move failed; restoring");
                {
                    let mut s = self.settings.write().await;
                    if s.advanced.library_dir != old.to_string_lossy() {
                        s.advanced.library_dir = old.to_string_lossy().into_owned();
                        let _ = settings::save(&self.paths.settings_file(), &s);
                    }
                }
                let images = self.active_images().await;
                let _ = self.write_stack_files(&images).await;
                if let Some(s) = &stack {
                    let _ = s.up(&[], false).await;
                }
                if !self.persisted.lock().await.user_paused {
                    let _ = self.watcher().await.resume().await;
                }
                if created_target {
                    let t = target.clone();
                    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(t)).await;
                }
                self.set_move_progress(|p| {
                    p.state = ImportState::Failed;
                    p.error = Some(e);
                })
                .await;
            }
        }
        self.mark_dirty();
        self.refresh_kick.notify_one();
    }

    // ------------------------------------------------------------- series

    pub async fn set_series_enabled(&self, ids: &[i64], enabled: bool) -> AppResult<u32> {
        let titles: Vec<String> = {
            let lib = self.library.read().await;
            ids.iter()
                .filter_map(|id| lib.iter().find(|m| m.id == *id).map(|m| m.title.clone()))
                .collect()
        };
        if titles.is_empty() && !ids.is_empty() {
            return Err(AppError::not_found("series"));
        }
        let mut rules = watcher::load_rules(&self.paths.watcher_settings());
        let mut changed = 0;
        for t in &titles {
            if rules.set_enabled(t, enabled) {
                changed += 1;
            }
        }
        watcher::save_rules(&self.paths.watcher_settings(), &rules)?;
        self.rebuild_rows().await;
        Ok(changed)
    }

    pub async fn set_series_enabled_matching(
        &self,
        search: Option<&str>,
        filter: SeriesFilter,
        enabled: bool,
    ) -> AppResult<u32> {
        let ids = series::matching_ids(&self.rows.read().await, search, filter);
        self.set_series_enabled(&ids, enabled).await
    }

    fn series_title(
        &self,
        library: &[crate::suwayomi::LibraryManga],
        series_id: i64,
    ) -> Option<String> {
        library
            .iter()
            .find(|m| m.id == series_id)
            .map(|m| m.title.clone())
    }

    /// Downloaded chapters of a series in chapter-number order (range dialog).
    pub async fn list_chapters(&self, series_id: i64) -> AppResult<Vec<ChapterInfo>> {
        let title = self
            .series_title(&self.library.read().await, series_id)
            .ok_or_else(|| AppError::not_found(format!("series {series_id}")))?;
        let chapters = self.watcher().await.chapters(&title).await?;
        let numbers = match self.suwayomi().await.chapter_numbers(series_id).await {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!(series_id, error = ?e, "chapter numbers unavailable; ordering by name");
                Default::default()
            }
        };
        Ok(series::order_chapters(chapters, &numbers))
    }

    /// Queues the given chapters for translation again, including
    /// chapters not translated yet and series whose automatic translation is off (an
    /// explicit user action). Ids come from `list_chapters` or `/status` recent.
    pub async fn retranslate(&self, series_id: i64, chapter_ids: &[String]) -> AppResult<()> {
        let client = self.watcher().await;
        let mut known: Vec<(String, String, String)> = Vec::new();
        let title = self.series_title(&self.library.read().await, series_id);
        if let Some(title) = &title {
            for c in client.chapters(title).await.unwrap_or_default() {
                known.push((c.id, title.clone(), c.chapter));
            }
        }
        for r in client.status().await?.recent {
            known.push((r.id, r.series, r.chapter));
        }
        // Nothing is deleted here: the watcher replaces a chapter's translated pages only
        // once the new translation has completed, so a failed or refused request leaves
        // the existing translation in place.
        let ids: Vec<String> = retranslate_targets(chapter_ids, &known)
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
        if ids.is_empty() {
            return Err(AppError::not_found("none of those chapters is known"));
        }
        tracing::info!(series_id, count = ids.len(), "translate again");
        // 404: the watcher knows none of these ids any more (nothing was queued).
        client.translate(&ids).await?;
        self.refresh_kick.notify_one();
        Ok(())
    }

    /// Repair: the installer's provisioning, in-process. Progress goes to the window as
    /// `setup-progress`. A rollback whose previous setup works, or a run that stopped
    /// before changing anything, leaves Biboo as usable as before with a Problem in the
    /// overview; nothing is retried automatically.
    pub async fn start_repair(self: &Arc<Self>) -> AppResult<()> {
        if self.long_op.try_lock().is_err() {
            return Err(AppError::busy());
        }
        self.service_failures.lock().await.clear();
        self.service_problems.write().await.clear();
        self.update_problems
            .write()
            .await
            .retain(|p| p.id != crate::provision::REPAIR_PROBLEM_ID);
        let core = self.clone();
        tauri::async_runtime::spawn(async move {
            let guard = core.long_op.lock().await;
            // A Repair that changes nothing leaves the app as it was.
            let before = core.setup.read().await.clone();
            let created = crate::provision::CreatedPaths::before(&core.paths);
            let outcome = crate::provision::provision(&core.engine, Some(&before), created).await;
            tracing::info!(target: "setup", code = outcome.exit_code(), "repair");
            if let Some(p) =
                crate::provision::repair_problem(&outcome, &core.paths.logs, fsutil::now_iso())
            {
                core.update_problems.write().await.push(p);
            }
            drop(guard);
            core.mark_dirty();
            core.started.store(true, Ordering::Relaxed);
            core.refresh_kick.notify_one();
            core.watchdog_kick.notify_one();
        });
        Ok(())
    }

    pub async fn retry_problem(self: &Arc<Self>, id: &str) -> AppResult<()> {
        if id.starts_with(crate::external_reader::PROBLEM_PREFIX) {
            // "Check again": a fixed folder needs the watcher (re)started too.
            let had_folders = id == crate::external_reader::FOLDERS_PROBLEM_ID;
            let problems = self.check_external_reader().await;
            if had_folders
                && !problems
                    .iter()
                    .any(|p| p.id == crate::external_reader::FOLDERS_PROBLEM_ID)
            {
                let _guard = self.long_op.try_lock().map_err(|_| AppError::busy())?;
                self.start_stack().await?;
            }
            self.refresh_kick.notify_one();
            return Ok(());
        }
        if id == crate::provision::REPAIR_PROBLEM_ID {
            return self.start_repair().await;
        }
        if id.starts_with("update:") {
            // install.json still names the previous image: bringing the recorded stack up
            // again puts it back.
            let _guard = self.long_op.try_lock().map_err(|_| AppError::busy())?;
            self.update_problems.write().await.retain(|p| p.id != id);
            self.mark_dirty();
            return self.bring_up().await;
        }
        if let Some(svc) = id.strip_prefix("service:") {
            self.service_failures.lock().await.remove(svc);
            self.stack().await?.up(&[svc], true).await?;
            self.service_problems.write().await.retain(|p| p.id != id);
            self.mark_dirty();
            return Ok(());
        }
        self.watcher().await.retry(id).await?;
        self.refresh_kick.notify_one();
        Ok(())
    }

    pub async fn set_paused(&self, paused: bool) -> AppResult<()> {
        let client = self.watcher().await;
        if paused {
            client.pause().await?;
        } else {
            client.resume().await?;
        }
        self.update_persisted(|p| {
            p.user_paused = paused;
            if !paused {
                p.paused_for_disk = false;
            }
        })
        .await;
        self.refresh_kick.notify_one();
        self.mark_dirty();
        Ok(())
    }

    pub async fn skip_current(&self) -> AppResult<()> {
        let client = self.watcher().await;
        let status = client.status().await?;
        let current = status
            .current
            .ok_or_else(|| AppError::not_found("nothing is being translated"))?;
        client.skip(&current.id).await?;
        self.refresh_kick.notify_one();
        Ok(())
    }

    // ------------------------------------------------------------- import

    pub async fn scan_import_candidates(&self, include_handled: bool) -> Vec<ImportCandidate> {
        // Importing copies a setup into Biboo's own reader, which isn't in use now.
        if self.external_reader().await {
            return Vec::new();
        }
        let mut found: Vec<FoundSetup> = Vec::new();
        // Right after launch the runtime may not be detected yet; without this the window's
        // first (and only automatic) scan misses every Compose setup.
        let cli = match self.cli().await {
            Some(cli) => Some(cli),
            None => {
                let noop = |_s: RuntimeStatus| {};
                crate::runtime::detect(&self.paths.logs.to_string_lossy(), false, &noop)
                    .await
                    .cli
            }
        };
        if let Some(cli) = cli {
            found.extend(import::from_docker(cli).await);
        }
        let manual = self.persisted.lock().await.manual_imports.clone();
        let roots = import::default_scan_roots();
        let scanned = tokio::task::spawn_blocking(move || {
            let mut v = import::scan_folders(&roots);
            v.extend(
                manual
                    .iter()
                    .filter_map(|p| import::find_in_folder(Path::new(p), ImportSource::Manual)),
            );
            v
        })
        .await
        .unwrap_or_default();
        found.extend(scanned);
        let library = self.library_dir().await;
        let mut unique: Vec<FoundSetup> = Vec::new();
        for f in found {
            if is_inside(&f.data_dir, &library) || is_inside(&f.path, &self.paths.root) {
                continue;
            }
            if !unique
                .iter()
                .any(|u| same_path(&u.data_dir.to_string_lossy(), &f.data_dir.to_string_lossy()))
            {
                unique.push(f);
            }
        }
        let p = self.persisted.lock().await.clone();
        let free = fsutil::free_space(&library).unwrap_or(0);
        let mut out = Vec::new();
        for f in unique {
            let path_s = f.path.to_string_lossy().into_owned();
            let status = if p.imported.iter().any(|x| same_path(x, &path_s)) {
                ImportStatus::Imported
            } else if p.declined_imports.iter().any(|x| same_path(x, &path_s)) {
                ImportStatus::Declined
            } else {
                ImportStatus::New
            };
            if !include_handled && status != ImportStatus::New {
                continue;
            }
            let data = f.data_dir.clone();
            let stats = tokio::task::spawn_blocking(move || import::stats(&data))
                .await
                .unwrap_or_default();
            let c = ImportCandidate {
                id: import::candidate_id(&f.path),
                path: path_s,
                source: f.source,
                series: stats.series,
                translated_pages: stats.translated_pages,
                bytes: stats.bytes,
                free_bytes: free,
                running: f.running,
                status,
            };
            out.push((c, f));
        }
        let list: Vec<ImportCandidate> = out.iter().map(|(c, _)| c.clone()).collect();
        let mut cache = self.candidates.write().await;
        for item in out {
            cache.retain(|(c, _)| c.id != item.0.id);
            cache.push(item);
        }
        list
    }

    pub async fn add_import_folder(&self, path: &str) -> AppResult<ImportCandidate> {
        let dir = PathBuf::from(path);
        let d = dir.clone();
        let found =
            tokio::task::spawn_blocking(move || import::find_in_folder(&d, ImportSource::Manual))
                .await
                .map_err(|e| AppError::internal(e.to_string()))?
                .ok_or_else(|| {
                    AppError::new(
                        ErrorCode::NotFound,
                        "There's no Suwayomi or Biboo setup in that folder.",
                    )
                    .with_detail(path.to_string())
                })?;
        let p = path.to_string();
        self.update_persisted(|s| {
            if !s.manual_imports.iter().any(|x| same_path(x, &p)) {
                s.manual_imports.push(p.clone());
            }
        })
        .await;
        let all = self.scan_import_candidates(true).await;
        all.into_iter()
            .find(|c| same_path(&c.path, &found.path.to_string_lossy()))
            .ok_or_else(|| AppError::not_found(path.to_string()))
    }

    pub async fn decline_import(&self, id: &str) -> AppResult<()> {
        let path = self.candidate(id).await?.0.path;
        self.update_persisted(|p| {
            if !p.declined_imports.iter().any(|x| same_path(x, &path)) {
                p.declined_imports.push(path.clone());
            }
        })
        .await;
        Ok(())
    }

    async fn candidate(&self, id: &str) -> AppResult<(ImportCandidate, FoundSetup)> {
        if !self.candidates.read().await.iter().any(|(c, _)| c.id == id) {
            self.scan_import_candidates(true).await;
        }
        self.candidates
            .read()
            .await
            .iter()
            .find(|(c, _)| c.id == id)
            .cloned()
            .ok_or_else(|| AppError::not_found(format!("import candidate {id}")))
    }

    async fn set_import_progress(&self, f: impl FnOnce(&mut ImportProgress)) {
        let snap = {
            let mut p = self.import_progress.write().await;
            f(&mut p);
            p.clone()
        };
        let _ = self.app.emit("import-progress", &snap);
    }

    pub async fn start_import(self: &Arc<Self>, id: &str) -> AppResult<()> {
        if self.external_reader().await {
            return Err(AppError::invalid(
                "Biboo works with your own Suwayomi now, so there's nothing to import.",
            ));
        }
        let (cand, found) = self.candidate(id).await?;
        if self.long_op.try_lock().is_err() {
            return Err(AppError::busy());
        }
        // Decided before anything is copied: an older server cannot open the database.
        let reader = self.reader_for_import(&found).await?;
        let core = self.clone();
        tauri::async_runtime::spawn(async move { core.run_import(cand, found, reader).await });
        Ok(())
    }

    /// Copies the setup's data folder into `staging` and verifies it. A second call copies
    /// only what changed since (the manifest remembers size and modification time).
    async fn import_copy(
        self: &Arc<Self>,
        src: &Path,
        staging: &Path,
        manifest: &Path,
    ) -> AppResult<()> {
        std::fs::create_dir_all(self.paths.import_dir())
            .map_err(|e| AppError::io("preparing the import", e))?;
        let core = self.clone();
        let (src, dst, mp) = (
            src.to_path_buf(),
            staging.to_path_buf(),
            manifest.to_path_buf(),
        );
        let rt = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            copy::remove_partials(&dst);
            let job = CopyJob {
                source: &src,
                target: &dst,
                manifest_path: &mp,
                skip: &import::skip_in_data,
                margin: 1 << 30,
                cancel: &core.cancel_copy,
            };
            copy::run(&job, &mut |phase, done, total| {
                let state = if phase == Phase::Copying {
                    ImportState::Copying
                } else {
                    ImportState::Verifying
                };
                let c = core.clone();
                rt.spawn(async move {
                    c.set_import_progress(|p| {
                        p.state = state;
                        p.copied_bytes = done;
                        p.total_bytes = total;
                    })
                    .await;
                });
            })
        })
        .await
        .map_err(|e| AppError::internal(e.to_string()))??;
        Ok(())
    }

    /// Copy (never move) the old Suwayomi data and translator config into the app's
    /// library and verify; take a Docker setup down and copy what changed meanwhile;
    /// repair blank chapters, then switch the stack over to it. The old setup's files are
    /// never touched; if a step after `down` fails, the old setup is started again.
    async fn run_import(
        self: &Arc<Self>,
        cand: ImportCandidate,
        found: FoundSetup,
        reader: ImportReader,
    ) {
        let _guard = self.long_op.lock().await;
        self.set_import_progress(|p| {
            *p = ImportProgress {
                state: ImportState::Copying,
                total_bytes: cand.bytes,
                ..ImportProgress::idle()
            }
        })
        .await;
        let library = self.library_dir().await;
        let staging = library.with_file_name(format!(
            "{}.import-staging",
            library
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "library".into())
        ));
        let manifest = copy::manifest_path(&self.paths.import_dir(), &cand.id);
        let mut steps = CoreImport {
            core: self,
            found: &found,
            reader: &reader,
            library: &library,
            staging: &staging,
            manifest: &manifest,
        };
        let result = import::run_import_steps(&mut steps, found.compose.as_ref()).await;

        match result {
            Ok(out) => {
                let blanks = out.blanks;
                let path = cand.path.clone();
                self.update_persisted(|p| {
                    if !p.imported.iter().any(|x| same_path(x, &path)) {
                        p.imported.push(path.clone());
                    }
                })
                .await;
                *self.schema.write().await = None;
                *self.library_loaded_at.lock().await = None;
                self.checked_chapters.lock().await.clear();
                tracing::info!(
                    from = %cand.path,
                    blank = blanks.len(),
                    old_setup_stopped = out.old_setup_stopped,
                    old_setup_stop_failed = out.old_setup_stop_failed,
                    "import finished"
                );
                self.set_import_progress(|p| {
                    p.state = ImportState::Done;
                    p.blank_chapters_found = blanks;
                    p.old_setup_stopped = out.old_setup_stopped;
                    p.old_setup_stop_failed = out.old_setup_stop_failed;
                    p.old_setup_path = out.old_setup_stopped.then(|| cand.path.clone());
                })
                .await;
            }
            Err(e) => {
                tracing::error!(error = ?e, "import failed");
                // Make sure the stack runs again on whatever library is in place.
                if let Ok(s) = self.stack().await {
                    let _ = s.up(&[], false).await;
                }
                self.set_import_progress(|p| {
                    p.state = ImportState::Failed;
                    p.error = Some(e);
                })
                .await;
            }
        }
        self.cancel_copy.store(false, Ordering::Relaxed);
        self.refresh_kick.notify_one();
    }

    /// Repair, switch the library, carry settings over, start the stack.
    async fn import_finish(
        self: &Arc<Self>,
        found: &FoundSetup,
        reader: &ImportReader,
        library: &Path,
        staging: &Path,
        manifest: &Path,
    ) -> AppResult<Vec<BlankChapter>> {
        let (library, staging) = (library.to_path_buf(), staging.to_path_buf());
        {
            // Blank-chapter repair on the copy (the source is never touched).
            self.set_import_progress(|p| p.state = ImportState::Repairing)
                .await;
            let local = staging.join("local");
            let downloads = staging.join("downloads").join("mangas");
            let blanks = tokio::task::spawn_blocking(move || {
                crate::pages::repair_blank_chapters(&local, &downloads, &|_| false)
                    .into_iter()
                    .map(|b| BlankChapter {
                        series: b.series,
                        chapter: b.chapter,
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            let b2 = blanks.clone();
            self.set_import_progress(|p| p.blank_chapters_found = b2)
                .await;

            // Switch: stop our reader + watcher, keep the current library as a backup.
            let client = self.watcher().await;
            let _ = client.pause().await;
            let stack = self.stack().await.ok();
            if let Some(s) = &stack {
                let _ = s.stop(&["biboo", "suwayomi"]).await;
            }
            let mut set_aside: Option<PathBuf> = None;
            if library.exists() {
                let aside = self.paths.backups().join(format!(
                    "library-before-import-{}",
                    chrono::Utc::now().format("%Y%m%d-%H%M%S")
                ));
                if std::fs::rename(&library, &aside).is_ok() {
                    set_aside = Some(aside);
                } else {
                    // Different drive: keep it next to the library instead.
                    let near = library.with_file_name(format!(
                        "library-before-import-{}",
                        chrono::Utc::now().format("%Y%m%d-%H%M%S")
                    ));
                    std::fs::rename(&library, &near)
                        .map_err(|e| AppError::io("setting the old library aside", e))?;
                    set_aside = Some(near);
                }
            }
            if let Err(e) = swap_in(&staging, &library, set_aside.as_deref()) {
                return Err(AppError::io("putting the imported library in place", e));
            }
            let _ = std::fs::remove_file(manifest);
            if let Some(cfg) = &found.translator_config {
                if let Ok(bytes) = std::fs::read(cfg) {
                    if serde_json::from_slice::<Value>(fsutil::strip_bom(&bytes)).is_ok() {
                        fsutil::atomic_write(
                            &self.paths.translator_base_config(),
                            fsutil::strip_bom(&bytes),
                        )
                        .map_err(|e| AppError::io("saving translator settings", e))?;
                    }
                }
            }
            // Imports follow preview, on a server at least as new as the one that last
            // opened the imported database (decided before copying).
            if self.settings.read().await.reader_channel() != reader.channel {
                let mut s = self.settings.write().await;
                s.advanced.reader_channel = Some(reader.channel);
                settings::save(&self.paths.settings_file(), &s)?;
            }
            self.carry_reader_settings(&found.suwayomi_env, &library)
                .await?;
            // The imported database was last opened by the setup's server.
            let source_release = found.suwayomi_version.clone();
            self.update_persisted(|p| p.reader_db_release = source_release)
                .await;
            if let Some(image) = &reader.image {
                if let Some(mut info) = install_state::load(&self.paths.install_file())? {
                    info.image_tags.insert("suwayomi".into(), image.clone());
                    install_state::save(&self.paths.install_file(), &info)?;
                }
            }
            let mut images = self.active_images().await;
            if let Some(image) = &reader.image {
                images.insert("suwayomi".into(), image.clone());
            }
            self.write_stack_files(&images).await?;
            self.start_stack().await?;
            if !self.persisted.lock().await.user_paused {
                let _ = self.watcher().await.resume().await;
            }
            Ok(blanks)
        }
    }
}

/// The import steps on the real machine.
struct CoreImport<'a> {
    core: &'a Arc<Core>,
    found: &'a FoundSetup,
    reader: &'a ImportReader,
    library: &'a Path,
    staging: &'a Path,
    manifest: &'a Path,
}

impl import::ImportSteps for CoreImport<'_> {
    async fn copy_and_verify(&mut self) -> AppResult<()> {
        self.core
            .import_copy(&self.found.data_dir, self.staging, self.manifest)
            .await
    }

    async fn docker(&mut self, args: Vec<String>) -> AppResult<()> {
        let cli = self.core.require_cli().await?;
        tracing::info!(target: "setup", args = %args.join(" "), "old setup");
        match cli.run(&args, std::time::Duration::from_secs(600)).await {
            Ok(o) if o.success() => Ok(()),
            Ok(o) => {
                Err(AppError::internal(format!("docker {}", args.join(" ")))
                    .with_detail(o.combined()))
            }
            Err(e) => {
                Err(AppError::internal(format!("docker {}", args.join(" ")))
                    .with_detail(e.to_string()))
            }
        }
    }

    async fn finish(&mut self) -> AppResult<Vec<BlankChapter>> {
        self.core
            .import_finish(
                self.found,
                self.reader,
                self.library,
                self.staging,
                self.manifest,
            )
            .await
    }
}

pub fn same_path(a: &str, b: &str) -> bool {
    let n = |s: &str| {
        s.trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_lowercase()
    };
    n(a) == n(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_from_outside_are_checked() {
        assert!(safe_component("Spy x Family"));
        assert!(safe_component("Chapter 1.5"));
        assert!(!safe_component(".."));
        assert!(!safe_component("a\\b"));
        assert!(!safe_component("a/b"));
        assert!(!safe_component("C:\\x"));
        assert!(!safe_component(""));
    }

    #[test]
    fn retranslate_covers_untranslated_chapters_and_container_names() {
        let k = |id: &str, s: &str, c: &str| (id.to_string(), s.to_string(), c.to_string());
        let known = vec![
            // From the watcher's chapter list: one not translated yet (Spy x Family is
            // switched off; the watcher's /translate ignores the rules).
            k("a", "Spy x Family", "Chapter 6"),
            k("b", "[Pixiv | Twitter] Zetu", "Chapter"),
            k("c", "..", "Chapter 1"),
        ];
        let ids: Vec<String> = ["a", "b", "c", "a", "unknown"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            retranslate_targets(&ids, &known),
            vec![
                k("a", "Spy x Family", "Chapter 6"),
                k("b", "[Pixiv \u{F07C} Twitter] Zetu", "Chapter"),
            ]
        );
    }

    #[test]
    fn failed_swap_puts_the_previous_library_back() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library");
        let aside = dir.path().join("library-before-import");
        std::fs::create_dir_all(&aside).unwrap();
        std::fs::write(aside.join("database.mv.db"), b"old").unwrap();
        // The staging folder is missing, so the rename fails.
        let missing = dir.path().join("library.import-staging");
        assert!(swap_in(&missing, &library, Some(&aside)).is_err());
        assert_eq!(
            std::fs::read(library.join("database.mv.db")).unwrap(),
            b"old"
        );
        assert!(!aside.exists());

        // Success leaves the set-aside copy alone.
        let staging = dir.path().join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        let lib2 = dir.path().join("lib2");
        let aside2 = dir.path().join("aside2");
        std::fs::create_dir_all(&aside2).unwrap();
        swap_in(&staging, &lib2, Some(&aside2)).unwrap();
        assert!(lib2.is_dir() && aside2.is_dir());
    }

    #[test]
    fn path_containment() {
        assert!(is_inside(Path::new(r"C:\Lib\sub"), Path::new(r"c:\lib")));
        assert!(is_inside(Path::new(r"C:\Lib"), Path::new(r"C:\Lib\")));
        assert!(!is_inside(Path::new(r"C:\Library2"), Path::new(r"C:\Lib")));
        assert!(same_path(r"C:\A\b\", "c:/a/B"));
    }
}
