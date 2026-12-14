//! Panics of the backend, in every launch mode (app and the installer's headless runs).
//! The hook writes the message, location and backtrace to the log and to
//! `logs\crash-<timestamp>.txt`, then lets the previous hook run (the default behaviour
//! continues: the release build aborts, threads of the app unwind).
//!
//! The crash file is written synchronously: the log writer is a background thread that an
//! abort does not wait for.

use std::backtrace::Backtrace;
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};

pub const CRASH_PREFIX: &str = "crash-";

/// Installs the hook for this process. `mode` names the launch mode in the crash file.
pub fn install(logs: PathBuf, mode: &'static str) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        record(&logs, mode, info);
        previous(info);
    }));
}

fn record(logs: &Path, mode: &str, info: &PanicHookInfo<'_>) {
    let message = payload_message(info);
    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "unknown".into());
    let thread = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_string();
    let backtrace = Backtrace::force_capture().to_string();
    tracing::error!(target: "crash", %mode, %thread, %location, %message, "panic\n{backtrace}");
    let now = Local::now();
    let text = crash_text(&now, mode, &thread, &message, &location, &backtrace);
    let _ = write_crash_file(logs, &now, &text);
}

/// The panic's message (`panic!("...")` payloads are `&str` or `String`).
pub fn payload_message(info: &PanicHookInfo<'_>) -> String {
    let p = info.payload();
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "(no message)".into()
    }
}

pub fn crash_text(
    at: &DateTime<Local>,
    mode: &str,
    thread: &str,
    message: &str,
    location: &str,
    backtrace: &str,
) -> String {
    format!(
        "Biboo {} crashed\nTime: {}\nLaunch mode: {mode}\nThread: {thread}\nMessage: {message}\nLocation: {location}\n\nBacktrace:\n{backtrace}\n",
        env!("CARGO_PKG_VERSION"),
        at.format("%Y-%m-%d %H:%M:%S%.3f %:z"),
    )
}

/// `crash-<yyyyMMdd-HHmmss-mmm>.txt`; never overwrites an earlier crash file.
pub fn write_crash_file(logs: &Path, at: &DateTime<Local>, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(logs)?;
    let stamp = at.format("%Y%m%d-%H%M%S-%3f").to_string();
    let mut path = logs.join(format!("{CRASH_PREFIX}{stamp}.txt"));
    let mut n = 1;
    while path.exists() {
        n += 1;
        path = logs.join(format!("{CRASH_PREFIX}{stamp}-{n}.txt"));
    }
    let mut f = std::fs::File::create(&path)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_leaves_a_crash_file() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        install(logs.clone(), "test");
        let r = std::panic::catch_unwind(|| panic!("boom {}", 4207));
        // Back to the default hook (other tests' panics go to their own output again).
        let _ = std::panic::take_hook();
        assert!(r.is_err());
        let crash = std::fs::read_dir(&logs)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                name.starts_with(CRASH_PREFIX) && name.ends_with(".txt")
            })
            .map(|p| std::fs::read_to_string(p).unwrap())
            .find(|t| t.contains("boom 4207"))
            .expect("a crash file with the panic message");
        assert!(crash.contains("Launch mode: test"), "{crash}");
        let location = crash
            .lines()
            .find_map(|l| l.strip_prefix("Location: "))
            .expect("a Location line");
        assert!(location.contains("crash.rs:"), "location: {location}");
        assert!(crash.contains("Backtrace:"), "{crash}");
    }

    #[test]
    fn crash_files_never_overwrite_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let now = Local::now();
        let a = write_crash_file(dir.path(), &now, "a").unwrap();
        let b = write_crash_file(dir.path(), &now, "b").unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read_to_string(a).unwrap(), "a");
    }
}
