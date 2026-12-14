//! Finding a usable container runtime.
//!
//! Order: `docker info` on PATH -> Docker Desktop installed but stopped (start it, wait)
//! -> Docker Engine inside WSL (`wsl -e docker info`; then every docker call goes through
//! `wsl -e`) -> none. Compose v2+ (`docker compose version`) is required.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;
use tokio::process::Command;

use crate::error::{AppError, ErrorCode};
use crate::process::{self, CmdError, CmdOutput};
use crate::types::{Check, RuntimeKind, RuntimeState, RuntimeStatus};

pub const DOCKER_DOWNLOAD_URL: &str = "https://www.docker.com/products/docker-desktop/";

const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const START_WAIT: Duration = Duration::from_secs(240);

/// How docker commands are run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerCli {
    /// `docker ...` on the Windows PATH (Docker Desktop or a native engine).
    Native,
    /// `wsl -e docker ...`: an engine that only exists inside the default WSL distro.
    Wsl,
}

impl DockerCli {
    pub fn command<I, S>(&self, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        match self {
            DockerCli::Native => {
                let mut c = process::command("docker");
                c.args(args);
                c
            }
            DockerCli::Wsl => {
                let mut c = process::command("wsl");
                c.args(["-e", "docker"]).args(args);
                c
            }
        }
    }

    pub async fn run<I, S>(&self, args: I, timeout: Duration) -> Result<CmdOutput, CmdError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        process::run_cmd(self.command(args), timeout).await
    }

    /// A host path as the engine sees it (bind mounts, `-f` files).
    pub fn host_path(&self, p: &Path) -> String {
        match self {
            DockerCli::Native => p.to_string_lossy().into_owned(),
            DockerCli::Wsl => crate::paths::to_wsl_path(p),
        }
    }
}

