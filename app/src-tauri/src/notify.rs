//! Windows toasts. Clicking one opens the window and emits `navigate`.
//!
//! tauri-plugin-notification has no click callback on desktop, so toasts are shown with
//! tauri-winrt-notification (the library that plugin uses on Windows) directly.

use tauri::{AppHandle, Emitter};

use crate::types::Navigate;

pub fn show(app: &AppHandle, title: &str, body: &str, target: Navigate) {
    tracing::info!(title, body, "notification");
    #[cfg(windows)]
    {
        use tauri_winrt_notification::{Duration, Toast};
        // Installed builds: the NSIS shortcut registers the bundle identifier as the
        // AppUserModelID. Debug builds are not installed, so borrow PowerShell's.
        let app_id = if cfg!(debug_assertions) {
            Toast::POWERSHELL_APP_ID.to_string()
        } else {
            app.config().identifier.clone()
        };
        let handle = app.clone();
        let result = Toast::new(&app_id)
            .title(title)
            .text1(body)
            .duration(Duration::Short)
            .on_activated(move |_| {
                crate::show_main_window(&handle);
                let _ = handle.emit("navigate", target.clone());
                Ok(())
            })
            .show();
        if let Err(e) = result {
            tracing::warn!(%e, "could not show notification");
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (app, target);
    }
}

pub fn home() -> Navigate {
    Navigate {
        to: "home".into(),
        filter: None,
    }
}

pub fn problems() -> Navigate {
    Navigate {
        to: "series".into(),
        filter: Some(crate::types::SeriesFilter::Problems),
    }
}
