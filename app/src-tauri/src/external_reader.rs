//! The user's own Suwayomi: checks that tell them, in plain words, what Biboo can't do
//! with it and what to change. Biboo never starts, stops, updates or backs it up; it
//! only reads its downloads folder, writes translations into its local source and talks
//! to its API (library, the Auto Translate category, the download queue).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

use crate::compose;
use crate::engine::Engine;
use crate::error::{AppError, AppResult, ErrorCode};
use crate::fsutil;
use crate::settings::{self, ExternalReader, Location, LocationKind};
use crate::suwayomi::{Credentials, Suwayomi};
use crate::types::Problem;

/// Problem ids start with this; "Try again" on one runs the checks again.
pub const PROBLEM_PREFIX: &str = "reader:";
/// A folder the watcher mounts is missing: the watcher can't start at all.
pub const FOLDERS_PROBLEM_ID: &str = "reader:folders";

fn problem(id: &str, message: impl Into<String>, detail: impl Into<String>) -> Problem {
    Problem {
        id: id.into(),
        series_id: 0,
        series: String::new(),
        chapter: String::new(),
        message: message.into(),
        detail: detail.into(),
        attempts: 1,
        last_attempt_at: fsutil::now_iso(),
        cover_url: None,
        fix_in_settings: true,
    }
}

/// Folders on this PC must exist (Docker won't create them: a typo would otherwise mount
/// an empty folder) and the local source must take files. Volumes are checked by Docker.
pub fn check_folders(downloads: &Location, local: &Location) -> Option<Problem> {
    let mut missing = Vec::new();
    for (what, loc) in [("downloads", downloads), ("local source", local)] {
        if loc.kind == LocationKind::Folder && !Path::new(&loc.path).is_dir() {
            missing.push(format!("{what}: {}", loc.path));
        }
    }
    if !missing.is_empty() {
        return Some(problem(
            FOLDERS_PROBLEM_ID,
            "Biboo can't find your Suwayomi's folders, so translation is stopped",
            format!(
                "Not found: {}. Check the folders in Settings > Suwayomi.",
                missing.join("; ")
            ),
        ));
    }
    if let Some(dir) = local.host_folder() {
        if let Err(e) = can_write(&dir) {
            return Some(problem(
                "reader:local-write",
                "Biboo can't write to your Suwayomi's local folder, so translated chapters can't be saved",
                format!(
                    "{}: {e}. Check that the folder in Settings > Suwayomi is right and that Docker can share that drive.",
                    dir.display()
                ),
            ));
        }
    }
    None
}

fn can_write(dir: &Path) -> std::io::Result<()> {
    let probe = dir.join(".biboo-write-check");
    std::fs::write(&probe, b"")?;
    std::fs::remove_file(&probe)
}

/// The problem an API error means, for the user's Suwayomi.
pub fn api_problem(e: &AppError) -> Problem {
    let detail = e.detail.clone().unwrap_or_default();
    match e.code {
        ErrorCode::ReaderUnreachable => problem(
            "reader:unreachable",
            e.message.clone(),
            format!(
                "Downloaded chapters are still translated, but Biboo can't show your library or start as soon as a download finishes. Check that Suwayomi is running and that the address in Settings > Suwayomi is right. ({detail})"
            ),
        ),
        ErrorCode::ReaderLogin => problem("reader:login", e.message.clone(), detail),
        _ => problem(
            "reader:api",
            "Your Suwayomi answered with an error, so Biboo can't show your library",
            detail,
        ),
    }
}

/// The schema lacks fields Biboo's series list needs: translation goes on.
pub fn old_version_problem(version: Option<&str>, missing: &str) -> Problem {
    let v = version
        .filter(|v| !v.is_empty())
        .map(|v| format!(" ({v})"))
        .unwrap_or_default();
    problem(
        "reader:version",
        format!(
            "Your Suwayomi{v} is too old for the series list, so Biboo shows translations only"
        ),
        format!(
            "Translation still works. Update Suwayomi to see your library here. Missing: {missing}"
        ),
    )
}

