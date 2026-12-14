//! Finding existing Suwayomi/Biboo docker compose setups to import.
//!
//! Sources: containers with compose labels (`docker inspect`), and a scan of Desktop,
//! Documents and Projects for compose files that mention `suwayomi-server` or
//! `manga-image-translator`. Nothing here writes to those folders.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::compose::SUWAYOMI_DATA;
use crate::error::{AppError, AppResult};
use crate::fsutil;
use crate::runtime::DockerCli;
use crate::types::BlankChapter;
use crate::types::ImportSource;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundSetup {
    /// The compose project folder (what the user recognises).
    pub path: PathBuf,
    /// Suwayomi's data folder (database, downloads, local).
    pub data_dir: PathBuf,
    pub translator_config: Option<PathBuf>,
    pub source: ImportSource,
    pub running: bool,
    /// Suwayomi release of the setup's server container (`tachidesk.release_tag`), if known.
    pub suwayomi_version: Option<String>,
    /// Environment of the setup's Suwayomi service (settings carried into server.conf, TZ).
    pub suwayomi_env: crate::suwayomi_conf::Env,
    /// Docker-found setups: the compose project, so the import can stop it and bring it
    /// back if a later step fails.
    pub compose: Option<ComposeProject>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeProject {
    pub name: String,
    /// `com.docker.compose.project.config_files` (host paths).
    pub config_files: Vec<String>,
    pub working_dir: String,
}

// ---------------------------------------------------------------- taking the old setup down

/// `docker compose -p <project> down`: containers and networks only; never `-v`
/// (volumes) or `--rmi` (images). Its files stay where they are.
pub fn down_args(p: &ComposeProject) -> Vec<String> {
    vec!["compose".into(), "-p".into(), p.name.clone(), "down".into()]
}

/// Brings the old project back the way Compose started it.
pub fn up_args(p: &ComposeProject) -> Vec<String> {
    let mut a = vec!["compose".into(), "-p".into(), p.name.clone()];
    for f in &p.config_files {
        a.push("-f".into());
        a.push(f.clone());
    }
    if !p.working_dir.is_empty() {
        a.push("--project-directory".into());
        a.push(p.working_dir.clone());
    }
    a.push("up".into());
    a.push("-d".into());
    a
}

/// The steps of an import, so their order and the restore are testable.
#[allow(async_fn_in_trait)]
pub trait ImportSteps {
    /// Copies the data folder (again: only what changed) and verifies the copy.
    async fn copy_and_verify(&mut self) -> AppResult<()>;
    async fn docker(&mut self, args: Vec<String>) -> AppResult<()>;
    /// Repair, switch the library, start the stack and check it.
    async fn finish(&mut self) -> AppResult<Vec<BlankChapter>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    pub blanks: Vec<BlankChapter>,
    pub old_setup_stopped: bool,
    pub old_setup_stop_failed: bool,
}

/// Copy and verify while the old setup still runs; take a Docker setup down (never
/// before the copy is verified) and copy what changed meanwhile from the stopped setup;
/// then switch. If anything fails after `down`, the old setup is started again.
pub async fn run_import_steps(
    steps: &mut impl ImportSteps,
    compose: Option<&ComposeProject>,
) -> Result<ImportOutcome, AppError> {
    steps.copy_and_verify().await?;
    let mut stopped = false;
    let mut stop_failed = false;
    if let Some(p) = compose {
        match steps.docker(down_args(p)).await {
            Ok(()) => stopped = true,
            Err(e) => {
                tracing::warn!(project = %p.name, error = ?e, "could not take the old setup down; importing anyway");
                stop_failed = true;
            }
        }
    }
    let rest = async {
        if stopped {
            steps.copy_and_verify().await?;
        }
        steps.finish().await
    };
    match rest.await {
        Ok(blanks) => Ok(ImportOutcome {
            blanks,
            old_setup_stopped: stopped,
            old_setup_stop_failed: stop_failed,
        }),
        Err(mut e) => {
            if let (true, Some(p)) = (stopped, compose) {
                let note = match steps.docker(up_args(p)).await {
                    Ok(()) => "Your old setup was started again.".to_string(),
                    Err(up) => format!(
                        "Your old setup could not be started again: {}",
                        up.detail.as_deref().unwrap_or(&up.message)
                    ),
                };
                e.detail = Some(match e.detail.take() {
                    Some(d) => format!("{d}\n{note}"),
                    None => note,
                });
            }
            Err(e)
        }
    }
}

/// `v2.4.2512` / `v2.4.2373-stable` -> (2, 4, 2512).
pub fn parse_suwayomi_version(v: &str) -> Option<(u32, u32, u32)> {
    let core = v.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

/// A Suwayomi database cannot be opened by an older server than the one that last ran it.
pub fn suwayomi_too_new(source: Option<&str>, ours: &str) -> bool {
    match (
        source.and_then(parse_suwayomi_version),
        parse_suwayomi_version(ours),
    ) {
        (Some(s), Some(o)) => s > o,
        _ => false,
    }
}

pub fn candidate_id(path: &Path) -> String {
    fsutil::sha256_hex(path.to_string_lossy().to_lowercase().as_bytes())[..12].to_string()
}

/// Docker Desktop reports bind sources as `/run/desktop/mnt/host/c/Users/...`.
pub fn host_path_from_mount(source: &str) -> PathBuf {
    for prefix in ["/run/desktop/mnt/host/", "/mnt/host/", "/mnt/"] {
        if let Some(rest) = source.strip_prefix(prefix) {
            let mut parts = rest.splitn(2, '/');
            if let (Some(drive), Some(tail)) = (parts.next(), parts.next()) {
                if drive.len() == 1 && drive.chars().all(|c| c.is_ascii_alphabetic()) {
                    return PathBuf::from(format!(
                        "{}:\\{}",
                        drive.to_ascii_uppercase(),
                        tail.replace('/', "\\")
                    ));
                }
            }
        }
    }
    PathBuf::from(source)
}

struct Container {
    project: String,
    working_dir: String,
    config_files: String,
    service: String,
    image: String,
    running: bool,
    release_tag: String,
    env: Vec<String>,
    /// destination -> host source
    mounts: HashMap<String, PathBuf>,
}

fn parse_container(v: &Value) -> Option<Container> {
    let labels = v["Config"]["Labels"].as_object()?;
    let label = |k: &str| {
        labels
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let project = label("com.docker.compose.project");
    let working_dir = label("com.docker.compose.project.working_dir");
    if project.is_empty() || working_dir.is_empty() {
        return None;
    }
    let mut mounts = HashMap::new();
    // Docker Desktop labels carry the original Windows path.
    for (k, val) in labels {
        if let Some(n) = k
            .strip_prefix("desktop.docker.io/binds/")
            .and_then(|r| r.strip_suffix("/Source"))
        {
            let target = labels
                .get(&format!("desktop.docker.io/binds/{n}/Target"))
                .and_then(Value::as_str);
            if let (Some(t), Some(s)) = (target, val.as_str()) {
                mounts.insert(t.to_string(), PathBuf::from(s));
            }
        }
    }
    for m in v["Mounts"].as_array().cloned().unwrap_or_default() {
        if m["Type"].as_str() != Some("bind") {
            continue;
        }
        if let (Some(dst), Some(src)) = (m["Destination"].as_str(), m["Source"].as_str()) {
            mounts
                .entry(dst.to_string())
                .or_insert_with(|| host_path_from_mount(src));
        }
    }
    Some(Container {
        project,
        working_dir,
        config_files: label("com.docker.compose.project.config_files"),
        service: label("com.docker.compose.service"),
        image: v["Config"]["Image"].as_str().unwrap_or("").to_string(),
        running: v["State"]["Running"].as_bool().unwrap_or(false),
        release_tag: label("tachidesk.release_tag"),
        env: v["Config"]["Env"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|e| e.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        mounts,
    })
}

fn is_ours(project: &str) -> bool {
    project == crate::compose::PROJECT
        || project.starts_with("bd-test-")
        || project.starts_with("bd-dev")
}

/// Turns `docker inspect` output (array of containers) into setups, one per project.
pub fn parse_inspect(json: &str) -> Vec<FoundSetup> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let containers: Vec<Container> = items.iter().filter_map(parse_container).collect();
    let mut by_project: HashMap<String, Vec<&Container>> = HashMap::new();
    for c in &containers {
        if !is_ours(&c.project) {
            by_project.entry(c.project.clone()).or_default().push(c);
        }
    }
    let mut out = Vec::new();
    for (_, cs) in by_project {
        let suwayomi_data = cs.iter().find_map(|c| c.mounts.get(SUWAYOMI_DATA).cloned());
        let biboo = cs
            .iter()
            .find(|c| c.service.contains("biboo") || c.image.contains("biboo"));
        // The old Biboo container mounted the same Tachidesk folder at /data.
        let data_dir = suwayomi_data.or_else(|| biboo.and_then(|b| b.mounts.get("/data").cloned()));
        let Some(data_dir) = data_dir else {
            continue;
        };
        let translator_config = biboo.and_then(|b| biboo_translator_config(b));
        let server = cs.iter().find(|c| c.mounts.contains_key(SUWAYOMI_DATA));
        out.push(FoundSetup {
            path: PathBuf::from(&cs[0].working_dir),
            data_dir,
            translator_config,
            source: ImportSource::ComposeLabels,
            running: cs.iter().any(|c| c.running),
            suwayomi_version: server
                .filter(|c| !c.release_tag.is_empty())
                .map(|c| c.release_tag.clone()),
            suwayomi_env: server
                .map(|c| crate::suwayomi_conf::env_from_list(&c.env))
                .unwrap_or_default(),
            compose: Some(ComposeProject {
                name: cs[0].project.clone(),
                config_files: cs[0]
                    .config_files
                    .split(',')
                    .map(str::trim)
                    .filter(|f| !f.is_empty())
                    .map(String::from)
                    .collect(),
                working_dir: cs[0].working_dir.clone(),
            }),
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn biboo_translator_config(b: &Container) -> Option<PathBuf> {
    let in_container = b
        .env
        .iter()
        .find_map(|e| e.strip_prefix("TRANSLATOR_API_CONFIG="))
        .unwrap_or("/config/config.json")
        .to_string();
    // Map the container path through the longest matching bind mount.
    let mut best: Option<(&String, &PathBuf)> = None;
    for (dst, src) in &b.mounts {
        if in_container.starts_with(dst.as_str()) && best.is_none_or(|(d, _)| dst.len() > d.len()) {
            best = Some((dst, src));
        }
    }
    let (dst, src) = best?;
    let rest = in_container[dst.len()..].trim_start_matches('/');
    let host = src.join(rest.replace('/', "\\"));
    if host.is_file() {
        return Some(host);
    }
    find_translator_config(src)
}

/// A JSON file in `dir` that looks like a manga-image-translator request config.
pub fn find_translator_config(dir: &Path) -> Option<PathBuf> {
    let rd = std::fs::read_dir(dir).ok()?;
    let mut files: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort();
    files.into_iter().find(|p| {
        fsutil::read_json::<Value>(p)
            .ok()
            .flatten()
            .and_then(|v| v.as_object().cloned())
            .is_some_and(|m| {
                m.contains_key("translator")
                    || m.contains_key("detector")
                    || m.contains_key("render")
            })
    })
}

pub async fn from_docker(cli: DockerCli) -> Vec<FoundSetup> {
    let ids = match cli
        .run(
            [
                "ps",
                "-a",
                "--filter",
                "label=com.docker.compose.project",
                "--format",
                "{{.ID}}",
            ],
            Duration::from_secs(30),
        )
        .await
    {
        Ok(o) if o.success() => o
            .stdout
            .split_whitespace()
            .map(String::from)
            .collect::<Vec<_>>(),
        _ => return Vec::new(),
    };
    if ids.is_empty() {
        return Vec::new();
    }
    let mut args = vec!["inspect".to_string()];
    args.extend(ids);
    match cli.run(&args, Duration::from_secs(60)).await {
        Ok(o) if o.success() => parse_inspect(&o.stdout),
        _ => Vec::new(),
    }
}

/// The host folder bound to Suwayomi's data path in a compose file, resolved against
/// the compose file's folder. Handles `- ./data:/home/suwayomi/.local/share/Tachidesk`
/// and the long `source:`/`target:` form.
pub fn suwayomi_volume_in_compose(text: &str, compose_dir: &Path) -> Option<PathBuf> {
    let lines: Vec<&str> = text.lines().collect();
    for (i, raw) in lines.iter().enumerate() {
        let line = raw
            .trim()
            .trim_start_matches('-')
            .trim()
            .trim_matches(['"', '\'']);
        if let Some(src) = line
            .strip_suffix(&format!(":{SUWAYOMI_DATA}"))
            .or_else(|| line.strip_suffix(&format!(":{SUWAYOMI_DATA}:rw")))
        {
            return Some(resolve(src, compose_dir));
        }
        if line.starts_with("target:") && line.contains(SUWAYOMI_DATA) {
            for near in lines[i.saturating_sub(3)..(i + 4).min(lines.len())].iter() {
                let n = near.trim().trim_start_matches('-').trim();
                if let Some(src) = n.strip_prefix("source:") {
                    return Some(resolve(src.trim().trim_matches(['"', '\'']), compose_dir));
                }
            }
        }
    }
    None
}

fn resolve(src: &str, base: &Path) -> PathBuf {
    let p = Path::new(src);
    if p.is_absolute() || src.chars().nth(1) == Some(':') {
        p.to_path_buf()
    } else {
        base.join(src.trim_start_matches("./").replace('/', "\\"))
    }
}

pub fn mentions_stack(text: &str) -> bool {
    text.contains("suwayomi-server") || text.contains("manga-image-translator")
}

const COMPOSE_NAMES: [&str; 4] = [
    "docker-compose.yaml",
    "docker-compose.yml",
    "compose.yaml",
    "compose.yml",
];

/// Inspects one folder (manual pick or scan hit).
pub fn find_in_folder(dir: &Path, source: ImportSource) -> Option<FoundSetup> {
    for name in COMPOSE_NAMES {
        let file = dir.join(name);
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        if !mentions_stack(&text) {
            continue;
        }
        let data_dir = suwayomi_volume_in_compose(&text, dir).or_else(|| {
            let d = dir.join("data");
            d.join("downloads").is_dir().then_some(d)
        })?;
        if !data_dir.is_dir() {
            continue;
        }
        return Some(FoundSetup {
            path: dir.to_path_buf(),
            translator_config: find_translator_config(&dir.join("config")),
            data_dir,
            source,
            running: false,
            suwayomi_version: None,
            suwayomi_env: compose_env(dir, &text),
            compose: None,
        });
    }
    // A bare Suwayomi data folder picked by hand.
    if source == ImportSource::Manual
        && (dir.join("database.mv.db").is_file() || dir.join("downloads").is_dir())
    {
        return Some(FoundSetup {
            path: dir.to_path_buf(),
            data_dir: dir.to_path_buf(),
            translator_config: None,
            source,
            running: false,
            suwayomi_version: None,
            suwayomi_env: Default::default(),
            compose: None,
        });
    }
    None
}

/// The Suwayomi service's environment from a compose file in `dir` (with its `.env`).
pub fn compose_env(dir: &Path, compose_text: &str) -> crate::suwayomi_conf::Env {
    let dotenv = std::fs::read_to_string(dir.join(".env"))
        .map(|t| crate::suwayomi_conf::parse_dotenv(&t))
        .unwrap_or_default();
    crate::suwayomi_conf::compose_service_env(compose_text, &dotenv).unwrap_or_default()
}

/// The Suwayomi environment of the setup at `dir` from its compose file (used when its
/// containers are gone).
pub fn compose_env_in_folder(dir: &Path) -> Option<crate::suwayomi_conf::Env> {
    COMPOSE_NAMES.iter().find_map(|name| {
        let text = std::fs::read_to_string(dir.join(name)).ok()?;
        mentions_stack(&text).then(|| compose_env(dir, &text))
    })
}

/// Scans the usual folders, three levels deep, skipping heavy or hidden folders.
pub fn scan_folders(roots: &[PathBuf]) -> Vec<FoundSetup> {
    let mut out = Vec::new();
    for root in roots {
        let mut stack = vec![(root.clone(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if let Some(found) = find_in_folder(&dir, ImportSource::FolderScan) {
                out.push(found);
                continue;
            }
            if depth >= 3 {
                continue;
            }
            for name in fsutil::subdirs(&dir) {
                if name.starts_with('.')
                    || ["node_modules", "target", "AppData", "$RECYCLE.BIN"]
                        .contains(&name.as_str())
                {
                    continue;
                }
                stack.push((dir.join(name), depth + 1));
            }
        }
    }
    out
}

pub fn default_scan_roots() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = dirs::desktop_dir() {
        v.push(d);
    }
    if let Some(d) = dirs::document_dir() {
        v.push(d);
    }
    if let Some(h) = dirs::home_dir() {
        v.push(h.join("Projects"));
    }
    v.into_iter().filter(|p| p.is_dir()).collect()
}

/// Folders and files of Suwayomi's data dir that are not worth copying (rebuilt on start).
pub fn skip_in_data(rel: &Path, is_dir: bool) -> bool {
    let first = rel
        .components()
        .next()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let top_level = rel.components().count() == 1;
    if is_dir
        && top_level
        && ["logs", "cache", "webui", "bin", "tmp", "temp", "kcef"].contains(&first.as_str())
    {
        return true;
    }
    let name = rel
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    !is_dir
        && (name.ends_with(".lock.db") || name.ends_with(".trace.db") || name.ends_with(".bdpart"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetupStats {
    pub series: u32,
    pub translated_pages: u64,
    pub bytes: u64,
}

pub fn stats(data_dir: &Path) -> SetupStats {
    let mut series: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mangas = data_dir.join("downloads").join("mangas");
    for ext in fsutil::subdirs(&mangas) {
        series.extend(
            fsutil::subdirs(&mangas.join(ext))
                .iter()
                .map(|s| fsutil::container_name(s)),
        );
    }
    let translated = crate::pages::translated_counts(&data_dir.join("local"));
    series.extend(translated.keys().cloned());
    let bytes = fsutil::walk_files(data_dir, &skip_in_data)
        .map(|f| f.iter().map(|(_, s)| s).sum())
        .unwrap_or(0);
    SetupStats {
        series: series.len() as u32,
        translated_pages: translated.values().map(|(_, p)| p).sum(),
        bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_database_from_a_newer_suwayomi() {
        assert_eq!(
            parse_suwayomi_version("v2.4.2373-stable"),
            Some((2, 4, 2373))
        );
        assert_eq!(parse_suwayomi_version("v2.4.2512"), Some((2, 4, 2512)));
        // The setup on this PC (2026-12-14) ran the 2.4.2512 preview.
        assert!(!suwayomi_too_new(Some("v2.4.2512"), "v2.4.2512"));
        assert!(!suwayomi_too_new(Some("v2.4.2373"), "v2.4.2512"));
        assert!(suwayomi_too_new(Some("v2.4.2600"), "v2.4.2512"));
        assert!(suwayomi_too_new(Some("v2.5.1"), "v2.4.2512"));
        assert!(!suwayomi_too_new(None, "v2.4.2512"));
        assert!(!suwayomi_too_new(Some("preview"), "v2.4.2512"));
    }

    #[derive(Default)]
    struct FakeSteps {
        log: Vec<String>,
        fail_down: bool,
        fail_finish: bool,
    }

    impl ImportSteps for FakeSteps {
        async fn copy_and_verify(&mut self) -> AppResult<()> {
            self.log.push("copy+verify".into());
            Ok(())
        }
        async fn docker(&mut self, args: Vec<String>) -> AppResult<()> {
            let line = format!("docker {}", args.join(" "));
            let fail = self.fail_down && line.ends_with(" down");
            self.log.push(line);
            if fail {
                return Err(AppError::internal("daemon error"));
            }
            Ok(())
        }
        async fn finish(&mut self) -> AppResult<Vec<BlankChapter>> {
            self.log.push("finish".into());
            if self.fail_finish {
                return Err(AppError::internal("start failed").with_detail("reader did not answer"));
            }
            Ok(Vec::new())
        }
    }

    fn project() -> ComposeProject {
        ComposeProject {
            name: "biboo-translator".into(),
            config_files: vec![r"C:\Users\you\Desktop\biboo-translator\docker-compose.yaml".into()],
            working_dir: r"C:\Users\you\Desktop\biboo-translator".into(),
        }
    }

    #[tokio::test]
    async fn docker_setup_is_taken_down_after_the_copy_and_copied_again() {
        let mut s = FakeSteps::default();
        let out = run_import_steps(&mut s, Some(&project())).await.unwrap();
        assert!(out.old_setup_stopped && !out.old_setup_stop_failed);
        assert_eq!(
            s.log,
            [
                "copy+verify",
                "docker compose -p biboo-translator down",
                "copy+verify",
                "finish"
            ]
        );
        assert!(!s
            .log
            .iter()
            .any(|l| l.contains("-v") || l.contains("--rmi")));
    }

    #[tokio::test]
    async fn folder_setups_are_never_stopped() {
        let mut s = FakeSteps::default();
        let out = run_import_steps(&mut s, None).await.unwrap();
        assert!(!out.old_setup_stopped && !out.old_setup_stop_failed);
        assert_eq!(s.log, ["copy+verify", "finish"]);
    }

    #[tokio::test]
    async fn a_failed_down_still_imports() {
        let mut s = FakeSteps {
            fail_down: true,
            ..Default::default()
        };
        let out = run_import_steps(&mut s, Some(&project())).await.unwrap();
        assert!(!out.old_setup_stopped && out.old_setup_stop_failed);
        assert_eq!(
            s.log,
            [
                "copy+verify",
                "docker compose -p biboo-translator down",
                "finish"
            ]
        );
    }

    #[tokio::test]
    async fn failure_after_down_starts_the_old_setup_again() {
        let mut s = FakeSteps {
            fail_finish: true,
            ..Default::default()
        };
        let e = run_import_steps(&mut s, Some(&project()))
            .await
            .unwrap_err();
        assert_eq!(
            s.log.last().unwrap(),
            r"docker compose -p biboo-translator -f C:\Users\you\Desktop\biboo-translator\docker-compose.yaml --project-directory C:\Users\you\Desktop\biboo-translator up -d"
        );
        let d = e.detail.unwrap();
        assert!(
            d.contains("reader did not answer") && d.contains("started again"),
            "{d}"
        );
    }

    #[test]
    fn docker_desktop_mount_paths() {
        assert_eq!(
            host_path_from_mount("/run/desktop/mnt/host/c/Users/you/Desktop/biboo-translator/data"),
            PathBuf::from(r"C:\Users\you\Desktop\biboo-translator\data")
        );
        assert_eq!(
            host_path_from_mount("/var/lib/x"),
            PathBuf::from("/var/lib/x")
        );
    }

    // Shape of `docker inspect` for the existing setup on this machine (labels trimmed).
    fn inspect_sample(dir: &str) -> String {
        let d = dir.replace('\\', "\\\\");
        format!(
            r#"[
 {{"Config":{{"Image":"ghcr.io/suwayomi/suwayomi-server:preview","Env":["PATH=/usr/bin","TZ=America/New_York","EXTENSION_REPOS=[\"https://x/index.min.json\"]"],"Labels":{{
   "com.docker.compose.project":"biboo-translator","com.docker.compose.service":"suwayomi",
   "com.docker.compose.project.working_dir":"{d}",
   "com.docker.compose.project.config_files":"{d}\\docker-compose.yaml",
   "desktop.docker.io/binds/0/Source":"{d}\\data","desktop.docker.io/binds/0/Target":"/home/suwayomi/.local/share/Tachidesk"}}}},
  "State":{{"Running":true}},"Mounts":[{{"Type":"bind","Source":"/run/desktop/mnt/host/c/x","Destination":"/home/suwayomi/.local/share/Tachidesk"}}]}},
 {{"Config":{{"Image":"biboo-translator-biboo","Env":["TRANSLATOR_API_CONFIG=/config/config.json"],"Labels":{{
   "com.docker.compose.project":"biboo-translator","com.docker.compose.service":"biboo",
   "com.docker.compose.project.working_dir":"{d}",
   "desktop.docker.io/binds/0/Source":"{d}\\data","desktop.docker.io/binds/0/Target":"/data",
   "desktop.docker.io/binds/1/Source":"{d}\\config","desktop.docker.io/binds/1/Target":"/config"}}}},
  "State":{{"Running":false}},"Mounts":[]}},
 {{"Config":{{"Image":"postgres:16","Env":[],"Labels":{{"com.docker.compose.project":"trip-planner","com.docker.compose.project.working_dir":"F:\\\\trip"}}}},"State":{{"Running":false}},"Mounts":[]}},
 {{"Config":{{"Image":"ghcr.io/suwayomi/suwayomi-server:x","Env":[],"Labels":{{"com.docker.compose.project":"biboo-desktop","com.docker.compose.project.working_dir":"C:\\\\x",
   "desktop.docker.io/binds/0/Source":"C:\\\\x","desktop.docker.io/binds/0/Target":"/home/suwayomi/.local/share/Tachidesk"}}}},"State":{{"Running":true}},"Mounts":[]}}
]"#
        )
    }

    #[test]
    fn finds_compose_setups_from_inspect() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_string_lossy().into_owned();
        std::fs::create_dir_all(dir.path().join("config")).unwrap();
        std::fs::write(
            dir.path().join("config").join("config.json"),
            r#"{"translator":{"translator":"sugoi"}}"#,
        )
        .unwrap();
        let found = parse_inspect(&inspect_sample(&root));
        assert_eq!(
            found.len(),
            1,
            "unrelated and own projects are ignored: {found:?}"
        );
        let f = &found[0];
        assert_eq!(f.path, PathBuf::from(&root));
        assert_eq!(f.data_dir, dir.path().join("data"));
        assert!(f.running);
        assert_eq!(f.suwayomi_env["TZ"], "America/New_York");
        assert_eq!(
            f.suwayomi_env["EXTENSION_REPOS"],
            "[\"https://x/index.min.json\"]"
        );
        let c = f.compose.as_ref().unwrap();
        assert_eq!(c.name, "biboo-translator");
        assert_eq!(c.working_dir, root);
        assert_eq!(c.config_files, [format!("{root}\\docker-compose.yaml")]);
        assert_eq!(
            f.translator_config,
            Some(dir.path().join("config").join("config.json"))
        );
    }

    #[test]
    fn compose_volume_forms() {
        let base = Path::new(r"C:\setup");
        let short = "services:\n  suwayomi:\n    volumes:\n      - ./data:/home/suwayomi/.local/share/Tachidesk\n";
        assert_eq!(
            suwayomi_volume_in_compose(short, base),
            Some(PathBuf::from(r"C:\setup\data"))
        );
        let long = "    volumes:\n      - type: bind\n        source: D:\\manga\n        target: /home/suwayomi/.local/share/Tachidesk\n";
        assert_eq!(
            suwayomi_volume_in_compose(long, base),
            Some(PathBuf::from(r"D:\manga"))
        );
        assert_eq!(suwayomi_volume_in_compose("image: nginx", base), None);
    }

    #[test]
    fn folder_scan_finds_setup_and_stats() {
        let root = tempfile::tempdir().unwrap();
        let proj = root.path().join("Desktop").join("old-setup");
        let data = proj.join("data");
        std::fs::create_dir_all(data.join("downloads/mangas/Src/Spy/Chapter 1")).unwrap();
        std::fs::write(
            data.join("downloads/mangas/Src/Spy/Chapter 1/001.jpg"),
            vec![0u8; 100],
        )
        .unwrap();
        std::fs::create_dir_all(data.join("local/Spy/Chapter 1")).unwrap();
        std::fs::write(data.join("local/Spy/Chapter 1/001.jpg.png"), vec![0u8; 50]).unwrap();
        std::fs::write(data.join("local/Spy/Chapter 1/completed"), b"").unwrap();
        std::fs::create_dir_all(data.join("logs")).unwrap();
        std::fs::write(data.join("logs/a.log"), vec![0u8; 1000]).unwrap();
        std::fs::write(
            proj.join("docker-compose.yaml"),
            "services:\n  suwayomi:\n    image: ghcr.io/suwayomi/suwayomi-server:stable\n    volumes:\n      - ./data:/home/suwayomi/.local/share/Tachidesk\n",
        )
        .unwrap();
        let found = scan_folders(&[root.path().to_path_buf()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].data_dir, data);
        let s = stats(&data);
        assert_eq!(
            s,
            SetupStats {
                series: 1,
                translated_pages: 1,
                bytes: 150
            }
        );
        assert!(find_in_folder(root.path(), ImportSource::Manual).is_none());
    }

    #[test]
    fn skips_regenerable_data() {
        assert!(skip_in_data(Path::new("logs"), true));
        assert!(skip_in_data(Path::new("webUI"), true));
        assert!(!skip_in_data(Path::new("downloads"), true));
        assert!(
            !skip_in_data(Path::new("local/logs"), true),
            "only top-level"
        );
        assert!(skip_in_data(Path::new("database.trace.db"), false));
        assert!(!skip_in_data(Path::new("database.mv.db"), false));
    }

    #[test]
    fn ids_are_stable_and_case_insensitive() {
        assert_eq!(
            candidate_id(Path::new(r"C:\A\b")),
            candidate_id(Path::new(r"c:\a\B"))
        );
        assert_eq!(candidate_id(Path::new(r"C:\A\b")).len(), 12);
    }
}
