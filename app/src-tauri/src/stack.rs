//! `docker compose` operations on the generated stack.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::error::{AppError, AppResult, ErrorCode};
use crate::process::{self, CmdError, CmdOutput};
use crate::runtime::DockerCli;

#[derive(Debug, Clone)]
pub struct Stack {
    pub cli: DockerCli,
    pub project: String,
    /// Compose file as the engine sees it.
    pub file: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceState {
    pub service: String,
    pub state: String,
    pub health: String,
    pub exit_code: i64,
}

impl ServiceState {
    pub fn running(&self) -> bool {
        self.state == "running"
    }
    pub fn healthy(&self) -> bool {
        self.running() && self.health != "unhealthy"
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PsRow {
    #[serde(default)]
    service: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    health: String,
    #[serde(default)]
    exit_code: i64,
}

/// `docker compose ps --format json`: NDJSON on compose 2.21+, a JSON array before that.
pub fn parse_ps(stdout: &str) -> Vec<ServiceState> {
    let t = stdout.trim();
    let rows: Vec<PsRow> = if t.starts_with('[') {
        serde_json::from_str(t).unwrap_or_default()
    } else {
        t.lines()
            .filter_map(|l| serde_json::from_str(l.trim()).ok())
            .collect()
    };
    rows.into_iter()
        .map(|r| ServiceState {
            service: r.service,
            state: r.state.to_ascii_lowercase(),
            health: r.health.to_ascii_lowercase(),
            exit_code: r.exit_code,
        })
        .collect()
}

/// Build progress from `--progress plain` lines like `#7 [translator 3/12] RUN ...`.
pub fn parse_build_step(line: &str) -> Option<(u64, u64)> {
    let open = line.find('[')?;
    let close = line[open..].find(']')? + open;
    let inner = &line[open + 1..close];
    let frac = inner.split_whitespace().last()?;
    let (a, b) = frac.split_once('/')?;
    let (a, b) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (b > 0 && a <= b).then_some((a, b))
}

fn cmd_err(context: &str, e: CmdError) -> AppError {
    AppError::new(
        ErrorCode::Internal,
        "Biboo couldn't control the translator.",
    )
    .with_detail(format!("{context}: {e}"))
}

fn check(context: &str, r: Result<CmdOutput, CmdError>) -> AppResult<CmdOutput> {
    match r {
        Ok(o) if o.success() => Ok(o),
        Ok(o) => {
            let text = o.combined();
            if text.contains("port is already allocated")
                || text.contains("address already in use")
                || text.contains("Only one usage of each socket address")
            {
                return Err(AppError::new(
                    ErrorCode::PortInUse,
                    "Another program is using a number Biboo needs.",
                )
                .with_detail(text));
            }
            if text
                .to_ascii_lowercase()
                .contains("no space left on device")
            {
                return Err(AppError::new(
                    ErrorCode::DiskFull,
                    "Your disk is full. Free up some space and try again.",
                )
                .with_detail(text));
            }
            Err(AppError::new(
                ErrorCode::Internal,
                "Biboo couldn't control the translator.",
            )
            .with_detail(format!("{context}: {text}")))
        }
        Err(e) => Err(cmd_err(context, e)),
    }
}

impl Stack {
    pub fn new(cli: DockerCli, project: &str, compose_file: &Path) -> Self {
        Self {
            cli,
            project: project.into(),
            file: cli.host_path(compose_file),
        }
    }

    fn base_args(&self) -> Vec<String> {
        vec![
            "compose".into(),
            "-p".into(),
            self.project.clone(),
            "-f".into(),
            self.file.clone(),
        ]
    }

    pub async fn compose(&self, args: &[&str], timeout: Duration) -> AppResult<CmdOutput> {
        let mut a = self.base_args();
        a.extend(args.iter().map(|s| s.to_string()));
        let ctx = format!("docker compose {}", args.join(" "));
        tracing::debug!(target: "setup", "{ctx}");
        check(&ctx, self.cli.run(&a, timeout).await)
    }

    pub async fn config_check(&self) -> AppResult<()> {
        self.compose(&["config", "--quiet"], Duration::from_secs(60))
            .await
            .map(|_| ())
    }

    pub async fn ps(&self) -> AppResult<Vec<ServiceState>> {
        let o = self
            .compose(&["ps", "-a", "--format", "json"], Duration::from_secs(60))
            .await?;
        Ok(parse_ps(&o.stdout))
    }

    pub async fn up(&self, services: &[&str], force_recreate: bool) -> AppResult<()> {
        let mut args = vec!["up", "-d", "--no-build", "--remove-orphans"];
        if force_recreate {
            args.push("--force-recreate");
        }
        args.extend_from_slice(services);
        self.compose(&args, Duration::from_secs(900))
            .await
            .map(|_| ())
    }

    pub async fn restart(&self, service: &str) -> AppResult<()> {
        self.compose(&["restart", service], Duration::from_secs(300))
            .await
            .map(|_| ())
    }

    pub async fn stop(&self, services: &[&str]) -> AppResult<()> {
        let mut args = vec!["stop"];
        args.extend_from_slice(services);
        self.compose(&args, Duration::from_secs(300))
            .await
            .map(|_| ())
    }

    /// Stops and removes the containers. Volumes are never removed (all data is bind-mounted
    /// anyway); `remove_images` also deletes the images (uninstall with "delete library").
    pub async fn down(&self, remove_images: bool) -> AppResult<()> {
        let mut args = vec!["down", "--remove-orphans"];
        if remove_images {
            args.extend(["--rmi", "all"]);
        }
        self.compose(&args, Duration::from_secs(600))
            .await
            .map(|_| ())
    }

    pub async fn pull(&self, services: &[&str]) -> AppResult<()> {
        let mut args = vec!["pull", "--quiet"];
        args.extend_from_slice(services);
        self.compose(&args, Duration::from_secs(3600))
            .await
            .map(|_| ())
            .map_err(|e| pull_error(services, e))
    }

    /// Builds one service, reporting `(done, total)` build steps.
    pub async fn build(
        &self,
        service: &str,
        on_step: &mut (dyn FnMut(u64, u64) + Send),
    ) -> AppResult<()> {
        let mut a = self.base_args();
        a.extend([
            "--progress".to_string(),
            "plain".into(),
            "build".into(),
            service.to_string(),
        ]);
        let cmd = self.cli.command(&a);
        let mut best = (0u64, 0u64);
        let r = process::run_streaming(cmd, Duration::from_secs(4 * 3600), |line| {
            tracing::info!(target: "setup", "[build {service}] {line}");
            if let Some((d, t)) = parse_build_step(line) {
                if t >= best.1 && (t > best.1 || d > best.0) {
                    best = (d, t);
                    on_step(d, t);
                }
            }
        })
        .await;
        check(&format!("docker compose build {service}"), r).map(|_| ())
    }
}

/// A failed download names what could not be downloaded (disk-full and port errors keep
/// their own message).
fn pull_error(services: &[&str], mut e: AppError) -> AppError {
    if e.code == ErrorCode::Internal {
        e.message = if services.contains(&"suwayomi") {
            "Biboo couldn't download the reader.".into()
        } else if services.contains(&"flaresolverr") {
            "Biboo couldn't download FlareSolverr, which the reader uses for some sites.".into()
        } else {
            "Biboo couldn't download a part of the translator.".into()
        };
    }
    e
}

/// Reads a label of a local image; None when the image does not exist.
pub async fn image_label(cli: DockerCli, image: &str, label: &str) -> Option<String> {
    let fmt = format!("{{{{index .Config.Labels \"{label}\"}}}}");
    match cli
        .run(
            ["image", "inspect", "--format", &fmt, image],
            Duration::from_secs(30),
        )
        .await
    {
        Ok(o) if o.success() => Some(o.stdout.trim().trim_matches('\'').to_string()),
        _ => None,
    }
}

pub async fn image_exists(cli: DockerCli, image: &str) -> bool {
    matches!(cli.run(["image", "inspect", "--format", "{{.Id}}", image], Duration::from_secs(30)).await, Ok(o) if o.success())
}

pub async fn tag_image(cli: DockerCli, from: &str, to: &str) -> AppResult<()> {
    check(
        "docker tag",
        cli.run(["tag", from, to], Duration::from_secs(60)).await,
    )
    .map(|_| ())
}

pub async fn list_our_images(cli: DockerCli) -> Vec<String> {
    match cli
        .run(
            [
                "image",
                "ls",
                "--format",
                "{{.Repository}}:{{.Tag}}",
                "--filter",
                "reference=biboo-desktop/*",
            ],
            Duration::from_secs(30),
        )
        .await
    {
        Ok(o) if o.success() => o
            .stdout
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

pub async fn remove_image(cli: DockerCli, image: &str) {
    let _ = cli
        .run(["image", "rm", image], Duration::from_secs(120))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps_ndjson_and_array() {
        let nd = r#"{"Service":"suwayomi","State":"running","Health":"","ExitCode":0}
{"Service":"biboo","State":"exited","Health":"","ExitCode":1}
{"Service":"translator","State":"running","Health":"unhealthy","ExitCode":0}"#;
        let s = parse_ps(nd);
        assert_eq!(s.len(), 3);
        assert!(s[0].healthy());
        assert!(!s[1].running());
        assert!(s[2].running() && !s[2].healthy());
        let arr = r#"[{"Service":"suwayomi","State":"running","Health":"healthy","ExitCode":0}]"#;
        assert!(parse_ps(arr)[0].healthy());
        assert!(parse_ps("").is_empty());
    }

    #[test]
    fn pull_errors_name_the_reader() {
        let e = || {
            AppError::new(
                ErrorCode::Internal,
                "Biboo couldn't control the translator.",
            )
            .with_detail("pull access denied")
        };
        assert_eq!(
            pull_error(&["suwayomi"], e()).message,
            "Biboo couldn't download the reader."
        );
        assert!(pull_error(&["flaresolverr"], e())
            .message
            .contains("FlareSolverr"));
        assert_eq!(
            pull_error(&["suwayomi"], e()).detail.as_deref(),
            Some("pull access denied")
        );
        let full = AppError::new(ErrorCode::DiskFull, "Your disk is full.");
        assert_eq!(
            pull_error(&["suwayomi"], full).message,
            "Your disk is full."
        );
    }

    #[test]
    fn build_steps() {
        assert_eq!(
            parse_build_step("#7 [translator 3/12] RUN pip install"),
            Some((3, 12))
        );
        assert_eq!(parse_build_step("#5 [ 2/9] COPY . ."), Some((2, 9)));
        assert_eq!(parse_build_step("#3 [internal] load metadata"), None);
        assert_eq!(parse_build_step("#12 DONE 0.3s"), None);
    }
}
