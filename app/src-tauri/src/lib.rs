//! Biboo Desktop backend.

pub mod build_progress;
pub mod cancel;
pub mod commands;
pub mod compose;
pub mod control;
pub mod copy;
pub mod core;
pub mod cover;
pub mod crash;
pub mod downloads;
pub mod engine;
pub mod error;
pub mod external_reader;
pub mod fsutil;
pub mod gpu;
pub mod import;
pub mod install_state;
pub mod installer_ui;
pub mod library;
pub mod logging;
pub mod net;
pub mod notify;
pub mod ops;
pub mod pages;
pub mod paths;
pub mod ports;
pub mod process;
pub mod provision;
pub mod reader_update;
pub mod report;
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
pub mod window_log;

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

/// Headless runs for the installer: no window, no WebView, no Tauri.
fn run_headless(mode: LaunchMode, paths: AppPaths) -> i32 {
    match mode {
        LaunchMode::Preflight { cancel_event } => {
            provision::run_preflight(&paths, cancel_event.as_deref())
        }
        LaunchMode::Provision {
            resources,
            install_dir,
            ui,
            cancel_event,
        } => provision::run_provision(paths, &resources, &install_dir, ui, cancel_event.as_deref()),
        LaunchMode::CancelProvision { cancel_event } => {
            let reached = cancel_event.as_deref().is_some_and(cancel::signal);
            tracing::info!(target: "setup", reached, "cancel requested by the installer");
            0
        }
        LaunchMode::Usage(msg) => {
            provision::say(&msg);
            provision::EXIT_USAGE
        }
        LaunchMode::SaveReport => report::run_headless(&paths),
        LaunchMode::QuitForUpdate => quit_for_update(&paths),
        LaunchMode::StopStack { purge } => stop_stack(paths, purge),
        LaunchMode::Normal { .. } => 0,
    }
}

/// `--quit-for-update`: stops a running Biboo before the installer provisions. The
/// watcher holds after the current page; the next app start resumes it.
fn quit_for_update(paths: &AppPaths) -> i32 {
    let was_running = control::instance_running();
    // First let the tray app exit, so it cannot overwrite the state written below.
    if !control::stop_running_instance(Duration::from_secs(60)) {
        tracing::error!(target: "setup", "the running Biboo didn't exit");
        return control::EXIT_STILL_RUNNING;
    }
    let mut persisted: Persisted = fsutil::read_json(&paths.app_state_file())
        .ok()
        .flatten()
        .unwrap_or_default();
    if persisted.watcher_port != 0 {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            let client = watcher::WatcherClient::new(persisted.watcher_port);
            if rt.block_on(client.pause()).is_ok() {
                persisted.paused_for_update = true;
                let _ = fsutil::atomic_write_json(&paths.app_state_file(), &persisted);
            }
        }
    }
    tracing::info!(target: "setup", was_running, "stopped for the installer");
    if was_running {
        control::EXIT_STOPPED
    } else {
        control::EXIT_NOT_RUNNING
    }
}

/// `--stop-stack [--purge]`: the uninstaller takes the stack down before removing files.
/// 0 done, 2 Biboo didn't exit, 3 the stack couldn't be taken down (Docker unavailable).
fn stop_stack(paths: AppPaths, purge: bool) -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => return 1,
    };
    let stopped = control::stop_running_instance(Duration::from_secs(60));
    tracing::info!(target: "setup", purge, stopped, "uninstall: stopping the stack");
    if !stopped {
        return 2;
    }
    let stack_down = rt.block_on(async {
        if !paths.compose_file().exists() {
            return true;
        }
        // Containers restart with Docker (`restart: unless-stopped`), so a stopped Docker
        // is started to take them down (bounded wait).
        let noop = |_s: types::RuntimeStatus| {};
        let d = runtime::detect(&paths.logs.to_string_lossy(), true, &noop).await;
        match d.cli {
            Some(cli) => {
                let stack = stack::Stack::new(cli, compose::PROJECT, &paths.compose_file());
                match stack.down(purge).await {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::error!(target: "setup", error = ?e, "stopping the stack failed");
                        false
                    }
                }
            }
            None => {
                tracing::error!(target: "setup", "Docker isn't available; the stack could not be taken down");
                false
            }
        }
    });
    if !stack_down {
        // The uninstaller stops here and removes nothing.
        return 3;
    }
    // "Also delete my library": the uninstaller removes %LOCALAPPDATA%\BibooDesktop;
    // a library the user moved elsewhere loses only what Biboo put there.
    if purge {
        if let Ok(settings::Loaded::Existing { settings, .. }) =
            settings::load(&paths.settings_file())
        {
            let lib = std::path::PathBuf::from(&settings.advanced.library_dir);
            if !ops::is_inside(&lib, &paths.root) {
                let deleted = library::purge(&lib);
                tracing::info!(target: "setup", library = %lib.display(), deleted, "uninstall with delete: library");
            }
        }
    }
    0
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let paths = AppPaths::new(AppPaths::default_root());
    let logs = logging::init(&paths.logs);
    let mode = control::parse_args(std::env::args());
    crash::install(paths.logs.clone(), mode.name());
    if !matches!(mode, LaunchMode::Normal { .. }) {
        let code = run_headless(mode, paths);
        // `exit` runs no destructors: flush the log writers first, or the last lines
        // (usually the failure) are lost.
        drop(logs);
        std::process::exit(code);
    }
    let _logs = logs;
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
            commands::start_runtime,
            commands::get_setup_state,
            commands::log_window_error,
            commands::save_error_report,
            commands::scan_import_candidates,
            commands::add_import_folder,
            commands::start_import,
            commands::decline_import,
            commands::get_import_progress,
            commands::get_library_move_progress,
            commands::repair_setup,
            commands::detect_external_reader,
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
            setup::spawn_start(&core);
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
