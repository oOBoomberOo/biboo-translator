//! Rolling log files in `%LOCALAPPDATA%\BibooDesktop\logs\`: `app.<date>.log` for
//! everything, `setup.<date>.log` for setup, upgrade and image builds (target "setup").
//! Nothing secret is logged: there are no credentials in this app, and settings/paths
//! are the most sensitive things that appear.

use std::path::Path;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::filter::{filter_fn, EnvFilter};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt, Layer};

pub struct LogGuards(#[allow(dead_code)] Vec<WorkerGuard>);

fn appender(dir: &Path, prefix: &str) -> Option<RollingFileAppender> {
    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(prefix)
        .filename_suffix("log")
        .max_log_files(14)
        .build(dir)
        .ok()
}

pub fn init(dir: &Path) -> LogGuards {
    let _ = std::fs::create_dir_all(dir);
    let mut guards = Vec::new();
    let filter = || {
        EnvFilter::try_from_env("BIBOO_LOG")
            .unwrap_or_else(|_| EnvFilter::new("info,tao=warn,wry=warn,reqwest=warn,hyper=warn"))
    };

    let app_layer = appender(dir, "app").map(|a| {
        let (w, g) = tracing_appender::non_blocking(a);
        guards.push(g);
        fmt::layer()
            .with_writer(w)
            .with_ansi(false)
            .with_filter(filter())
    });
    let setup_layer = appender(dir, "setup").map(|a| {
        let (w, g) = tracing_appender::non_blocking(a);
        guards.push(g);
        fmt::layer()
            .with_writer(w)
            .with_ansi(false)
            .with_filter(filter_fn(|m| m.target() == "setup"))
    });
    let stderr = cfg!(debug_assertions).then(|| {
        fmt::layer()
            .with_writer(std::io::stderr)
            .with_filter(filter())
    });
    let _ = tracing_subscriber::registry()
        .with(app_layer)
        .with(setup_layer)
        .with(stderr)
        .try_init();
    LogGuards(guards)
}