// ------------------------------------------------------------------ parsing

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfoProbe {
    Running {
        server_version: String,
        operating_system: String,
    },
    /// The CLI exists but the engine is not answering.
    DaemonDown(String),
    /// No docker command (on PATH, or inside WSL).
    CliMissing(String),
    /// Runtime present but cannot work on this PC (WSL/virtualization off).
    Unusable(String),
    /// WSL itself is missing or has no Linux distribution.
    NoWsl(String),
    Failed(String),
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct InfoJson {
    #[serde(default)]
    server_version: String,
    #[serde(default)]
    operating_system: String,
    #[serde(default)]
    server_errors: Option<Vec<String>>,
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    let h = haystack.to_ascii_lowercase();
    needles.iter().any(|n| h.contains(&n.to_ascii_lowercase()))
}

const UNUSABLE_MARKERS: &[&str] = &[
    "virtual machine platform",
    "virtualization",
    "hcs_e_hyperv_not_installed",
    "wsl 2 requires",
    "wsl2 is not supported",
    "please enable",
    "hyper-v",
    "the wsl distribution",
    "wsl kernel",
];

const DAEMON_DOWN_MARKERS: &[&str] = &[
    "error during connect",
    "cannot connect to the docker daemon",
    "failed to connect to the docker api",
    "the system cannot find the file specified",
    "is the docker daemon running",
    "docker desktop is starting",
    "docker desktop is not running",
];

const NO_WSL_MARKERS: &[&str] = &[
    "has no installed distributions",
    "no installed distributions",
    "windows subsystem for linux is not installed",
    "wsl is not installed",
    "the windows subsystem for linux optional component is not enabled",
];

pub fn parse_docker_info(result: &Result<CmdOutput, CmdError>) -> InfoProbe {
    let out = match result {
        Err(CmdError::NotFound) => {
            return InfoProbe::CliMissing("docker: command not found".into())
        }
        Err(CmdError::TimedOut(d)) => {
            return InfoProbe::DaemonDown(format!("docker info timed out after {}s", d.as_secs()))
        }
        Err(CmdError::Io(e)) => return InfoProbe::Failed(e.to_string()),
        Ok(out) => out,
    };
    let text = out.combined();
    if contains_any(
        &text,
        &["is not recognized as an internal or external command"],
    ) {
        return InfoProbe::CliMissing(text);
    }
    if contains_any(
        &text,
        &[
            "execvpe(docker) failed",
            "docker: not found",
            "command not found",
        ],
    ) {
        return InfoProbe::CliMissing(text);
    }
    if contains_any(&text, NO_WSL_MARKERS) {
        return InfoProbe::NoWsl(text);
    }
    let json = out
        .stdout
        .lines()
        .find(|l| l.trim_start().starts_with('{'))
        .and_then(|l| serde_json::from_str::<InfoJson>(l).ok())
        .unwrap_or_default();
    let server_errors = json.server_errors.clone().unwrap_or_default().join("; ");
    if out.success() && !json.server_version.is_empty() && server_errors.is_empty() {
        return InfoProbe::Running {
            server_version: json.server_version,
            operating_system: json.operating_system,
        };
    }
    let all = format!("{text}\n{server_errors}");
    if contains_any(&all, UNUSABLE_MARKERS) {
        return InfoProbe::Unusable(all.trim().to_string());
    }
    if contains_any(&all, DAEMON_DOWN_MARKERS) || !server_errors.is_empty() {
        return InfoProbe::DaemonDown(all.trim().to_string());
    }
    InfoProbe::Failed(all.trim().to_string())
}

/// `docker compose version --short` -> (major, minor, patch). Accepts `v2.40.3-desktop.1`,
/// `5.7.1`, or the long form `Docker Compose version v5.7.1`.
pub fn parse_compose_version(stdout: &str) -> Option<(u64, u64, u64)> {
    let token = stdout
        .split_whitespace()
        .find(|t| {
            t.trim_start_matches('v')
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
        })?
        .trim_start_matches('v')
        .trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
    let core = token.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
    let major = parts.next()??;
    let minor = parts.next().flatten().unwrap_or(0);
    let patch = parts.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

pub fn compose_ok(v: Option<(u64, u64, u64)>) -> bool {
    matches!(v, Some((major, _, _)) if major >= 2)
}

// ------------------------------------------------------------------ detection

pub struct Detection {
    pub status: RuntimeStatus,
    pub cli: Option<DockerCli>,
    pub error: Option<AppError>,
}

pub fn docker_desktop_exe() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for var in ["ProgramFiles", "ProgramW6432", "LOCALAPPDATA"] {
        if let Ok(base) = std::env::var(var) {
            candidates.push(
                Path::new(&base)
                    .join("Docker")
                    .join("Docker")
                    .join("Docker Desktop.exe"),
            );
        }
    }
    candidates.into_iter().find(|p| p.exists())
}

pub fn missing_error() -> AppError {
    AppError::new(
        ErrorCode::RuntimeMissing,
        "Biboo uses Docker to run its translator, and it isn't installed on this PC. Install Docker Desktop, then click Try again.",
    )
}

fn stopped_error(detail: &str) -> AppError {
    AppError::new(
        ErrorCode::RuntimeStopped,
        "Docker didn't start. Open Docker Desktop once, finish anything it asks, then click Try again.",
    )
    .with_detail(detail)
}

fn unusable_error(reason: &str) -> AppError {
    let message = if contains_any(reason, &["virtualization", "hyper-v", "hcs_e_hyperv"]) {
        "Docker can't run because virtualization is turned off on this PC. Turn it on in the PC's BIOS settings, then click Try again."
    } else if contains_any(reason, &["virtual machine platform", "wsl"]) {
        "Docker can't run because a Windows feature it needs (WSL 2) is turned off. Turn it on, restart the PC, then click Try again."
    } else {
        "Docker is installed but can't run on this PC right now. Click Show details for the reason."
    };
    AppError::new(ErrorCode::RuntimeUnusable, message).with_detail(reason)
}

fn compose_missing_error(detail: &str) -> AppError {
    AppError::new(
        ErrorCode::RuntimeUnusable,
        "Docker is installed, but a part Biboo needs (Docker Compose) is missing or too old. Update Docker Desktop, then click Try again.",
    )
    .with_detail(detail)
}

fn short(s: &str) -> String {
    let line = s
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if line.chars().count() > 240 {
        format!("{}…", line.chars().take(240).collect::<String>())
    } else {
        line.to_string()
    }
}

async fn info(cli: DockerCli) -> InfoProbe {
    parse_docker_info(
        &cli.run(["info", "--format", "{{json .}}"], PROBE_TIMEOUT)
            .await,
    )
}

/// Detects (and, when `try_start`, starts) the runtime. `on_state` is told when Biboo
/// begins waiting for Docker Desktop to start, so the window can show "starting".
pub async fn detect(
    log_path: &str,
    try_start: bool,
    on_state: &(dyn Fn(RuntimeStatus) + Send + Sync),
) -> Detection {
    let mut checks: Vec<Check> = Vec::new();
    let status = |kind, state, checks: &Vec<Check>| RuntimeStatus {
        kind,
        state,
        checks: checks.clone(),
        log_path: log_path.to_string(),
    };

    // 1. docker on PATH.
    let native = info(DockerCli::Native).await;
    checks.push(Check {
        name: "docker info".into(),
        result: describe(&native),
    });
    let desktop_exe = docker_desktop_exe();
    checks.push(Check {
        name: "Docker Desktop".into(),
        result: desktop_exe
            .as_ref()
            .map(|p| format!("installed at {}", p.display()))
            .unwrap_or_else(|| "not installed".into()),
    });

    let mut native_state = native.clone();
    let mut desktop_reason = String::new();
    if let InfoProbe::Running { .. } = native_state {
    } else if desktop_exe.is_some()
        && matches!(
            native_state,
            InfoProbe::DaemonDown(_) | InfoProbe::CliMissing(_) | InfoProbe::Failed(_)
        )
    {
        // 2. Docker Desktop installed but stopped.
        if try_start {
            on_state(status(
                RuntimeKind::DockerDesktop,
                RuntimeState::Starting,
                &checks,
            ));
            let started = start_docker_desktop(desktop_exe.as_deref()).await;
            checks.push(Check {
                name: "start Docker Desktop".into(),
                result: started.clone(),
            });
            let deadline = Instant::now() + START_WAIT;
            loop {
                native_state = info(DockerCli::Native).await;
                if matches!(
                    native_state,
                    InfoProbe::Running { .. } | InfoProbe::Unusable(_)
                ) {
                    break;
                }
                if Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            checks.push(Check {
                name: "docker info (after start)".into(),
                result: describe(&native_state),
            });
        }
        desktop_reason = describe(&native_state);
    }

    if let InfoProbe::Running {
        operating_system, ..
    } = &native_state
    {
        let kind = if operating_system.contains("Docker Desktop") || desktop_exe.is_some() {
            RuntimeKind::DockerDesktop
        } else {
            RuntimeKind::DockerEngine
        };
        return finish(DockerCli::Native, kind, checks, log_path).await;
    }
    if let InfoProbe::Unusable(reason) = &native_state {
        return Detection {
            status: status(RuntimeKind::DockerDesktop, RuntimeState::Unusable, &checks),
            cli: None,
            error: Some(unusable_error(reason)),
        };
    }

    // 3. Docker Engine inside WSL.
    let mut wsl = info(DockerCli::Wsl).await;
    checks.push(Check {
        name: "wsl -e docker info".into(),
        result: describe(&wsl),
    });
    if matches!(wsl, InfoProbe::DaemonDown(_)) && try_start {
        // Root inside WSL needs no Windows admin rights.
        let r = process::run(
            "wsl",
            [
                "-u",
                "root",
                "-e",
                "sh",
                "-c",
                "service docker start || systemctl start docker",
            ],
            Duration::from_secs(60),
        )
        .await;
        checks.push(Check {
            name: "start docker in WSL".into(),
            result: match &r {
                Ok(o) => short(&o.combined()),
                Err(e) => e.to_string(),
            },
        });
        tokio::time::sleep(Duration::from_secs(3)).await;
        wsl = info(DockerCli::Wsl).await;
        checks.push(Check {
            name: "wsl -e docker info (after start)".into(),
            result: describe(&wsl),
        });
    }
    if let InfoProbe::Running { .. } = wsl {
        return finish(DockerCli::Wsl, RuntimeKind::DockerInWsl, checks, log_path).await;
    }

    // 4. Nothing usable.
    if desktop_exe.is_some() {
        return Detection {
            status: status(RuntimeKind::DockerDesktop, RuntimeState::Stopped, &checks),
            cli: None,
            error: Some(stopped_error(&desktop_reason)),
        };
    }
    match (&native, &wsl) {
        (InfoProbe::DaemonDown(r), _) => Detection {
            status: status(RuntimeKind::DockerEngine, RuntimeState::Stopped, &checks),
            cli: None,
            error: Some(stopped_error(r)),
        },
        (_, InfoProbe::DaemonDown(r)) => Detection {
            status: status(RuntimeKind::DockerInWsl, RuntimeState::Stopped, &checks),
            cli: None,
            error: Some(stopped_error(r)),
        },
        (_, InfoProbe::Unusable(r)) => Detection {
            status: status(RuntimeKind::DockerInWsl, RuntimeState::Unusable, &checks),
            cli: None,
            error: Some(unusable_error(r)),
        },
        _ => Detection {
            status: status(RuntimeKind::None, RuntimeState::Missing, &checks),
            cli: None,
            error: Some(missing_error()),
        },
    }
}

async fn finish(
    cli: DockerCli,
    kind: RuntimeKind,
    mut checks: Vec<Check>,
    log_path: &str,
) -> Detection {
    let r = cli
        .run(["compose", "version", "--short"], PROBE_TIMEOUT)
        .await;
    let (version, detail) = match &r {
        Ok(o) if o.success() => (
            parse_compose_version(&o.stdout),
            o.stdout.trim().to_string(),
        ),
        Ok(o) => (None, short(&o.combined())),
        Err(e) => (None, e.to_string()),
    };
    checks.push(Check {
        name: "docker compose version".into(),
        result: if detail.is_empty() {
            "no output".into()
        } else {
            detail.clone()
        },
    });
    let status = RuntimeStatus {
        kind,
        state: RuntimeState::Running,
        checks,
        log_path: log_path.to_string(),
    };
    if !compose_ok(version) {
        return Detection {
            status: RuntimeStatus {
                state: RuntimeState::Unusable,
                ..status
            },
            cli: None,
            error: Some(compose_missing_error(&detail)),
        };
    }
    Detection {
        status,
        cli: Some(cli),
        error: None,
    }
}

fn describe(p: &InfoProbe) -> String {
    match p {
        InfoProbe::Running {
            server_version,
            operating_system,
        } => format!("running (engine {server_version}, {operating_system})"),
        InfoProbe::DaemonDown(r) => format!("not running: {}", short(r)),
        InfoProbe::CliMissing(r) => format!("command not found: {}", short(r)),
        InfoProbe::Unusable(r) => format!("can't run: {}", short(r)),
        InfoProbe::NoWsl(r) => format!("WSL missing: {}", short(r)),
        InfoProbe::Failed(r) => format!("failed: {}", short(r)),
    }
}

/// `docker desktop start` (Docker Desktop 4.37+), falling back to launching the app.
async fn start_docker_desktop(exe: Option<&Path>) -> String {
    match process::run(
        "docker",
        ["desktop", "start", "--detach"],
        Duration::from_secs(60),
    )
    .await
    {
        Ok(o) if o.success() => return "docker desktop start: ok".into(),
        Ok(o) => {
            tracing::info!(out = %short(&o.combined()), "docker desktop start failed; launching the app")
        }
        Err(e) => tracing::info!(%e, "docker desktop start unavailable; launching the app"),
    }
    if let Some(exe) = exe {
        let mut cmd = std::process::Command::new(exe);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        match cmd.spawn() {
            Ok(_) => format!("launched {}", exe.display()),
            Err(e) => format!("could not launch Docker Desktop: {e}"),
        }
    } else {
        "Docker Desktop not found".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(code: i32, stdout: &str, stderr: &str) -> Result<CmdOutput, CmdError> {
        Ok(CmdOutput {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        })
    }

    // Captured on this machine (Docker Desktop 4.100.1, engine 29.9.3), trimmed to the
    // fields the parser reads.
    const INFO_RUNNING: &str = r#"{"ServerVersion":"29.9.3","OperatingSystem":"Docker Desktop","OSType":"linux","Driver":"overlay2","NCPU":16,"ServerErrors":null,"ClientInfo":{"Version":"29.9.3"}}"#;

    #[test]
    fn running_docker_desktop() {
        assert_eq!(
            parse_docker_info(&out(0, INFO_RUNNING, "")),
            InfoProbe::Running {
                server_version: "29.9.3".into(),
                operating_system: "Docker Desktop".into()
            }
        );
    }

    #[test]
    fn docker_desktop_stopped() {
        // Docker 28+ wording, and the older "error during connect" wording.
        let new = r#"{"ServerVersion":"","ServerErrors":["failed to connect to the docker API at npipe:////./pipe/dockerDesktopLinuxEngine; check if the path is correct and if the daemon is running: open //./pipe/dockerDesktopLinuxEngine: The system cannot find the file specified."],"ClientInfo":{"Version":"29.9.3"}}"#;
        assert!(matches!(
            parse_docker_info(&out(1, new, "")),
            InfoProbe::DaemonDown(_)
        ));
        let old = "error during connect: Get \"http://%2F%2F.%2Fpipe%2FdockerDesktopLinuxEngine/v1.47/info\": open //./pipe/dockerDesktopLinuxEngine: The system cannot find the file specified.";
        assert!(matches!(
            parse_docker_info(&out(1, "", old)),
            InfoProbe::DaemonDown(_)
        ));
        let wsl = "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?";
        assert!(matches!(
            parse_docker_info(&out(1, "", wsl)),
            InfoProbe::DaemonDown(_)
        ));
    }

    #[test]
    fn docker_not_found() {
        assert!(matches!(
            parse_docker_info(&Err(CmdError::NotFound)),
            InfoProbe::CliMissing(_)
        ));
        // cmd.exe wording (captured on this machine).
        let cmd = "'docker' is not recognized as an internal or external command,\r\noperable program or batch file.";
        assert!(matches!(
            parse_docker_info(&out(1, "", cmd)),
            InfoProbe::CliMissing(_)
        ));
        // `wsl -e docker info` in a distro without docker (captured on this machine).
        let wsl = "<3>WSL (140573 - Relay) ERROR: CreateProcessCommon:818: execvpe(docker) failed: No such file or directory";
        assert!(matches!(
            parse_docker_info(&out(1, "", wsl)),
            InfoProbe::CliMissing(_)
        ));
    }

    #[test]
    fn wsl_without_distro_or_virtualization() {
        let none = "Windows Subsystem for Linux has no installed distributions.\r\nDistributions can be installed by visiting the Microsoft Store";
        assert!(matches!(
            parse_docker_info(&out(1, "", none)),
            InfoProbe::NoWsl(_)
        ));
        let virt = "WSL 2 requires an update to its kernel component. Please enable the Virtual Machine Platform Windows feature and ensure virtualization is enabled in the BIOS.";
        let p = parse_docker_info(&out(1, "", virt));
        assert!(matches!(p, InfoProbe::Unusable(_)));
        if let InfoProbe::Unusable(r) = p {
            assert!(unusable_error(&r).message.contains("virtualization"));
        }
    }

    #[test]
    fn compose_versions() {
        // Captured on this machine.
        assert_eq!(parse_compose_version("5.7.1\n"), Some((5, 7, 1)));
        assert_eq!(
            parse_compose_version("Docker Compose version v5.7.1"),
            Some((5, 7, 1))
        );
        assert_eq!(parse_compose_version("v2.40.3-desktop.1"), Some((2, 40, 3)));
        assert_eq!(
            parse_compose_version("docker-compose version 1.29.2, build 5becea4c"),
            Some((1, 29, 2))
        );
        assert!(compose_ok(parse_compose_version("2.20.0")));
        assert!(!compose_ok(parse_compose_version("1.29.2")));
        assert!(!compose_ok(parse_compose_version(
            "docker: 'compose' is not a docker command."
        )));
    }

    #[test]
    fn wsl_cli_wraps_commands() {
        let c = DockerCli::Wsl.command(["info"]);
        let std = c.as_std();
        assert_eq!(std.get_program(), "wsl");
        let args: Vec<_> = std
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-e", "docker", "info"]);
        assert_eq!(DockerCli::Wsl.host_path(Path::new(r"C:\a\b")), "/mnt/c/a/b");
    }
}
