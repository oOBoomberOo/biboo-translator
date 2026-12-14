//! Process-level control used by the installer hooks.
//!
//! `Biboo.exe --quit-for-update` and `Biboo.exe --stop-stack` run headless *before* Tauri
//! starts. They do their work themselves (pause the watcher / stop the stack), then signal
//! a running tray instance to exit through a named event and wait (bounded) until it has
//! gone, so the installer never needs to force-kill the app. The single-instance plugin
//! cannot be used for this: it ends the second process immediately, so the installer
//! would have nothing to wait on.

use std::time::{Duration, Instant};

pub const RUNNING_MUTEX: &str = "Local\\app.biboo.desktop.running";
pub const QUIT_EVENT: &str = "Local\\app.biboo.desktop.quit";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    Normal { hidden: bool },
    QuitForUpdate,
    StopStack { purge: bool },
}

pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> LaunchMode {
    let args: Vec<String> = args.into_iter().collect();
    let has = |a: &str| args.iter().any(|x| x.eq_ignore_ascii_case(a));
    if has("--quit-for-update") {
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
    }
}
