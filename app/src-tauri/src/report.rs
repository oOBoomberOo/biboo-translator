//! Error reports: `Biboo-report-<yyyyMMdd-HHmmss>.zip` on the user's Desktop, for the user
//! to send to the developer. Nothing is uploaded. One routine for the app ("Save error
//! report") and the installer (`Biboo.exe --save-report`), and it has to work when
//! things are broken: missing files and a stopped Docker are written down in the report,
//! not treated as errors. Only a report that can't be written is an error.
//!
//! Contents: `report.txt` (first), Biboo's app and setup logs of the last 3 days and its
//! crash files (`logs/`, capped), each service's container log and the container list
//! (`containers/`), Biboo's state and generated stack files (`state/`, `stack/`) and the
//! watcher's status. Values of settings whose name looks secret are redacted. Nothing is
//! read from the library: not its database, pages, covers or the reader's server.conf.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Datelike, Local, Timelike};
use serde_json::Value;

use crate::compose;
use crate::engine::Persisted;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::fsutil;
use crate::gpu;
use crate::install_state::{self, Record};
use crate::paths::AppPaths;
use crate::runtime::{self, DockerCli};
use crate::settings;
use crate::types::*;

/// Uncompressed size of the logs in a report; the newest are kept.
pub const LOG_CAP_BYTES: u64 = 20 * 1024 * 1024;
/// App and setup logs of this many days are included (crash files always).
pub const LOG_DAYS: u64 = 3;
/// Lines of each service's container log.
pub const CONTAINER_TAIL: u32 = 1000;
const DOCKER_TIMEOUT: Duration = Duration::from_secs(60);
pub const REDACTED: &str = "<redacted>";
const SECRET_WORDS: [&str; 5] = ["password", "token", "secret", "auth", "cookie"];
pub const DOCKER_NOT_RUNNING: &str = "Container logs: not available (Docker is not running)";

/// `Biboo-report-<yyyyMMdd-HHmmss>.zip`, local time.
pub fn report_file_name(at: &DateTime<Local>) -> String {
    format!("Biboo-report-{}.zip", at.format("%Y%m%d-%H%M%S"))
}

/// The Desktop; Documents only when there is no Desktop folder. No other place.
pub fn choose_folder(desktop: Option<PathBuf>, documents: Option<PathBuf>) -> AppResult<PathBuf> {
    desktop
        .filter(|d| d.is_dir())
        .or_else(|| documents.filter(|d| d.is_dir()))
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::Io,
                "The report couldn't be saved: there is no Desktop or Documents folder.",
            )
        })
}

// ---------------------------------------------------------------- redaction

/// (?i)password|token|secret|auth|cookie anywhere in the key.
pub fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    SECRET_WORDS.iter().any(|w| k.contains(w))
}

/// Replaces the values of secret-looking keys, and `KEY=value` strings with such keys.
pub fn redact_json(v: &mut Value) {
    match v {
        Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                if is_secret_key(k) {
                    *val = Value::String(REDACTED.into());
                } else {
                    redact_json(val);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_json),
        Value::String(s) => {
            if let Some(r) = redact_line(s) {
                *s = r;
            }
        }
        _ => {}
    }
}

/// `key: value` / `key=value` (YAML, env lists, conf files) with a secret-looking key.
fn redact_line(line: &str) -> Option<String> {
    let sep = line.find([':', '='])?;
    let (head, rest) = line.split_at(sep);
    let key = head
        .trim()
        .trim_start_matches('-')
        .trim()
        .trim_matches(|c| c == '"' || c == '\'');
    if key.is_empty() || key.contains(char::is_whitespace) || !is_secret_key(key) {
        return None;
    }
    Some(format!("{head}{} {REDACTED}", &rest[..1]))
}

pub fn redact_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (body, end) = match line.strip_suffix('\n') {
            Some(b) => (
                b.strip_suffix('\r').unwrap_or(b),
                &line[b.trim_end_matches('\r').len()..],
            ),
            None => (line, ""),
        };
        match redact_line(body) {
            Some(r) => {
                out.push_str(&r);
                out.push_str(end);
            }
            None => out.push_str(line),
        }
    }
    out
}

/// A copied file, redacted: JSON by key, anything else line by line.
fn redacted_copy(bytes: &[u8], json: bool) -> Vec<u8> {
    let text = String::from_utf8_lossy(fsutil::strip_bom(bytes)).into_owned();
    if json {
        if let Ok(mut v) = serde_json::from_str::<Value>(&text) {
            redact_json(&mut v);
            return serde_json::to_vec_pretty(&v).unwrap_or_default();
        }
    }
    redact_text(&text).into_bytes()
}

// ---------------------------------------------------------------- what is collected

pub enum Containers {
    /// Docker isn't available: written as `DOCKER_NOT_RUNNING`.
    NotAvailable,
    /// `(service, log)` for every service, and `docker compose ps -a`.
    Collected {
        logs: Vec<(String, String)>,
        ps: String,
    },
}