// ---------------------------------------------------------------- finding the folders

/// What Biboo found out about a Suwayomi from its address: filled into Settings, where the
/// user can still change every value.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Detected {
    pub url: String,
    pub version: Option<String>,
    pub downloads: Option<Location>,
    pub local: Option<Location>,
    /// The server downloads chapters as CBZ files (fine: they are translated too).
    pub downloads_as_cbz: Option<bool>,
    /// How the folders were found, in plain words.
    pub found_by: String,
}

/// Suwayomi's own data folder in its Docker image, and the folders it uses by default.
const DOCKER_ROOT: &str = compose::SUWAYOMI_DATA;

/// The paths Suwayomi uses, as it sees them (`settings` query; empty = under its data
/// folder) and whether it writes CBZ files.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerPaths {
    pub downloads: String,
    pub local: String,
    pub cbz: Option<bool>,
}

pub fn parse_server_paths(d: &Value) -> ServerPaths {
    let s = &d["settings"];
    ServerPaths {
        downloads: s["downloadsPath"].as_str().unwrap_or_default().to_string(),
        local: s["localSourcePath"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        cbz: s["downloadAsCbz"].as_bool(),
    }
}

/// One mount of a container: where it shows up inside, and what it is outside.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerMount {
    pub destination: String,
    pub source: Location,
}

/// A running Suwayomi container publishing `port` on this PC, from `docker inspect`
/// output (an array). Its mounts with Docker Desktop's original Windows paths.
pub fn find_container(inspect: &Value, port: u16) -> Option<Vec<ContainerMount>> {
    let containers = inspect.as_array()?;
    let c = containers.iter().find(|c| {
        let image = c["Config"]["Image"].as_str().unwrap_or_default();
        let publishes = c["NetworkSettings"]["Ports"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .filter_map(Value::as_array)
            .flatten()
            .any(|b| b["HostPort"].as_str() == Some(port.to_string().as_str()));
        image.to_ascii_lowercase().contains("suwayomi") && publishes
    })?;
    let labels = c["Config"]["Labels"].as_object();
    let mut mounts = Vec::new();
    for m in c["Mounts"].as_array().cloned().unwrap_or_default() {
        let Some(dst) = m["Destination"].as_str() else {
            continue;
        };
        let source = match m["Type"].as_str() {
            Some("volume") => Location::volume(m["Name"].as_str().unwrap_or_default(), ""),
            Some("bind") => {
                // Docker Desktop keeps the path the user wrote in a label.
                let original = labels.and_then(|l| {
                    l.iter().find_map(|(k, v)| {
                        let n = k
                            .strip_prefix("desktop.docker.io/binds/")?
                            .strip_suffix("/Target")?;
                        (v.as_str() == Some(dst))
                            .then(|| l.get(&format!("desktop.docker.io/binds/{n}/Source")))
                            .flatten()
                            .and_then(Value::as_str)
                            .map(String::from)
                    })
                });
                let src = original.unwrap_or_else(|| {
                    crate::import::host_path_from_mount(m["Source"].as_str().unwrap_or_default())
                        .to_string_lossy()
                        .into_owned()
                });
                Location::folder(src)
            }
            _ => continue,
        };
        mounts.push(ContainerMount {
            destination: dst.trim_end_matches('/').to_string(),
            source,
        });
    }
    Some(mounts)
}

/// Where a path inside the container is outside it: the mount that holds it, plus the
/// rest of the path. `None` when it is in no mount (it would vanish with the container).
pub fn map_container_path(mounts: &[ContainerMount], path: &str) -> Option<Location> {
    let path = path.trim_end_matches('/');
    let m = mounts
        .iter()
        .filter(|m| path == m.destination || path.starts_with(&format!("{}/", m.destination)))
        .max_by_key(|m| m.destination.len())?;
    let rest = path[m.destination.len()..].trim_start_matches('/');
    Some(match m.source.kind {
        LocationKind::Folder => {
            if rest.is_empty() {
                m.source.clone()
            } else {
                let sep = if m.source.path.contains('\\') {
                    "\\"
                } else {
                    "/"
                };
                Location::folder(format!(
                    "{}{sep}{}",
                    m.source.path.trim_end_matches(['\\', '/']),
                    rest.replace('/', sep)
                ))
            }
        }
        LocationKind::Volume => {
            let sub = [m.source.subpath.trim_matches('/'), rest]
                .into_iter()
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join("/");
            Location::volume(m.source.volume.clone(), sub)
        }
    })
}

/// The folders of a Suwayomi in Docker: its configured paths (or the defaults under its
/// data folder) mapped through the container's mounts.
pub fn docker_folders(
    paths: &ServerPaths,
    mounts: &[ContainerMount],
) -> (Option<Location>, Option<Location>) {
    let pick = |configured: &str, default: &str| {
        let p = if configured.trim().is_empty() {
            format!("{DOCKER_ROOT}/{default}")
        } else {
            configured.to_string()
        };
        map_container_path(mounts, &p)
    };
    (
        pick(&paths.downloads, "downloads"),
        pick(&paths.local, "local"),
    )
}

/// The folders of a Suwayomi running directly on Windows: its configured paths, or the
/// defaults under `%LOCALAPPDATA%\Tachidesk`.
pub fn native_folders(
    paths: &ServerPaths,
    local_app_data: Option<&Path>,
) -> (Option<Location>, Option<Location>) {
    let root = local_app_data.map(|d| d.join("Tachidesk"));
    let pick = |configured: &str, default: &str| -> Option<Location> {
        if !configured.trim().is_empty() {
            return Some(Location::folder(configured.trim()));
        }
        root.as_ref()
            .map(|r| Location::folder(r.join(default).to_string_lossy()))
    };
    (
        pick(&paths.downloads, "downloads"),
        pick(&paths.local, "local"),
    )
}

fn url_port(url: &str) -> Option<u16> {
    let u = url::Url::parse(url).ok()?;
    u.port_or_known_default()
}

fn is_this_pc(url: &str) -> bool {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|h| {
            matches!(
                h.as_str(),
                "localhost" | "127.0.0.1" | "[::1]" | "::1" | "host.docker.internal"
            )
        })
}

