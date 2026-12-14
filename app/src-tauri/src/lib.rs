//! Biboo Desktop backend.

pub mod commands;
pub mod compose;
pub mod control;
pub mod copy;
pub mod core;
pub mod cover;
pub mod downloads;
pub mod error;
pub mod fsutil;
pub mod gpu;
pub mod import;
pub mod install_state;
pub mod library;
pub mod logging;
pub mod net;
pub mod notify;
pub mod ops;
pub mod pages;
pub mod paths;
pub mod ports;
pub mod process;
pub mod reader_update;
pub mod runtime;
pub mod series;
pub mod settings;
pub mod setup;
pub mod stack;
pub mod suwayomi;
pub mod suwayomi_conf;
pub mod timezone;
pub mod tray;
pub mod types;
pub mod watchdog;
pub mod watcher;

use std::sync::atomic::Ordering;
use std::time::Duration;

use tauri::{AppHandle, Manager, RunEvent, WindowEvent};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_opener::OpenerExt;

use crate::control::LaunchMode;
use crate::core::{Core, CoreRef, Persisted};
use crate::paths::AppPaths;

pub fn show_main_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
    if let Some(core) = app.try_state::<CoreRef>() {
        core.window_visible.store(true, Ordering::Relaxed);
        core.refresh_kick.notify_one();
        core.mark_dirty();
    }
}

pub fn open_url(app: &AppHandle, url: &str) {
    if let Err(e) = app.opener().open_url(url, None::<&str>) {
        tracing::warn!(%e, url, "could not open the browser");
    }
}

/// Registers or removes the HKCU Run entry named "Biboo" (the product name, which the
/// uninstaller also removes), launching with `--hidden`.
pub fn set_autostart(app: &AppHandle, on: bool) {
    let mgr = app.autolaunch();
    let current = mgr.is_enabled().unwrap_or(false);
    let r = if on {
        mgr.enable()
    } else if current {
        mgr.disable()
    } else {
        Ok(())
    };
    if let Err(e) = r {
        tracing::warn!(%e, on, "could not change start-with-Windows");
    }
}

/// `--quit-for-update` / `--stop-stack`: run headless, used by the installer hooks.
fn run_headless(mode: LaunchMode, paths: AppPaths) -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => return 1,
    };
    // First let the tray app exit, so it cannot overwrite the state written below.
    let stopped = control::stop_running_instance(Duration::from_secs(60));
    tracing::info!(target: "setup", ?mode, stopped, "installer hook");
    let stack_down = rt.block_on(async move {
        let mut stack_down = true;
        let mut persisted: Persisted = fsutil::read_json(&paths.app_state_file()).ok().flatten().unwrap_or_default();
        match mode {
            LaunchMode::QuitForUpdate => {
                if persisted.watcher_port != 0 {
                    let client = watcher::WatcherClient::new(persisted.watcher_port);
                    // The watcher holds after the current page; the new version resumes it.
                    if client.pause().await.is_ok() {
                        persisted.paused_for_update = true;
                        let _ = fsutil::atomic_write_json(&paths.app_state_file(), &persisted);
                    }
                }
            }
            LaunchMode::StopStack { purge } => {
                if paths.compose_file().exists() {
                    // Containers restart with Docker (`restart: unless-stopped`), so a
                    // stopped Docker is started to take them down (bounded wait).
                    let noop = |_s: types::RuntimeStatus| {};
                    let d = runtime::detect(&paths.logs.to_string_lossy(), true, &noop).await;
                    match d.cli {
                        Some(cli) => {
                            let stack = stack::Stack::new(cli, compose::PROJECT, &paths.compose_file());
                            if let Err(e) = stack.down(purge).await {
                                tracing::error!(target: "setup", error = ?e, "stopping the stack failed");
                                stack_down = false;
                            }
                        }
                        None => {
                            tracing::error!(target: "setup", "Docker isn't available; the stack could not be taken down");
                            stack_down = false;
                        }
                    }
                }
                // "Also delete my library": the uninstaller removes %LOCALAPPDATA%\BibooDesktop;
                // a library the user moved elsewhere loses only what Biboo put there.
                if purge {
                    if let Ok(settings::Loaded::Existing { settings, .. }) = settings::load(&paths.settings_file()) {
                        let lib = std::path::PathBuf::from(&settings.advanced.library_dir);
                        if !ops::is_inside(&lib, &paths.root) {
                            let deleted = library::purge(&lib);
                            tracing::info!(target: "setup", library = %lib.display(), deleted, "uninstall with delete: library");
                        }
                    }
                }
            }
            LaunchMode::Normal { .. } => {}
        }
        stack_down
    });
    match (stopped, stack_down) {
        (true, true) => 0,
        (false, _) => 2,
        (true, false) => 3,
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let paths = AppPaths::new(AppPaths::default_root());
    let _logs = logging::init(&paths.logs);
    let mode = control::parse_args(std::env::args());
    if !matches!(mode, LaunchMode::Normal { .. }) {
        std::process::exit(run_headless(mode, paths));
    }
    let hidden = matches!(mode, LaunchMode::Normal { hidden: true });
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        hidden,
        "Biboo starting"
    );

    let app = tauri::Builder::default()
        // Must be registered first: a second launch just focuses this instance.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            tracing::info!(?args, "second launch");
            show_main_window(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .app_name("Biboo")
                .args(["--hidden"])
                .build(),
        )
        .register_asynchronous_uri_scheme_protocol(cover::SCHEME, cover::handle)
        .invoke_handler(tauri::generate_handler![
            commands::get_overview,
            commands::list_series,
            commands::set_series_enabled,
            commands::set_series_enabled_matching,
            commands::retry_problem,
            commands::list_chapters,
            commands::retranslate,
            commands::skip_current,
            commands::pause_translation,
            commands::resume_translation,
            commands::get_settings,
            commands::update_settings,
            commands::choose_folder,
            commands::open_reader,
            commands::open_series_in_reader,
            commands::open_log_folder,
            commands::open_docker_download,
            commands::start_runtime,
            commands::get_setup_state,
            commands::retry_setup,
            commands::scan_import_candidates,
            commands::add_import_folder,
            commands::start_import,
            commands::decline_import,
            commands::get_import_progress,
            commands::get_library_move_progress,
            commands::repair_setup,
        ])
        .setup(move |app| {
            control::hold_running_mutex();
            let handle = app.handle().clone();
            control::spawn_quit_listener(move || {
                tracing::info!("asked to quit by the installer");
                handle.exit(0);
            });
            let core = Core::new(app.handle().clone(), paths.clone())?;
            app.manage(core.clone());
            tray::build(app.handle())?;
            let start_with_windows = tauri::async_runtime::block_on(async {
                core.settings.read().await.start_with_windows
            });
            // Re-registering on every start also fixes the path after an update.
            set_autostart(app.handle(), start_with_windows);
            if !hidden {
                show_main_window(app.handle());
            }
            core.spawn_overview_emitter();
            core.spawn_status_poller();
            watchdog::spawn(&core);
            setup::spawn_startup(&core);
            core.spawn_update_checker();
            core.spawn_download_watcher();
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Closing the window keeps Biboo running in the tray.
                api.prevent_close();
                let _ = window.hide();
                if let Some(core) = window.app_handle().try_state::<CoreRef>() {
                    core.window_visible.store(false, Ordering::Relaxed);
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Biboo");

    app.run(|_app, event| {
        if let RunEvent::ExitRequested {
            code: None, api, ..
        } = event
        {
            api.prevent_exit();
        }
    });
}