/// What is known about the running system when the report is made.
pub struct Snapshot {
    pub app_version: String,
    pub launch_mode: String,
    pub windows: String,
    pub docker: String,
    pub gpu: String,
    pub setup: String,
    pub setup_error: Option<String>,
    pub problems: Vec<String>,
    pub watcher_status: Option<String>,
    pub containers: Containers,
    pub time_zone: String,
}

/// The Docker commands a report runs (read-only).
#[allow(async_fn_in_trait)]
pub trait Docker {
    /// Engine and Compose versions.
    async fn versions(&self) -> (Option<String>, Option<String>);
    async fn service_log(&self, service: &str) -> String;
    async fn ps(&self) -> String;
}

/// Container logs of every service and the container list; `None` when Docker isn't
/// available. Returns the engine and Compose versions too.
pub async fn collect_containers<D: Docker>(
    docker: Option<&D>,
    services: &[&str],
) -> (Option<(Option<String>, Option<String>)>, Containers) {
    let Some(d) = docker else {
        return (None, Containers::NotAvailable);
    };
    let versions = d.versions().await;
    let mut logs = Vec::new();
    for &svc in services {
        logs.push((svc.to_string(), d.service_log(svc).await));
    }
    let ps = d.ps().await;
    (Some(versions), Containers::Collected { logs, ps })
}

/// The real Docker CLI (`docker` or `wsl -e docker`).
pub struct CliDocker(pub DockerCli);

fn output_text(r: Result<crate::process::CmdOutput, crate::process::CmdError>) -> String {
    match r {
        Ok(o) if o.success() => o.combined(),
        Ok(o) => format!("(exit code {:?})\n{}", o.code, o.combined()),
        Err(e) => format!("(could not run: {e})"),
    }
}

impl Docker for CliDocker {
    async fn versions(&self) -> (Option<String>, Option<String>) {
        let line = |r: Result<crate::process::CmdOutput, crate::process::CmdError>| {
            r.ok()
                .filter(|o| o.success())
                .map(|o| o.stdout.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let engine = self
            .0
            .run(
                ["version", "--format", "{{.Server.Version}}"],
                DOCKER_TIMEOUT,
            )
            .await;
        let compose = self
            .0
            .run(["compose", "version", "--short"], DOCKER_TIMEOUT)
            .await;
        (line(engine), line(compose))
    }

    async fn service_log(&self, service: &str) -> String {
        let tail = CONTAINER_TAIL.to_string();
        output_text(
            self.0
                .run(
                    [
                        "compose",
                        "-p",
                        compose::PROJECT,
                        "logs",
                        "--no-color",
                        "--tail",
                        &tail,
                        service,
                    ],
                    DOCKER_TIMEOUT,
                )
                .await,
        )
    }

    async fn ps(&self) -> String {
        output_text(
            self.0
                .run(
                    ["compose", "-p", compose::PROJECT, "ps", "-a"],
                    DOCKER_TIMEOUT,
                )
                .await,
        )
    }
}

/// What the running app knows (the headless run finds these out itself).
pub struct AppView {
    pub setup: SetupState,
    pub problems: Vec<Problem>,
    pub gpu: GpuStatus,
    pub runtime: RuntimeStatus,
    pub cli: Option<DockerCli>,
}

fn wire_name<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".into())
}

pub fn describe_docker(
    runtime: &RuntimeStatus,
    versions: Option<&(Option<String>, Option<String>)>,
) -> String {
    let kind = match runtime.kind {
        RuntimeKind::DockerDesktop => "Docker Desktop",
        RuntimeKind::DockerEngine => "Docker Engine",
        RuntimeKind::DockerInWsl => "Docker Engine in WSL",
        RuntimeKind::None => "none found",
    };
    let mut s = format!("{kind} ({})", wire_name(&runtime.state));
    if let Some((engine, compose)) = versions {
        s.push_str(&format!(
            ", engine {}, Compose {}",
            engine.as_deref().unwrap_or("unknown"),
            compose.as_deref().unwrap_or("unknown")
        ));
    }
    s
}

fn describe_problem(p: &Problem) -> String {
    let mut s = p.message.clone();
    if !p.series.is_empty() {
        s.push_str(&format!(" [{} {}]", p.series, p.chapter));
    }
    if !p.detail.is_empty() {
        s.push_str(&format!(": {}", p.detail));
    }
    s
}

async fn windows_version() -> String {
    if cfg!(windows) {
        let r = crate::process::run("cmd", ["/c", "ver"], Duration::from_secs(10)).await;
        if let Ok(o) = r {
            let v = o.stdout.trim().to_string();
            if !v.is_empty() {
                return v;
            }
        }
        "unknown".into()
    } else {
        std::env::consts::OS.to_string()
    }
}

async fn watcher_status(paths: &AppPaths) -> Option<String> {
    let p: Persisted = fsutil::read_json(&paths.app_state_file()).ok().flatten()?;
    if p.watcher_port == 0 {
        return None;
    }
    let r = crate::net::client(Duration::from_secs(5))
        .get(format!("http://127.0.0.1:{}/status", p.watcher_port))
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        return None;
    }
    r.text().await.ok()
}