impl Engine {
    /// Connects to a Suwayomi with what the user typed and works out where its folders
    /// are: from its Docker container when it runs in one on this PC, else from its own
    /// settings. Fails only when the server can't be reached or refuses the login.
    pub async fn detect_external_reader(&self, input: &ExternalReader) -> AppResult<Detected> {
        let url = settings::normalise_reader_url(&input.url)
            .map_err(|m| AppError::invalid(m).with_field("advanced.externalReader.url"))?;
        // The password field is empty when the user didn't retype a saved one.
        let password = if input.password.is_empty() && !input.username.trim().is_empty() {
            self.settings
                .read()
                .await
                .advanced
                .external_reader
                .password
                .clone()
        } else {
            input.password.clone()
        };
        let credentials = (!input.username.trim().is_empty()).then(|| Credentials {
            username: input.username.trim().to_string(),
            password,
        });
        let client = Suwayomi::at(url.clone(), credentials, Default::default(), true);
        let version = client.version().await?;
        let paths = match client
            .graphql(
                "{ settings { downloadsPath localSourcePath downloadAsCbz } }",
                json!({}),
            )
            .await
        {
            Ok(d) => parse_server_paths(&d),
            Err(e)
                if matches!(
                    e.code,
                    ErrorCode::ReaderLogin | ErrorCode::ReaderUnreachable
                ) =>
            {
                return Err(e)
            }
            // Older servers name some settings differently: fall back to the defaults.
            Err(e) => {
                tracing::info!(error = ?e, "Suwayomi settings not readable; using its default folders");
                ServerPaths::default()
            }
        };
        let mut found_by = String::new();
        let (mut downloads, mut local) = (None, None);
        if let (Some(cli), Some(port)) = (self.cli().await, url_port(&url)) {
            if let Some(mounts) = running_container_mounts(cli, port).await {
                (downloads, local) = docker_folders(&paths, &mounts);
                found_by = "Found from your Suwayomi's Docker container.".into();
            }
        }
        if downloads.is_none() && local.is_none() && is_this_pc(&url) {
            let lad = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
            (downloads, local) = native_folders(&paths, lad.as_deref());
            found_by = "Found from your Suwayomi's settings.".into();
        }
        if downloads.is_none() || local.is_none() {
            found_by = "Biboo couldn't find every folder. Choose the missing ones.".into();
        }
        Ok(Detected {
            url,
            version: Some(version).filter(|v| !v.is_empty()),
            downloads,
            local,
            downloads_as_cbz: paths.cbz,
            found_by,
        })
    }

