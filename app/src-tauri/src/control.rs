//! Process-level control used by the installer.
//!
//! The installer runs `Biboo.exe` headless, *before* Tauri starts (no window, no WebView):
//! `--preflight` and `--provision` (from its temp folder, before it writes any file),
//! `--quit-for-update` (stop a running Biboo) and, when uninstalling, `--stop-stack`.
//! A running tray instance is asked to exit through a named event and waited for
//! (bounded), so the installer never needs to force-kill the app. The single-instance
//! plugin cannot be used for this: it ends the second process immediately, so the
//! installer would have nothing to wait on. The names are constants, so an exe from
//! another version (the installer's new one) reaches the running app.

use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const RUNNING_MUTEX: &str = "Local\\app.biboo.desktop.running";
pub const QUIT_EVENT: &str = "Local\\app.biboo.desktop.quit";

// Exit codes of `--quit-for-update`; installer.nsi tests the same numbers.
/// A running Biboo was stopped.
pub const EXIT_STOPPED: i32 = 0;
/// Biboo wasn't running.
pub const EXIT_NOT_RUNNING: i32 = 20;
/// Biboo is running and didn't stop in time.
pub const EXIT_STILL_RUNNING: i32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchMode {
    Normal {
        hidden: bool,
    },
    QuitForUpdate,
    StopStack {
        purge: bool,
    },
    /// The installer's checks before it changes anything.
    Preflight {
        /// The installer's cancel event (interactive installs only).
        cancel_event: Option<String>,
    },
    /// The installer sets up (or switches) the stack, building from `resources` (its temp
    /// copy of `resources\stack`); the app will be installed in `install_dir`.
    Provision {
        resources: PathBuf,
        install_dir: PathBuf,
        /// The installer's progress bar, status text and Cancel button (interactive
        /// installs only); invalid ones are ignored.
        ui: crate::installer_ui::Handles,
        cancel_event: Option<String>,
    },
    /// The installer's Cancel button: sets the installer's cancel event, which the
    /// running step (preflight or provisioning) waits on.
    CancelProvision {
        cancel_event: Option<String>,
    },
    /// Writes an error report to the Desktop and prints its path (the installer runs it
    /// when it fails).
    SaveReport,
    /// A headless flag with missing or wrong arguments.
    Usage(String),
}