/// Everything the report says about the running system. `app` is the running app's
/// view; without it (`--save-report`) Docker is detected without starting it.
pub async fn snapshot(paths: &AppPaths, launch_mode: &str, app: Option<AppView>) -> Snapshot {
    let (runtime, cli, gpu, setup, setup_error, problems) = match app {
        Some(v) => {
            let gpu = match (&v.gpu.name, &v.gpu.driver_version) {
                (Some(n), Some(d)) => format!("{n}, driver {d}"),
                (Some(n), None) => n.clone(),
                _ => "no NVIDIA card found".into(),
            };
            let mode = match v.gpu.mode {
                GpuMode::Gpu => "translation on the GPU".to_string(),
                GpuMode::Cpu => format!(
                    "translation on the CPU{}",
                    v.gpu
                        .reason_cpu
                        .as_deref()
                        .map(|r| format!(" ({r})"))
                        .unwrap_or_default()
                ),
            };
            (
                v.runtime,
                v.cli,
                format!("{gpu}; {mode}"),
                wire_name(&v.setup.phase),
                v.setup.error.as_ref().map(|e| match &e.detail {
                    Some(d) => format!("{} ({d})", e.message),
                    None => e.message.clone(),
                }),
                v.problems.iter().map(describe_problem).collect(),
            )
        }
        None => {
            let noop = |_s: RuntimeStatus| {};
            let d = runtime::detect(&paths.logs.to_string_lossy(), false, &noop).await;
            let gpu = match gpu::query_smi().await {
                gpu::SmiResult::Card(c) => format!(
                    "{}, driver {}; translation mode: decided by the app",
                    c.name, c.driver_version
                ),
                gpu::SmiResult::NoNvidia(why) => format!("no NVIDIA card found ({why})"),
            };
            let record = match install_state::load_record(&paths.install_file()) {
                Record::Found(i) => format!("install record written by Biboo {}", i.app_version),
                Record::Missing => "no install record".into(),
                Record::Corrupt(why) => format!("install record damaged ({why})"),
            };
            (
                d.status,
                d.cli,
                gpu,
                format!("not known: Biboo isn't running ({record})"),
                None,
                vec!["not known: Biboo isn't running".into()],
            )
        }
    };
    // The user's own Suwayomi isn't in Biboo's stack: only Biboo's services have logs.
    let external = matches!(
        settings::load(&paths.settings_file()),
        Ok(settings::Loaded::Existing { settings, .. }) if settings.uses_external_reader()
    );
    let services = compose::services(external);
    let (versions, containers) = match cli {
        Some(c) => collect_containers(Some(&CliDocker(c)), services).await,
        None => collect_containers::<CliDocker>(None, services).await,
    };
    Snapshot {
        app_version: env!("CARGO_PKG_VERSION").into(),
        launch_mode: launch_mode.into(),
        windows: windows_version().await,
        docker: describe_docker(&runtime, versions.as_ref()),
        gpu,
        setup,
        setup_error,
        problems,
        watcher_status: watcher_status(paths).await,
        containers,
        time_zone: crate::timezone::default_time_zone(),
    }
}

// ---------------------------------------------------------------- the report's files

pub struct Entry {
    pub name: String,
    pub bytes: Vec<u8>,
}

struct LogPick {
    files: Vec<Entry>,
    left_out: usize,
    cut: Option<String>,
    total: u64,
}

fn modified(p: &Path) -> SystemTime {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Crash files (all), then app and setup logs of the last `LOG_DAYS` days, newest first,
/// until `cap` bytes; the file that crosses the cap keeps its end.
fn pick_logs(dir: &Path, now: SystemTime, cap: u64) -> LogPick {
    let since = now
        .checked_sub(Duration::from_secs(LOG_DAYS * 24 * 3600))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut crashes = Vec::new();
    let mut logs = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if !p.is_file() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        if lower.starts_with(crate::crash::CRASH_PREFIX) && lower.ends_with(".txt") {
            crashes.push((modified(&p), name, p));
        } else if (lower.starts_with("app.") || lower.starts_with("setup."))
            && lower.ends_with(".log")
            && modified(&p) >= since
        {
            logs.push((modified(&p), name, p));
        }
    }
    crashes.sort_by(|a, b| b.0.cmp(&a.0));
    logs.sort_by(|a, b| b.0.cmp(&a.0));
    let mut pick = LogPick {
        files: Vec::new(),
        left_out: 0,
        cut: None,
        total: 0,
    };
    for (_, name, path) in crashes.into_iter().chain(logs) {
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let room = cap.saturating_sub(pick.total);
        if size <= room {
            if let Ok(bytes) = std::fs::read(&path) {
                pick.total += bytes.len() as u64;
                pick.files.push(Entry {
                    name: format!("logs/{name}"),
                    bytes,
                });
            }
        } else if room > 0 && pick.cut.is_none() {
            if let Some(bytes) = read_tail(&path, room) {
                pick.total += bytes.len() as u64;
                pick.files.push(Entry {
                    name: format!("logs/{name}"),
                    bytes,
                });
                pick.cut = Some(name);
            } else {
                pick.left_out += 1;
            }
        } else {
            pick.left_out += 1;
        }
    }
    pick
}