    /// Runs every check against the user's Suwayomi and keeps the result for the
    /// overview. Never fails; with Biboo's own reader there is nothing to check.
    pub async fn check_external_reader(&self) -> Vec<Problem> {
        if !self.external_reader().await {
            self.reader_problems.write().await.clear();
            return Vec::new();
        }
        let mut problems = Vec::new();
        let (downloads, local) = self.reader_folders().await;
        let folders = {
            let (d, l) = (downloads.clone(), local.clone());
            tokio::task::spawn_blocking(move || check_folders(&d, &l))
                .await
                .unwrap_or(None)
        };
        problems.extend(folders);

        let client = self.suwayomi().await;
        match client.version().await {
            Err(e) => problems.push(api_problem(&e)),
            Ok(version) => {
                self.note_reader_release(&version).await;
                match client.introspect().await {
                    Ok(schema) => {
                        *self.schema.write().await = Some(schema);
                        if let Err(e) = client.ensure_category(compose::AUTO_TRANSLATE_TAG).await {
                            tracing::warn!(error = ?e, "could not create the Auto Translate category in the user's Suwayomi");
                        }
                    }
                    Err(e)
                        if matches!(
                            e.code,
                            ErrorCode::ReaderUnreachable | ErrorCode::ReaderLogin
                        ) =>
                    {
                        problems.push(api_problem(&e))
                    }
                    Err(e) => problems.push(old_version_problem(
                        Some(&version),
                        e.detail.as_deref().unwrap_or(&e.message),
                    )),
                }
            }
        }
        tracing::info!(target: "setup", problems = problems.len(), "checked the user's Suwayomi");
        *self.reader_problems.write().await = problems.clone();
        self.mark_dirty();
        problems
    }
}