impl LaunchMode {
    /// The mode's name in crash files and reports.
    pub fn name(&self) -> &'static str {
        match self {
            LaunchMode::Normal { .. } => "app",
            LaunchMode::QuitForUpdate => "quit-for-update",
            LaunchMode::StopStack { .. } => "stop-stack",
            LaunchMode::Preflight { .. } => "preflight",
            LaunchMode::Provision { .. } => "provision",
            LaunchMode::CancelProvision { .. } => "cancel-provision",
            LaunchMode::SaveReport => "save-report",
            LaunchMode::Usage(_) => "usage",
        }
    }
}

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> LaunchMode {
    let args: Vec<String> = args.into_iter().collect();
    let has = |a: &str| args.iter().any(|x| x.eq_ignore_ascii_case(a));
    let value = |a: &str| {
        args.iter()
            .position(|x| x.eq_ignore_ascii_case(a))
            .and_then(|i| args.get(i + 1))
            .filter(|v| !v.trim().is_empty() && !v.starts_with("--"))
            .map(PathBuf::from)
    };
    // A window handle as the installer prints it (decimal); anything else is no handle.
    let handle = |a: &str| {
        args.iter()
            .position(|x| x.eq_ignore_ascii_case(a))
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|h| *h != 0)
    };
    let cancel_event = value("--cancel-event").map(|v| v.to_string_lossy().into_owned());
    if has("--cancel-provision") {
        LaunchMode::CancelProvision { cancel_event }
    } else if has("--provision") {
        match (value("--resources"), value("--install-dir")) {
            (Some(resources), Some(install_dir)) => LaunchMode::Provision {
                resources,
                install_dir,
                ui: crate::installer_ui::Handles {
                    progress: handle("--ui-progress"),
                    status: handle("--ui-status"),
                    cancel: handle("--ui-cancel"),
                },
                cancel_event,
            },
            _ => LaunchMode::Usage(
                "--provision needs --resources <stack folder> and --install-dir <folder>".into(),
            ),
        }
    } else if has("--preflight") {
        LaunchMode::Preflight { cancel_event }
    } else if has("--save-report") {
        LaunchMode::SaveReport
    } else if has("--quit-for-update") {
        LaunchMode::QuitForUpdate
    } else if has("--stop-stack") {
        LaunchMode::StopStack {
            purge: has("--purge"),
        }
    } else {
        LaunchMode::Normal {
            hidden: has("--hidden"),
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, OpenEventW, OpenMutexW, SetEvent, WaitForSingleObject, INFINITE,
    };

    const SYNCHRONIZE: u32 = 0x0010_0000;
    const EVENT_MODIFY_STATE: u32 = 0x0002;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Held for the life of the tray process; its existence means "an instance runs".
    pub fn hold_running_mutex() {
        let name = wide(RUNNING_MUTEX);
        // SAFETY: valid NUL-terminated name; the handle is intentionally leaked so the
        // mutex lives exactly as long as the process.
        unsafe {
            CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        }
    }

    pub fn instance_running() -> bool {
        let name = wide(RUNNING_MUTEX);
        // SAFETY: valid name; the handle is closed right away.
        unsafe {
            let h: HANDLE = OpenMutexW(SYNCHRONIZE, 0, name.as_ptr());
            if h.is_null() {
                false
            } else {
                CloseHandle(h);
                true
            }
        }
    }

    /// Blocks a thread until another process signals the quit event, then calls `f`.
    pub fn spawn_quit_listener(f: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            let name = wide(QUIT_EVENT);
            // SAFETY: valid name; auto-reset event; the handle lives until the process ends.
            unsafe {
                let h = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
                if h.is_null() {
                    return;
                }
                if WaitForSingleObject(h, INFINITE) == WAIT_OBJECT_0 {
                    f();
                }
            }
        });
    }

    pub fn signal_quit() -> bool {
        let name = wide(QUIT_EVENT);
        // SAFETY: valid name; the handle is closed right away.
        unsafe {
            let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            if h.is_null() {
                return false;
            }
            let ok = SetEvent(h) != 0;
            CloseHandle(h);
            ok
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn hold_running_mutex() {}
    pub fn instance_running() -> bool {
        false
    }
    pub fn spawn_quit_listener(_f: impl FnOnce() + Send + 'static) {}
    pub fn signal_quit() -> bool {
        false
    }
}

pub use imp::{hold_running_mutex, instance_running, signal_quit, spawn_quit_listener};

/// Asks the tray instance to exit and waits until it has, up to `timeout`.
pub fn stop_running_instance(timeout: Duration) -> bool {
    if !instance_running() {
        return true;
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        signal_quit();
        std::thread::sleep(Duration::from_millis(500));
        if !instance_running() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn launch_modes() {
        assert_eq!(
            parse_args(s(&["Biboo.exe"])),
            LaunchMode::Normal { hidden: false }
        );
        assert_eq!(
            parse_args(s(&["Biboo.exe", "--hidden"])),
            LaunchMode::Normal { hidden: true }
        );
        assert_eq!(
            parse_args(s(&["Biboo.exe", "--quit-for-update"])),
            LaunchMode::QuitForUpdate
        );
        assert_eq!(
            parse_args(s(&["Biboo.exe", "--stop-stack"])),
            LaunchMode::StopStack { purge: false }
        );
        assert_eq!(
            parse_args(s(&["Biboo.exe", "--stop-stack", "--purge"])),
            LaunchMode::StopStack { purge: true }
        );
        assert_eq!(
            parse_args(s(&["Biboo.exe", "--preflight"])),
            LaunchMode::Preflight { cancel_event: None }
        );
        let event = "Local\\app.biboo.desktop.setup.cancel.4312";
        assert_eq!(
            parse_args(s(&["Biboo.exe", "--preflight", "--cancel-event", event])),
            LaunchMode::Preflight {
                cancel_event: Some(event.into())
            }
        );
        assert_eq!(
            parse_args(s(&["Biboo.exe", "--save-report"])),
            LaunchMode::SaveReport
        );
        assert_eq!(LaunchMode::SaveReport.name(), "save-report");
        // The retired installer hook is an ordinary start now, not a stack switch.
        assert_eq!(
            parse_args(s(&["Biboo.exe", "--switch-stack"])),
            LaunchMode::Normal { hidden: false }
        );
    }

    #[test]
    fn provision_takes_its_folders() {
        assert_eq!(
            parse_args(s(&[
                "Biboo.exe",
                "--provision",
                "--resources",
                "C:\\Temp\\nsis1.tmp\\provision\\resources\\stack",
                "--install-dir",
                "C:\\Program Files\\Biboo",
            ])),
            LaunchMode::Provision {
                resources: "C:\\Temp\\nsis1.tmp\\provision\\resources\\stack".into(),
                install_dir: "C:\\Program Files\\Biboo".into(),
                ui: Default::default(),
                cancel_event: None,
            }
        );
        // The interactive installer's controls, as NSIS prints window handles.
        let with_ui = parse_args(s(&[
            "Biboo.exe",
            "--provision",
            "--resources",
            "C:\\r",
            "--install-dir",
            "C:\\i",
            "--ui-progress",
            "1311204",
            "--ui-status",
            "656112",
            "--ui-cancel",
            "x7",
            "--cancel-event",
            "Local\\e.1",
        ]));
        let LaunchMode::Provision {
            ui, cancel_event, ..
        } = with_ui
        else {
            panic!("{with_ui:?}");
        };
        assert_eq!(ui.progress, Some(1_311_204));
        assert_eq!(ui.status, Some(656_112));
        assert_eq!(ui.cancel, None, "not a handle: ignored, not an error");
        assert_eq!(cancel_event.as_deref(), Some("Local\\e.1"));
        assert_eq!(
            parse_args(s(&[
                "Biboo.exe",
                "--cancel-provision",
                "--cancel-event",
                "Local\\e.1"
            ])),
            LaunchMode::CancelProvision {
                cancel_event: Some("Local\\e.1".into())
            }
        );
        for bad in [
            &["Biboo.exe", "--provision"][..],
            &["Biboo.exe", "--provision", "--resources", "C:\\r"],
            &[
                "Biboo.exe",
                "--provision",
                "--resources",
                "--install-dir",
                "C:\\i",
            ],
            &[
                "Biboo.exe",
                "--provision",
                "--install-dir",
                "C:\\i",
                "--resources",
                "",
            ],
        ] {
            assert!(
                matches!(parse_args(s(bad)), LaunchMode::Usage(_)),
                "{bad:?}"
            );
        }
    }
}