fn read_tail(path: &Path, n: u64) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(n))).ok()?;
    let mut buf = Vec::with_capacity(n as usize);
    f.take(n).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// Biboo's own files copied into the report (redacted). Nothing from the library.
fn copied_files(paths: &AppPaths) -> Vec<(&'static str, PathBuf, bool)> {
    vec![
        ("state/settings.json", paths.settings_file(), true),
        ("state/install.json", paths.install_file(), true),
        ("state/app-state.json", paths.app_state_file(), true),
        ("stack/docker-compose.yaml", paths.compose_file(), false),
        (
            "stack/translator-config.json",
            paths.translator_config(),
            true,
        ),
        ("stack/biboo-settings.json", paths.watcher_settings(), true),
    ]
}

/// All entries of the report, `report.txt` first.
pub fn build_entries(
    paths: &AppPaths,
    snap: &Snapshot,
    now: SystemTime,
    at: &DateTime<Local>,
    log_cap: u64,
) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut missing = Vec::new();

    let logs = pick_logs(&paths.logs, now, log_cap);
    let (log_count, log_total) = (logs.files.len(), logs.total);
    entries.extend(logs.files);

    let containers_line = match &snap.containers {
        Containers::NotAvailable => DOCKER_NOT_RUNNING.to_string(),
        Containers::Collected { logs, ps } => {
            for (svc, log) in logs {
                entries.push(Entry {
                    name: format!("containers/{svc}.log"),
                    bytes: log.clone().into_bytes(),
                });
            }
            entries.push(Entry {
                name: "containers/ps.txt".into(),
                bytes: ps.clone().into_bytes(),
            });
            format!("Container logs: included (last {CONTAINER_TAIL} lines of each service)")
        }
    };

    for (name, path, json) in copied_files(paths) {
        match std::fs::read(&path) {
            Ok(bytes) => entries.push(Entry {
                name: name.into(),
                bytes: redacted_copy(&bytes, json),
            }),
            Err(_) => missing.push(name),
        }
    }
    match &snap.watcher_status {
        Some(s) => entries.push(Entry {
            name: "watcher-status.json".into(),
            bytes: redacted_copy(s.as_bytes(), true),
        }),
        None => missing.push("watcher-status.json (the watcher didn't answer)"),
    }

    let settings = match settings::load(&paths.settings_file()) {
        Ok(settings::Loaded::Existing { settings, .. }) => Some(settings),
        _ => None,
    };
    let persisted: Option<Persisted> = fsutil::read_json(&paths.app_state_file()).ok().flatten();
    let ports = match (&settings, &persisted) {
        (Some(s), p) => format!(
            "reader {}, translator {}, watcher {}",
            s.advanced.reader_port,
            s.advanced.translator_port,
            p.as_ref()
                .map(|p| p.watcher_port.to_string())
                .unwrap_or_else(|| "unknown".into())
        ),
        (None, _) => "unknown (no settings yet)".into(),
    };
    let external = settings
        .as_ref()
        .filter(|s| s.uses_external_reader())
        .map(|s| s.advanced.external_reader.clone());
    let reader = match &external {
        // Address, version and login kind; never the password.
        Some(e) => format!(
            "your own Suwayomi at {}, version {}, {}",
            e.url,
            persisted
                .as_ref()
                .and_then(|p| p.external_reader_version.clone())
                .unwrap_or_else(|| "unknown".into()),
            if e.username.trim().is_empty() {
                "no login".to_string()
            } else {
                format!("login as {}", e.username.trim())
            }
        ),
        None => format!(
            "{} (channel {})",
            persisted
                .as_ref()
                .and_then(|p| p.reader_version.clone())
                .unwrap_or_else(|| "unknown".into()),
            settings
                .as_ref()
                .map(|s| s.reader_channel().as_str().to_string())
                .unwrap_or_else(|| "unknown".into())
        ),
    };
    let reader_folders = external.as_ref().map(|e| {
        let check = |l: &settings::Location, write: bool| match l.host_folder() {
            None => "checked by Docker".to_string(),
            Some(p) if !p.is_dir() => "not found".to_string(),
            Some(p) if write => {
                let probe = p.join(".biboo-report-check");
                match std::fs::write(&probe, b"").and_then(|_| std::fs::remove_file(&probe)) {
                    Ok(()) => "found, writable".to_string(),
                    Err(e) => format!("found, not writable ({e})"),
                }
            }
            Some(_) => "found".to_string(),
        };
        (
            format!(
                "{} ({})",
                e.downloads.describe(),
                check(&e.downloads, false)
            ),
            format!("{} ({})", e.local.describe(), check(&e.local, true)),
        )
    });
    let free = match fsutil::free_space(&paths.root) {
        Ok(b) => fsutil::human_bytes(b),
        Err(e) => format!("unknown ({e})"),
    };
    let logs_line = match (&logs.cut, logs.left_out) {
        (None, 0) => format!(
            "Logs: {log_count} files ({}), crash files and the last {LOG_DAYS} days",
            fsutil::human_bytes(log_total)
        ),
        (cut, left_out) => format!(
            "Logs: capped at {}: the newest are included ({log_count} files){}, {left_out} older files left out",
            fsutil::human_bytes(log_cap),
            cut.as_ref()
                .map(|c| format!(", only the end of {c}"))
                .unwrap_or_default()
        ),
    };

    let mut t = String::new();
    t.push_str("Biboo error report\n");
    t.push_str(&format!(
        "Created: {} ({})\n\n",
        at.format("%Y-%m-%d %H:%M:%S %:z"),
        snap.time_zone
    ));
    t.push_str("Included in this report:\n  report.txt (this summary)\n");
    for e in &entries {
        t.push_str(&format!("  {}\n", e.name));
    }
    if !missing.is_empty() {
        t.push_str("Not found on this PC:\n");
        for m in &missing {
            t.push_str(&format!("  {m}\n"));
        }
    }
    t.push_str(
        "The report contains series and chapter names (logs, watcher status) and folder paths on this PC.\n\
         Values of settings whose name contains password, token, secret, auth or cookie are replaced by <redacted>.\n\
         Not included: the library's database, pages and covers, and the reader's server.conf.\n\n",
    );
    for (k, v) in [
        ("Biboo version", snap.app_version.clone()),
        ("Launch mode", snap.launch_mode.clone()),
        ("Windows", snap.windows.clone()),
        ("Docker", snap.docker.clone()),
        ("GPU", snap.gpu.clone()),
        ("Ports", ports),
        ("Reader", reader),
        (
            "Reader downloads",
            reader_folders
                .as_ref()
                .map(|f| f.0.clone())
                .unwrap_or_else(|| "in Biboo's library".into()),
        ),
        (
            "Reader local source",
            reader_folders
                .as_ref()
                .map(|f| f.1.clone())
                .unwrap_or_else(|| "in Biboo's library".into()),
        ),
        (
            "Free disk on the data drive",
            format!("{free} ({})", paths.root.display()),
        ),
        ("Setup", snap.setup.clone()),
        (
            "Setup error",
            snap.setup_error.clone().unwrap_or_else(|| "none".into()),
        ),
    ] {
        t.push_str(&format!("{k}: {v}\n"));
    }
    if snap.problems.is_empty() {
        t.push_str("Problems: none\n");
    } else {
        t.push_str("Problems:\n");
        for p in &snap.problems {
            t.push_str(&format!("  - {p}\n"));
        }
    }
    t.push_str(&format!("{containers_line}\n"));
    if external.is_some() {
        t.push_str("Your own Suwayomi's container log is not included: Biboo doesn't run it.\n");
    }
    t.push_str(&format!("{logs_line}\n"));

    entries.insert(
        0,
        Entry {
            name: "report.txt".into(),
            bytes: t.into_bytes(),
        },
    );
    entries
}

