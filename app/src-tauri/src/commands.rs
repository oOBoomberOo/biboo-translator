//! Every command in docs/CONTRACT.md. Thin wrappers over `Core`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::State;
use tauri_plugin_dialog::DialogExt;

use crate::core::CoreRef;
use crate::error::{AppError, AppResult};
use crate::series;
use crate::settings::SettingsWire;
use crate::types::*;

type S<'a> = State<'a, CoreRef>;

#[tauri::command]
pub async fn get_overview(core: S<'_>) -> AppResult<Overview> {
    Ok(core.overview().await)
}

#[tauri::command]
pub async fn list_series(
    core: S<'_>,
    search: Option<String>,
    filter: SeriesFilter,
    sort: SeriesSort,
    offset: u32,
    limit: u32,
) -> AppResult<SeriesPage> {
    let rows = core.rows.read().await;
    Ok(series::list(
        &rows,
        search.as_deref(),
        filter,
        sort,
        offset as usize,
        limit as usize,
    ))
}

#[tauri::command]
pub async fn set_series_enabled(core: S<'_>, ids: Vec<i64>, enabled: bool) -> AppResult<()> {
    core.set_series_enabled(&ids, enabled).await.map(|_| ())
}

#[derive(Serialize)]
pub struct Changed {
    changed: u32,
}

#[tauri::command]
pub async fn set_series_enabled_matching(
    core: S<'_>,
    search: Option<String>,
    filter: SeriesFilter,
    enabled: bool,
) -> AppResult<Changed> {
    let changed = core
        .set_series_enabled_matching(search.as_deref(), filter, enabled)
        .await?;
    Ok(Changed { changed })
}

#[tauri::command]
pub async fn retry_problem(core: S<'_>, id: String) -> AppResult<()> {
    core.inner().retry_problem(&id).await
}

#[tauri::command]
pub async fn list_chapters(core: S<'_>, series_id: i64) -> AppResult<Vec<ChapterInfo>> {
    core.list_chapters(series_id).await
}

/// Chapters are identified by their watcher ids.
#[tauri::command]
pub async fn retranslate(core: S<'_>, series_id: i64, chapter_ids: Vec<String>) -> AppResult<()> {
    core.retranslate(series_id, &chapter_ids).await
}

#[tauri::command]
pub async fn skip_current(core: S<'_>) -> AppResult<()> {
    core.skip_current().await
}

#[tauri::command]
pub async fn pause_translation(core: S<'_>) -> AppResult<()> {
    core.set_paused(true).await
}

#[tauri::command]
pub async fn resume_translation(core: S<'_>) -> AppResult<()> {
    core.set_paused(false).await
}

#[tauri::command]
pub async fn get_settings(core: S<'_>) -> AppResult<SettingsWire> {
    let reader = core.reader_info().await;
    Ok(core.settings.read().await.to_wire(reader))
}