async fn running_container_mounts(
    cli: crate::runtime::DockerCli,
    port: u16,
) -> Option<Vec<ContainerMount>> {
    let ids = cli
        .run(["ps", "-q"], Duration::from_secs(30))
        .await
        .ok()
        .filter(|o| o.success())?;
    let ids: Vec<String> = ids.stdout.split_whitespace().map(String::from).collect();
    if ids.is_empty() {
        return None;
    }
    let mut args = vec!["inspect".to_string()];
    args.extend(ids);
    let out = cli
        .run(&args, Duration::from_secs(60))
        .await
        .ok()
        .filter(|o| o.success())?;
    let v: Value = serde_json::from_str(&out.stdout).ok()?;
    find_container(&v, port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_folders_are_named_and_volumes_are_left_to_docker() {
        let dir = tempfile::tempdir().unwrap();
        let downloads = Location::folder(dir.path().join("nope").to_string_lossy());
        let local = Location::volume("suwayomi_data", "local");
        let p = check_folders(&downloads, &local).expect("a problem");
        assert_eq!(p.id, FOLDERS_PROBLEM_ID);
        assert!(p.fix_in_settings);
        assert!(p.detail.contains("downloads:"), "{}", p.detail);
        assert!(!p.detail.contains("local source"), "{}", p.detail);

        let downloads = Location::folder(dir.path().to_string_lossy());
        assert!(check_folders(&downloads, &local).is_none());
    }

    #[test]
    fn a_writable_local_folder_passes_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let loc = Location::folder(dir.path().to_string_lossy());
        assert!(check_folders(&loc, &loc).is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    fn inspect() -> Value {
        json!([
            {"Config":{"Image":"ghcr.io/flaresolverr/flaresolverr:latest","Labels":{}},
             "NetworkSettings":{"Ports":{"8191/tcp":[{"HostIp":"0.0.0.0","HostPort":"4567"}]}},"Mounts":[]},
            {"Config":{"Image":"ghcr.io/suwayomi/suwayomi-server:stable","Labels":{
                "desktop.docker.io/binds/0/Source":"D:\\Manga\\suwayomi",
                "desktop.docker.io/binds/0/Target":"/home/suwayomi/.local/share/Tachidesk"}},
             "NetworkSettings":{"Ports":{"4567/tcp":[{"HostIp":"0.0.0.0","HostPort":"4567"},{"HostIp":"::","HostPort":"4567"}]}},
             "Mounts":[
                {"Type":"bind","Source":"/run/desktop/mnt/host/d/Manga/suwayomi","Destination":"/home/suwayomi/.local/share/Tachidesk"},
                {"Type":"volume","Name":"manga_local","Source":"/var/lib/docker/volumes/manga_local/_data","Destination":"/srv/local"}]}
        ])
    }

    #[test]
    fn a_docker_suwayomi_is_found_by_its_port_and_its_folders_mapped() {
        let mounts = find_container(&inspect(), 4567).expect("container");
        assert_eq!(mounts.len(), 2);
        let paths = ServerPaths {
            downloads: String::new(),
            local: "/srv/local/manga".into(),
            cbz: Some(true),
        };
        let (d, l) = docker_folders(&paths, &mounts);
        assert_eq!(d, Some(Location::folder(r"D:\Manga\suwayomi\downloads")));
        assert_eq!(l, Some(Location::volume("manga_local", "manga")));
        assert!(find_container(&inspect(), 9999).is_none());
    }

    #[test]
    fn a_path_outside_every_mount_is_not_guessed() {
        let mounts = find_container(&inspect(), 4567).unwrap();
        assert_eq!(map_container_path(&mounts, "/tmp/downloads"), None);
        assert_eq!(
            map_container_path(&mounts, "/srv/local"),
            Some(Location::volume("manga_local", ""))
        );
    }

    #[test]
    fn a_suwayomi_on_windows_uses_its_settings_or_its_default_folders() {
        let lad = Path::new(r"C:\Users\u\AppData\Local");
        let (d, l) = native_folders(
            &ServerPaths {
                downloads: r"E:\Downloads".into(),
                ..Default::default()
            },
            Some(lad),
        );
        assert_eq!(d, Some(Location::folder(r"E:\Downloads")));
        assert_eq!(
            l.unwrap().path,
            lad.join("Tachidesk").join("local").to_string_lossy()
        );
    }

    #[test]
    fn server_paths_come_from_the_settings_query() {
        let p = parse_server_paths(
            &json!({"settings":{"downloadsPath":"/d","localSourcePath":"","downloadAsCbz":true}}),
        );
        assert_eq!(
            p,
            ServerPaths {
                downloads: "/d".into(),
                local: String::new(),
                cbz: Some(true)
            }
        );
    }

    #[test]
    fn api_errors_become_problems_with_a_settings_fix() {
        let e = AppError::new(ErrorCode::ReaderLogin, "Your Suwayomi asks for a login")
            .with_detail("answered HTTP 401");
        let p = api_problem(&e);
        assert_eq!((p.id.as_str(), p.fix_in_settings), ("reader:login", true));
        assert_eq!(p.message, "Your Suwayomi asks for a login");
        let e = AppError::new(
            ErrorCode::ReaderUnreachable,
            "Can't reach your Suwayomi at http://localhost:4567",
        );
        assert!(api_problem(&e)
            .detail
            .starts_with("Downloaded chapters are still translated"));
        let p = old_version_problem(Some("v1.0.0"), "mangas");
        assert!(p.message.contains("(v1.0.0) is too old"));
    }
}