/// Writes the zip next to its final name first, so a failed write leaves no report.
pub fn write_zip(dest: &Path, entries: &[Entry], at: &DateTime<Local>) -> std::io::Result<()> {
    let partial = dest.with_extension("zip.partial");
    let result = (|| -> std::io::Result<()> {
        let file = File::create(&partial)?;
        let mut zip = zip::ZipWriter::new(file);
        let mut options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        if let Ok(t) = zip::DateTime::from_date_and_time(
            at.year().clamp(1980, 2107) as u16,
            at.month() as u8,
            at.day() as u8,
            at.hour() as u8,
            at.minute() as u8,
            at.second() as u8,
        ) {
            options = options.last_modified_time(t);
        }
        for e in entries {
            zip.start_file(e.name.as_str(), options)
                .map_err(std::io::Error::other)?;
            zip.write_all(&e.bytes)?;
        }
        zip.finish().map_err(std::io::Error::other)?.sync_all()?;
        std::fs::rename(&partial, dest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

/// Makes the report and writes it to the Desktop (Documents without a Desktop folder).
pub async fn save(paths: &AppPaths, launch_mode: &str, app: Option<AppView>) -> AppResult<PathBuf> {
    let folder = choose_folder(dirs::desktop_dir(), dirs::document_dir())?;
    let snap = snapshot(paths, launch_mode, app).await;
    let at = Local::now();
    let dest = folder.join(report_file_name(&at));
    let (paths, d) = (paths.clone(), dest.clone());
    tokio::task::spawn_blocking(move || {
        let entries = build_entries(&paths, &snap, SystemTime::now(), &at, LOG_CAP_BYTES);
        write_zip(&d, &entries, &at)
    })
    .await
    .map_err(|e| AppError::internal(e.to_string()))?
    .map_err(|e| {
        AppError::new(
            ErrorCode::Io,
            format!("The report couldn't be saved to {}.", folder.display()),
        )
        .with_detail(e.to_string())
    })?;
    tracing::info!(target: "setup", report = %dest.display(), "error report saved");
    Ok(dest)
}

/// `Biboo.exe --save-report`: prints only the report's path (no newline), for the
/// installer; exit 1 with a plain message when it can't be written.
pub fn run_headless(paths: &AppPaths) -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            print!("The report couldn't be saved ({e}).");
            return 1;
        }
    };
    match rt.block_on(save(paths, "save-report (Biboo app not running)", None)) {
        Ok(p) => {
            print!("{}", p.display());
            let _ = std::io::stdout().flush();
            0
        }
        Err(e) => {
            print!(
                "{}{}",
                e.message,
                e.detail.map(|d| format!(" ({d})")).unwrap_or_default()
            );
            let _ = std::io::stdout().flush();
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct FakeDocker;

    impl Docker for FakeDocker {
        async fn versions(&self) -> (Option<String>, Option<String>) {
            (Some("28.5.1".into()), Some("2.40.0".into()))
        }
        async fn service_log(&self, service: &str) -> String {
            format!("{service} | started\n")
        }
        async fn ps(&self) -> String {
            "NAME  STATE\nbiboo-desktop-translator-1  running\n".into()
        }
    }

    fn snap(containers: Containers, docker: String) -> Snapshot {
        Snapshot {
            app_version: "0.1.0".into(),
            launch_mode: "app".into(),
            windows: "Microsoft Windows [Version 10.0.26200.1]".into(),
            docker,
            gpu: "NVIDIA GeForce RTX 3060, driver 581.15; translation on the GPU".into(),
            setup: "ready".into(),
            setup_error: None,
            problems: vec!["The translator stopped: exit 137".into()],
            watcher_status: Some(r#"{"state":"idle","queue":[],"apiToken":"abc"}"#.into()),
            containers,
            time_zone: "Europe/Berlin".into(),
        }
    }

    /// A data folder as an installed Biboo leaves it, with a library that must not end
    /// up in the report.
    fn data_folder(root: &Path) -> AppPaths {
        let paths = AppPaths::new(root);
        paths.ensure().unwrap();
        let library = root.join("library");
        std::fs::create_dir_all(library.join("local").join("Series A")).unwrap();
        std::fs::write(library.join("tachidesk.mv.db"), b"DATABASE").unwrap();
        std::fs::write(
            library.join("server.conf"),
            b"server.authPassword = \"hunter2\"",
        )
        .unwrap();
        std::fs::write(library.join("local/Series A/001.png"), b"PAGE").unwrap();
        let mut s = serde_json::to_value(settings::Settings::default()).unwrap();
        s["advanced"]["libraryDir"] = Value::String(library.to_string_lossy().into_owned());
        s["advanced"]["readerAuthPassword"] = Value::String("hunter2".into());
        std::fs::write(paths.settings_file(), serde_json::to_vec(&s).unwrap()).unwrap();
        let info = install_state::InstallInfo {
            app_version: "0.1.0".into(),
            stack_version: 1,
            settings_schema: 1,
            image_tags: BTreeMap::new(),
            installed_at: "2026-12-14T00:00:00Z".into(),
            previous: None,
        };
        install_state::save(&paths.install_file(), &info).unwrap();
        let persisted = Persisted {
            watcher_port: 4590,
            reader_version: Some("v2.1.1867".into()),
            ..Default::default()
        };
        fsutil::atomic_write_json(&paths.app_state_file(), &persisted).unwrap();
        std::fs::write(
            paths.compose_file(),
            "services:\n  suwayomi:\n    environment:\n      TZ: Europe/Berlin\n      AUTH_PASSWORD: hunter2\n      - \"COOKIE_SECRET=hunter2\"\n",
        )
        .unwrap();
        std::fs::write(
            paths.translator_config(),
            br#"{"translator":{"token":"hunter2","lang":"ENG"}}"#,
        )
        .unwrap();
        paths
    }

    fn unzip(path: &Path) -> Vec<(String, Vec<u8>)> {
        let mut a = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        (0..a.len())
            .map(|i| {
                let mut f = a.by_index(i).unwrap();
                let mut b = Vec::new();
                f.read_to_end(&mut b).unwrap();
                (f.name().unwrap().to_string(), b)
            })
            .collect()
    }

    fn text(entries: &[(String, Vec<u8>)], name: &str) -> String {
        let (_, b) = entries
            .iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("{name} missing"));
        String::from_utf8_lossy(b).into_owned()
    }

    fn write(paths: &AppPaths, s: &Snapshot, out: &Path, cap: u64) -> Vec<(String, Vec<u8>)> {
        let at = Local::now();
        let entries = build_entries(paths, s, SystemTime::now(), &at, cap);
        let dest = out.join(report_file_name(&at));
        write_zip(&dest, &entries, &at).unwrap();
        assert!(!dest.with_extension("zip.partial").exists());
        unzip(&dest)
    }

    #[tokio::test]
    async fn a_report_has_the_summary_logs_containers_and_state() {
        let dir = tempfile::tempdir().unwrap();
        let paths = data_folder(&dir.path().join("BibooDesktop"));
        std::fs::write(paths.logs.join("app.2026-12-14.log"), "INFO started\n").unwrap();
        std::fs::write(paths.logs.join("setup.2026-12-14.log"), "INFO setup\n").unwrap();
        std::fs::write(
            paths.logs.join("crash-20261214-101010-000.txt"),
            "Biboo crashed",
        )
        .unwrap();
        let (versions, containers) =
            collect_containers(Some(&FakeDocker), &compose::SERVICES).await;
        let runtime = RuntimeStatus {
            kind: RuntimeKind::DockerDesktop,
            state: RuntimeState::Running,
            checks: vec![],
            log_path: String::new(),
        };
        let s = snap(containers, describe_docker(&runtime, versions.as_ref()));
        let z = write(&paths, &s, dir.path(), LOG_CAP_BYTES);

        assert_eq!(z[0].0, "report.txt", "report.txt comes first");
        let r = text(&z, "report.txt");
        for field in [
            "Created: ",
            "(Europe/Berlin)",
            "Included in this report:",
            "Biboo version: 0.1.0",
            "Launch mode: app",
            "Windows: Microsoft Windows [Version 10.0.26200.1]",
            "Docker: Docker Desktop (running), engine 28.5.1, Compose 2.40.0",
            "GPU: NVIDIA GeForce RTX 3060, driver 581.15; translation on the GPU",
            "Ports: reader 4567, translator 8000, watcher 4590",
            "Reader: v2.1.1867 (channel ",
            "Free disk on the data drive: ",
            "Setup: ready",
            "Setup error: none",
            "  - The translator stopped: exit 137",
            "Container logs: included",
        ] {
            assert!(r.contains(field), "report.txt lacks {field:?}:\n{r}");
        }
        // The list at the top names what is in the zip.
        for (name, _) in &z[1..] {
            assert!(
                r.contains(&format!("  {name}\n")),
                "{name} not listed:\n{r}"
            );
        }
        for svc in compose::SERVICES {
            assert_eq!(
                text(&z, &format!("containers/{svc}.log")),
                format!("{svc} | started\n")
            );
        }
        assert!(text(&z, "containers/ps.txt").contains("translator-1"));
        assert!(text(&z, "logs/app.2026-12-14.log").contains("started"));
        assert!(text(&z, "logs/setup.2026-12-14.log").contains("setup"));
        assert!(text(&z, "logs/crash-20261214-101010-000.txt").contains("crashed"));
        for name in [
            "state/settings.json",
            "state/install.json",
            "state/app-state.json",
            "stack/docker-compose.yaml",
            "stack/translator-config.json",
            "watcher-status.json",
        ] {
            text(&z, name);
        }
    }

    #[test]
    fn secrets_and_the_library_stay_out() {
        let dir = tempfile::tempdir().unwrap();
        let paths = data_folder(&dir.path().join("BibooDesktop"));
        let s = snap(Containers::NotAvailable, "none found (missing)".into());
        let z = write(&paths, &s, dir.path(), LOG_CAP_BYTES);
        for (name, bytes) in &z {
            let t = String::from_utf8_lossy(bytes);
            assert!(!t.contains("hunter2"), "{name} leaks a secret:\n{t}");
            assert!(!t.contains("\"abc\""), "{name} leaks the watcher token");
            assert!(
                !t.contains("DATABASE") && !t.contains("PAGE"),
                "{name} has library data"
            );
            assert!(
                !name.contains("server.conf") && !name.ends_with(".db") && !name.ends_with(".png"),
                "{name}"
            );
        }
        let compose_file = text(&z, "stack/docker-compose.yaml");
        assert!(
            compose_file.contains("AUTH_PASSWORD: <redacted>"),
            "{compose_file}"
        );
        assert!(
            compose_file.contains("TZ: Europe/Berlin"),
            "only secrets: {compose_file}"
        );
        assert!(text(&z, "stack/translator-config.json").contains("\"lang\": \"ENG\""));
        assert!(text(&z, "state/settings.json").contains("<redacted>"));
    }

    #[test]
    fn without_docker_the_report_is_still_written() {
        let dir = tempfile::tempdir().unwrap();
        // A first install that failed early: only the logs folder exists.
        let paths = AppPaths::new(dir.path().join("BibooDesktop"));
        std::fs::create_dir_all(&paths.logs).unwrap();
        std::fs::write(
            paths.logs.join("app.2026-12-14.log"),
            "ERROR docker missing\n",
        )
        .unwrap();
        let mut s = snap(Containers::NotAvailable, "none found (missing)".into());
        s.watcher_status = None;
        let z = write(&paths, &s, dir.path(), LOG_CAP_BYTES);
        let r = text(&z, "report.txt");
        assert!(
            r.contains("Container logs: not available (Docker is not running)"),
            "{r}"
        );
        assert!(
            r.contains("Not found on this PC:\n  state/settings.json"),
            "{r}"
        );
        assert!(r.contains("Ports: unknown"), "{r}");
        assert!(!z.iter().any(|(n, _)| n.starts_with("containers/")));
        assert!(text(&z, "logs/app.2026-12-14.log").contains("docker missing"));
    }

    #[test]
    fn logs_are_capped_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path().join("BibooDesktop"));
        std::fs::create_dir_all(&paths.logs).unwrap();
        let now = SystemTime::now();
        let age = |days: u64, hours: u64| now - Duration::from_secs(days * 86_400 + hours * 3600);
        for (name, size, at) in [
            ("app.2026-12-14.log", 600, age(0, 1)),
            ("app.2026-12-13.log", 600, age(1, 0)),
            ("setup.2026-12-12.log", 600, age(2, 0)),
            ("app.2026-12-01.log", 10, age(13, 0)),
        ] {
            let p = paths.logs.join(name);
            std::fs::write(&p, "x".repeat(size - 4) + "END\n").unwrap();
            File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(at)
                .unwrap();
        }
        let s = snap(Containers::NotAvailable, String::new());
        let z = write(&paths, &s, dir.path(), 1_000);
        let total: usize = z
            .iter()
            .filter(|(n, _)| n.starts_with("logs/"))
            .map(|(_, b)| b.len())
            .sum();
        assert!(total <= 1_000, "{total}");
        assert_eq!(
            text(&z, "logs/app.2026-12-14.log").len(),
            600,
            "the newest is whole"
        );
        let cut = text(&z, "logs/app.2026-12-13.log");
        assert_eq!(cut.len(), 400);
        assert!(cut.ends_with("END\n"), "the end of a cut log is kept");
        assert!(!z.iter().any(|(n, _)| n == "logs/setup.2026-12-12.log"));
        assert!(
            !z.iter().any(|(n, _)| n == "logs/app.2026-12-01.log"),
            "older than 3 days"
        );
        let r = text(&z, "report.txt");
        assert!(r.contains("Logs: capped at 1 KB"), "{r}");
        assert!(r.contains("1 older files left out"), "{r}");
    }

    #[test]
    fn the_file_name_and_folder() {
        let at = chrono::TimeZone::with_ymd_and_hms(&Local, 2026, 12, 4, 9, 5, 7).unwrap();
        assert_eq!(report_file_name(&at), "Biboo-report-20261204-090507.zip");
        let dir = tempfile::tempdir().unwrap();
        let (desk, docs) = (dir.path().join("Desktop"), dir.path().join("Documents"));
        std::fs::create_dir_all(&docs).unwrap();
        assert_eq!(
            choose_folder(Some(desk.clone()), Some(docs.clone())).unwrap(),
            docs
        );
        std::fs::create_dir_all(&desk).unwrap();
        assert_eq!(
            choose_folder(Some(desk.clone()), Some(docs.clone())).unwrap(),
            desk
        );
        let none = dir.path().join("nothing");
        assert!(choose_folder(Some(none.clone()), Some(none)).is_err());
        assert!(choose_folder(None, None).is_err());
    }

    #[test]
    fn secret_keys() {
        for k in [
            "password",
            "AUTH_PASSWORD",
            "apiToken",
            "client_secret",
            "Authorization",
            "SESSION_COOKIE",
        ] {
            assert!(is_secret_key(k), "{k}");
        }
        for k in ["TZ", "readerPort", "libraryDir", "image"] {
            assert!(!is_secret_key(k), "{k}");
        }
        assert_eq!(
            redact_text("a: 1\r\n  - TOKEN=x\nb=2"),
            "a: 1\r\n  - TOKEN= <redacted>\nb=2"
        );
    }

    #[tokio::test]
    async fn a_report_describes_the_users_own_suwayomi_without_its_password() {
        let dir = tempfile::tempdir().unwrap();
        let paths = data_folder(&dir.path().join("BibooDesktop"));
        let local = dir.path().join("their-local");
        std::fs::create_dir_all(&local).unwrap();
        let mut s: Value =
            serde_json::from_slice(&std::fs::read(paths.settings_file()).unwrap()).unwrap();
        s["advanced"]["readerMode"] = "external".into();
        s["advanced"]["externalReader"] = serde_json::json!({
            "url": "http://localhost:4567",
            "username": "me",
            "password": "s3cret-pw",
            "downloads": {"kind": "volume", "volume": "suwayomi_data", "subpath": "downloads"},
            "local": {"kind": "folder", "path": local.to_string_lossy()}
        });
        std::fs::write(paths.settings_file(), serde_json::to_vec(&s).unwrap()).unwrap();
        let mut p: Persisted = fsutil::read_json(&paths.app_state_file()).unwrap().unwrap();
        p.external_reader_version = Some("v2.0.1727".into());
        fsutil::atomic_write_json(&paths.app_state_file(), &p).unwrap();

        let (_, containers) = collect_containers(Some(&FakeDocker), compose::services(true)).await;
        let s = snap(containers, "Docker Desktop (running)".into());
        let z = write(&paths, &s, dir.path(), LOG_CAP_BYTES);
        let r = text(&z, "report.txt");
        assert!(r.contains("Reader: your own Suwayomi at http://localhost:4567, version v2.0.1727, login as me"), "{r}");
        assert!(r.contains("Reader downloads: Docker volume suwayomi_data, folder downloads (checked by Docker)"), "{r}");
        assert!(r.contains("(found, writable)"), "{r}");
        assert!(r.contains("container log is not included"), "{r}");
        assert!(z.iter().all(|(n, _)| n != "containers/suwayomi.log"));
        assert!(
            z.iter()
                .all(|(_, b)| !String::from_utf8_lossy(b).contains("s3cret-pw")),
            "the password stays out"
        );
        assert_eq!(
            std::fs::read_dir(&local).unwrap().count(),
            0,
            "the write check leaves nothing"
        );
    }
}