#[tauri::command]
pub async fn update_settings(core: S<'_>, patch: Value) -> AppResult<SettingsWire> {
    core.inner().update_settings(patch).await
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FolderPurpose {
    Library,
    Import,
}

/// Native folder picker, run by the backend (the window has no dialog permission).
#[tauri::command]
pub async fn choose_folder(
    app: tauri::AppHandle,
    purpose: FolderPurpose,
) -> AppResult<Option<String>> {
    let title = match purpose {
        FolderPurpose::Library => "Choose a folder for your library",
        FolderPurpose::Import => "Choose the folder of your existing setup",
    };
    let mut builder = app.dialog().file().set_title(title);
    if let Some(w) = tauri::Manager::get_webview_window(&app, "main") {
        builder = builder.set_parent(&w);
    }
    let picked = tauri::async_runtime::spawn_blocking(move || builder.blocking_pick_folder())
        .await
        .map_err(|e| AppError::internal(e.to_string()))?;
    Ok(picked
        .and_then(|p| p.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned()))
}

#[tauri::command]
pub async fn open_reader(app: tauri::AppHandle, core: S<'_>) -> AppResult<()> {
    let url = core.reader_url().await;
    crate::open_url(&app, &url);
    Ok(())
}

/// Opens the series' translated copy in the reader, or the original when there is none.
#[tauri::command]
pub async fn open_series_in_reader(
    app: tauri::AppHandle,
    core: S<'_>,
    series_id: i64,
) -> AppResult<()> {
    let url = core.series_reader_url(series_id).await;
    tracing::info!(series_id, %url, "open series in the reader");
    crate::open_url(&app, &url);
    Ok(())
}

#[tauri::command]
pub async fn open_log_folder(app: tauri::AppHandle, core: S<'_>) -> AppResult<()> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_path(core.paths.logs.to_string_lossy(), None::<&str>)
        .map_err(|e| AppError::internal(e.to_string()))
}

#[tauri::command]
pub async fn open_docker_download(app: tauri::AppHandle) -> AppResult<()> {
    crate::open_url(&app, crate::runtime::DOCKER_DOWNLOAD_URL);
    Ok(())
}

#[tauri::command]
pub async fn start_runtime(core: S<'_>) -> AppResult<()> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn(async move {
        if core.ensure_runtime(true).await.is_ok() {
            core.watchdog_kick.notify_one();
        }
    });
    Ok(())
}

#[tauri::command]
pub async fn get_setup_state(core: S<'_>) -> AppResult<SetupState> {
    Ok(core.setup.read().await.clone())
}

#[tauri::command]
pub async fn retry_setup(core: S<'_>) -> AppResult<()> {
    let core = core.inner().clone();
    if core.long_op.try_lock().is_err() {
        return Err(AppError::busy());
    }
    tauri::async_runtime::spawn(async move { core.startup().await });
    Ok(())
}

#[tauri::command]
pub async fn scan_import_candidates(
    core: S<'_>,
    include_handled: Option<bool>,
) -> AppResult<Vec<ImportCandidate>> {
    Ok(core
        .scan_import_candidates(include_handled.unwrap_or(false))
        .await)
}

#[tauri::command]
pub async fn add_import_folder(core: S<'_>, path: String) -> AppResult<ImportCandidate> {
    core.add_import_folder(&path).await
}

#[tauri::command]
pub async fn start_import(core: S<'_>, candidate_id: String) -> AppResult<()> {
    core.inner().start_import(&candidate_id).await
}

#[tauri::command]
pub async fn decline_import(core: S<'_>, candidate_id: String) -> AppResult<()> {
    core.decline_import(&candidate_id).await
}

#[tauri::command]
pub async fn get_import_progress(core: S<'_>) -> AppResult<ImportProgress> {
    Ok(core.import_progress.read().await.clone())
}

#[tauri::command]
pub async fn get_library_move_progress(core: S<'_>) -> AppResult<ImportProgress> {
    Ok(core.move_progress.read().await.clone())
}

#[tauri::command]
pub async fn repair_setup(core: S<'_>) -> AppResult<()> {
    let core = core.inner().clone();
    if core.long_op.try_lock().is_err() {
        return Err(AppError::busy());
    }
    core.update_persisted(|p| p.failed_upgrade_to = None).await;
    core.service_failures.lock().await.clear();
    core.service_problems.write().await.clear();
    tauri::async_runtime::spawn(async move {
        if !core.persisted.lock().await.setup_completed {
            core.run_setup().await;
            return;
        }
        if core.ensure_runtime(true).await.is_err() {
            return;
        }
        let installed = crate::install_state::load(&core.paths.install_file())
            .ok()
            .flatten();
        match crate::install_state::decide(installed.as_ref(), &core.app_version) {
            crate::install_state::StartupAction::Upgrade { from } => core.run_upgrade(&from).await,
            _ => {
                if let Err(e) = core.repair_stack().await {
                    tracing::error!(error = ?e, "repair failed");
                }
            }
        }
        core.watchdog_pass().await;
    });
    Ok(())
}
