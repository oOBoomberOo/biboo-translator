//! Stack operations of the engine (runtime, generated files, images, start, health,
//! backup), used by provisioning and by the running app; and the app's start, which only
//! brings up the stack the installer provisioned.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::build_progress::{Subject, Tracker};
use crate::compose::{self, ComposeInput};
use crate::core::{Core, CoreRef};
use crate::engine::{self, Engine};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::fsutil;
use crate::gpu::{self, GpuVerification};
use crate::install_state::{self, InstallInfo, StartupAction};
use crate::notify;
use crate::runtime;
use crate::settings::{self, CURRENT_SCHEMA};
use crate::stack::{self, Stack};
use crate::types::*;
use crate::watcher;

pub const TEST_PAGE: &[u8] = include_bytes!("../assets/test-page.png");

/// SHA-256 over every file (path + bytes) of a build context.
pub fn context_hash(dir: &Path) -> AppResult<String> {
    let files = fsutil::walk_files(dir, &|_, _| false)
        .map_err(|e| AppError::io(&format!("reading {}", dir.display()), e))?;
    let mut text = String::new();
    for (rel, _) in files {
        let h = fsutil::sha256_file(&dir.join(&rel))
            .map_err(|e| AppError::io("hashing build files", e))?;
        text.push_str(&format!(
            "{}\0{h}\n",
            rel.to_string_lossy().replace('\\', "/")
        ));
    }
    Ok(fsutil::sha256_hex(text.as_bytes()))
}

impl Engine {
    // ------------------------------------------------------------- runtime

    /// Detects (and, with `try_start`, starts) the runtime, updating the cached status.
    pub async fn ensure_runtime(&self, try_start: bool) -> AppResult<runtime::DockerCli> {
        let log_path = self.paths.logs.to_string_lossy().into_owned();
        let (status, dirty) = (self.runtime.clone(), self.overview_dirty.clone());
        let on_state = move |s: RuntimeStatus| {
            let (status, dirty) = (status.clone(), dirty.clone());
            tokio::spawn(async move {
                *status.write().await = s;
                dirty.store(true, Ordering::Relaxed);
            });
        };
        let d = runtime::detect(&log_path, try_start, &on_state).await;
        tracing::info!(target: "setup", kind = ?d.status.kind, state = ?d.status.state, checks = ?d.status.checks, "runtime detection");
        *self.runtime.write().await = d.status;
        *self.cli.write().await = d.cli;
        self.mark_dirty();
        match (d.cli, d.error) {
            (Some(cli), _) => {
                self.clear_notified("runtime").await;
                Ok(cli)
            }
            (None, Some(e)) => Err(e),
            (None, None) => Err(runtime::missing_error()),
        }
    }

    pub async fn stack(&self) -> AppResult<Stack> {
        let cli = self.require_cli().await?;
        Ok(Stack::new(
            cli,
            compose::PROJECT,
            &self.paths.compose_file(),
        ))
    }

    // ------------------------------------------------------------- generated files

    /// Writes translator config, the watcher's selection file (if missing) and the compose
    /// file for `images`, naming the installed build contexts.
    pub async fn write_stack_files(&self, images: &BTreeMap<String, String>) -> AppResult<()> {
        let contexts = self.installed_resources.clone();
        self.write_stack_files_with(images, &contexts).await
    }

    /// As `write_stack_files`, with the build contexts at `contexts` (the installer builds
    /// from its temp folder before the app's files are in place).
    pub async fn write_stack_files_with(
        &self,
        images: &BTreeMap<String, String>,
        contexts: &Path,
    ) -> AppResult<()> {
        let cli = self.require_cli().await?;
        let settings = self.settings.read().await.clone();
        let library = PathBuf::from(&settings.advanced.library_dir);
        for d in [
            library.join("downloads").join("mangas"),
            library.join("local"),
        ] {
            std::fs::create_dir_all(&d)
                .map_err(|e| AppError::io("creating the library folder", e))?;
        }
        if let Err(e) = crate::library::ensure_marker(&library, &self.paths.root) {
            tracing::warn!(%e, "could not mark the library folder");
        }
        let base: Option<Value> = fsutil::read_json(&self.paths.translator_base_config())
            .ok()
            .flatten();
        let cfg = compose::translator_config(&settings, base.as_ref());
        fsutil::atomic_write_json(&self.paths.translator_config(), &cfg)
            .map_err(|e| AppError::io("writing translator settings", e))?;
        if !self.paths.watcher_settings().exists() {
            let rules = watcher::SeriesRules {
                translate_new_series_by_default: settings.translate_new_series_by_default,
                ..Default::default()
            };
            watcher::save_rules(&self.paths.watcher_settings(), &rules)?;
        }
        // Hashes come from the contexts actually built (identical content either way).
        let (th, bh) = {
            let (t, b) = (
                self.resources.join("translator"),
                self.resources.join("biboo"),
            );
            tokio::task::spawn_blocking(move || {
                (
                    context_hash(&t).unwrap_or_default(),
                    context_hash(&b).unwrap_or_default(),
                )
            })
            .await
            .unwrap_or_default()
        };
        let gpu_on = self.gpu.read().await.mode == GpuMode::Gpu;
        let input = ComposeInput {
            project: compose::PROJECT.into(),
            images: images.clone(),
            gpu: gpu_on,
            reader_port: settings.advanced.reader_port,
            translator_port: settings.advanced.translator_port,
            watcher_port: self.persisted.lock().await.watcher_port,
            library_dir: cli.host_path(&library),
            reader: if settings.uses_external_reader() {
                let mount = |l: &crate::settings::Location| match l.kind {
                    crate::settings::LocationKind::Folder => {
                        compose::Mount::Bind(cli.host_path(std::path::Path::new(&l.path)))
                    }
                    crate::settings::LocationKind::Volume => compose::Mount::Volume {
                        name: l.volume.clone(),
                        subpath: l.subpath.clone(),
                    },
                };
                let e = &settings.advanced.external_reader;
                compose::ReaderStack::External {
                    downloads: mount(&e.downloads),
                    local: mount(&e.local),
                }
            } else {
                compose::ReaderStack::Managed
            },
            config_dir: cli.host_path(&self.paths.stack_config()),
            watcher_state_dir: cli.host_path(&self.paths.watcher_state_dir()),
            translator_result_dir: cli.host_path(&self.paths.translator_result()),
            translator_context: cli.host_path(&contexts.join("translator")),
            biboo_context: cli.host_path(&contexts.join("biboo")),
            translator_context_hash: th,
            biboo_context_hash: bh,
            time_zone: settings
                .advanced
                .time_zone
                .clone()
                .unwrap_or_else(|| crate::timezone::FALLBACK.into()),
            app_version: self.app_version.clone(),
        };
        let yaml = compose::render(&input);
        fsutil::atomic_write(&self.paths.compose_file(), yaml.as_bytes())
            .map_err(|e| AppError::io("writing the stack file", e))?;
        Ok(())
    }

    // ------------------------------------------------------------- images

    /// Makes sure every image exists: local builds are skipped when an image with the same
    /// build-context hash exists (re-tagged if it has another version's tag); the reader
    /// and FlareSolverr are pulled (a channel tag always, a recorded digest when missing).
    /// `progress(done, total, detail)`.
    pub async fn ensure_images(
        &self,
        images: &BTreeMap<String, String>,
        progress: &(dyn Fn(u64, u64, &str) + Send + Sync),
    ) -> AppResult<()> {
        let cli = self.require_cli().await?;
        let stack = self.stack().await?;
        let res = self.resources.clone();
        // Shares of the whole (in thousandths) by the work each part really does: the
        // translator's build is most of it. Within a part the fraction comes from
        // `Tracker`, which never goes back.
        const SHARE: [u64; 4] = [60, 800, 100, 40];
        let total: u64 = SHARE.iter().sum();
        let start_of = |part: usize| SHARE[..part].iter().sum::<u64>();
        let mut part = 0usize;
        for (svc, dir, subject) in [
            ("biboo", res.join("biboo"), Subject::Watcher),
            ("translator", res.join("translator"), Subject::Translator),
        ] {
            let label = subject.label();
            let (base, share) = (start_of(part), SHARE[part]);
            part += 1;
            let tag = images.get(svc).cloned().unwrap_or_default();
            let hash = {
                let d = dir.clone();
                tokio::task::spawn_blocking(move || context_hash(&d))
                    .await
                    .map_err(|e| AppError::internal(e.to_string()))??
            };
            let current = stack::image_label(cli, &tag, compose::CONTEXT_HASH_LABEL).await;
            if current.as_deref() == Some(hash.as_str()) {
                progress(base + share, total, label);
                continue;
            }
            // Same build files under another version's tag: re-tag instead of rebuilding.
            let mut retagged = false;
            for other in stack::list_our_images(cli)
                .await
                .into_iter()
                .filter(|i| i.starts_with(&format!("biboo-desktop/{svc}:")))
            {
                if stack::image_label(cli, &other, compose::CONTEXT_HASH_LABEL)
                    .await
                    .as_deref()
                    == Some(hash.as_str())
                {
                    stack::tag_image(cli, &other, &tag).await?;
                    tracing::info!(target: "setup", %other, %tag, "re-tagged unchanged image");
                    retagged = true;
                    break;
                }
            }
            if !retagged {
                if !dir.join("Dockerfile").is_file() {
                    return Err(AppError::internal(format!(
                        "build files missing: {}",
                        dir.display()
                    )));
                }
                progress(base, total, label);
                let plan = std::fs::read_to_string(dir.join("Dockerfile"))
                    .map(|t| crate::build_progress::dockerfile_steps(&t))
                    .unwrap_or_default();
                let mut tracker = Tracker::new(subject).with_plan(&plan);
                let mut on_line = |line: &str| {
                    let before = tracker.per_mille();
                    if tracker.feed(line).is_some() || tracker.per_mille() != before {
                        let f = base + share * tracker.per_mille() / 1000;
                        progress(f, total, tracker.phrase());
                    }
                };
                stack.build(svc, &mut on_line, &self.cancel).await?;
            }
            progress(base + share, total, label);
        }
        // The user's own Suwayomi: Biboo's reader and FlareSolverr aren't run, so they
        // aren't fetched either (an existing copy stays for switching back).
        let external = self.external_reader().await;
        for svc in crate::reader_update::UPDATED_SERVICES {
            if external {
                let (base, share) = (start_of(part), SHARE[part]);
                part += 1;
                progress(base + share, total, "");
                continue;
            }
            let subject = if svc == "suwayomi" {
                Subject::Reader
            } else {
                Subject::Helper
            };
            let (base, share) = (start_of(part), SHARE[part]);
            part += 1;
            let image = images.get(svc).cloned().unwrap_or_default();
            // A channel tag (no digest yet) is pulled so a new stack starts on the
            // channel's current release; a recorded digest only when it is missing.
            if image.contains('@') && stack::image_exists(cli, &image).await {
                progress(base + share, total, subject.label());
                continue;
            }
            progress(base, total, subject.label());
            let mut tracker = Tracker::new(subject);
            let mut on_line = |line: &str| {
                let before = tracker.per_mille();
                if tracker.feed(line).is_some() || tracker.per_mille() != before {
                    progress(
                        base + share * tracker.per_mille() / 1000,
                        total,
                        tracker.phrase(),
                    );
                }
            };
            stack
                .pull_with_progress(svc, &mut on_line, &self.cancel)
                .await?;
            progress(base + share, total, subject.label());
        }
        Ok(())
    }

    /// GPU decision with the in-Docker check (cached per image + driver).
    pub async fn decide_gpu(&self, translator_image: &str, verify: bool) -> GpuStatus {
        let setting = self.settings.read().await.advanced.gpu;
        let smi = gpu::query_smi().await;
        let mut verified = None;
        if let gpu::SmiResult::Card(card) = &smi {
            let cached = self.persisted.lock().await.gpu_verification.clone();
            match cached {
                Some(c)
                    if c.image == translator_image && c.driver_version == card.driver_version =>
                {
                    verified = Some(c.cuda_available)
                }
                _ if verify && setting != settings::GpuSetting::Never => {
                    if let Some(cli) = self.cli().await {
                        if stack::image_exists(cli, translator_image).await {
                            let r = gpu::verify_in_docker(cli, translator_image).await;
                            tracing::info!(target: "setup", result = ?r, "GPU check inside Docker");
                            let ok = r.unwrap_or(false);
                            verified = Some(ok);
                            let v = GpuVerification {
                                image: translator_image.into(),
                                driver_version: card.driver_version.clone(),
                                cuda_available: ok,
                            };
                            self.update_persisted(|p| p.gpu_verification = Some(v))
                                .await;
                        }
                    }
                }
                _ => {}
            }
        }
        let status = gpu::decide(setting, &smi, verified);
        *self.gpu.write().await = status.clone();
        self.mark_dirty();
        status
    }

    // ------------------------------------------------------------- start + health

    pub async fn wait_for_reader(&self, timeout: Duration) -> AppResult<()> {
        let deadline = Instant::now() + timeout;
        let client = self.suwayomi().await;
        while Instant::now() < deadline {
            if client.ping().await {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        Err(
            AppError::new(ErrorCode::Internal, "The reader didn't start.")
                .with_detail("Suwayomi did not answer in time"),
        )
    }

    pub async fn wait_for_watcher(&self, timeout: Duration) -> AppResult<()> {
        let deadline = Instant::now() + timeout;
        let client = self.watcher().await;
        while Instant::now() < deadline {
            if client.health().await {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        Err(
            AppError::new(ErrorCode::Internal, "Translation didn't start.")
                .with_detail("watcher /health did not answer in time"),
        )
    }

    /// Brings the stack up and waits until the reader and the watcher answer, then makes
    /// sure the Auto Translate category exists.
    pub async fn start_stack(&self) -> AppResult<()> {
        let external = self.external_reader().await;
        if external {
            // Missing folders: say which and stop here; Docker would only say "invalid mount".
            let problems = self.check_external_reader().await;
            if let Some(p) = problems
                .iter()
                .find(|p| p.id == crate::external_reader::FOLDERS_PROBLEM_ID)
            {
                return Err(AppError::new(ErrorCode::InvalidSetting, p.message.clone())
                    .with_detail(p.detail.clone()));
            }
        }
        // A port can be taken between choosing it and starting (or be held in a way the
        // bind check cannot see). Docker names the container that could not bind: move
        // that service to the next free port and try again, once per service.
        let mut moved: Vec<&'static str> = Vec::new();
        loop {
            let stack = self.stack().await?;
            match stack.up(&[], false).await {
                Ok(()) => break,
                Err(e) if e.code == ErrorCode::PortInUse => {
                    let svc = e.detail.as_deref().and_then(service_that_failed_to_bind);
                    let Some(svc) = svc.filter(|s| !moved.contains(s)) else {
                        return Err(e);
                    };
                    let Some(port) = self.published_port(svc).await else {
                        return Err(e);
                    };
                    tracing::warn!(target: "setup", service = svc, port, "port taken; choosing another");
                    self.move_port(svc, port).await?;
                    moved.push(svc);
                }
                Err(e) => return Err(e),
            }
        }
        if external {
            // Checked above; a Suwayomi that is down or wants a login is shown as a
            // problem and doesn't stop translation.
        } else {
            self.wait_for_reader(Duration::from_secs(300)).await?;
            let client = self.suwayomi().await;
            let schema = client.introspect().await?;
            *self.schema.write().await = Some(schema);
            if let Ok(v) = client.version().await {
                self.note_reader_release(&v).await;
            }
            client.ensure_category(compose::AUTO_TRANSLATE_TAG).await?;
        }
        self.wait_for_watcher(Duration::from_secs(240)).await?;
        Ok(())
    }

    /// The app's start: the recorded images, current settings, compose up. Nothing is
    /// built, pulled or compared.
    pub async fn bring_up(&self) -> AppResult<()> {
        let images = self.installed_images().await?;
        let translator = images.get("translator").cloned().unwrap_or_default();
        self.decide_gpu(&translator, false).await;
        self.write_stack_files(&images).await?;
        self.start_stack().await
    }

    /// Sends the bundled test page through the translator; healthy when the result has
    /// the same size (the 1x1 placeholder bug would fail here).
    pub async fn translate_test_page(&self) -> Result<(), String> {
        let port = self.settings.read().await.advanced.translator_port;
        let cfg: Value = fsutil::read_json(&self.paths.translator_config())
            .ok()
            .flatten()
            .unwrap_or(Value::Null);
        let body = serde_json::json!({
            "image": format!("data:image/png;base64,{}", fsutil::base64_encode(TEST_PAGE)),
            "config": cfg,
        });
        let http = crate::net::client(Duration::from_secs(20 * 60));
        let url = format!("http://127.0.0.1:{port}/translate/image");
        // The translator can take a while to load its models after a recreate.
        let deadline = Instant::now() + Duration::from_secs(600);
        // Its web server answers before the translation worker it starts is ready, and
        // answers 5xx until then (seen on an upgrade: 500 twenty seconds after start).
        let resp = loop {
            match http.post(&url).json(&body).send().await {
                Ok(r) if r.status().is_server_error() && Instant::now() < deadline => {
                    tracing::debug!(status = %r.status(), "translator not ready yet");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                Ok(r) => break r,
                Err(e) if Instant::now() < deadline => {
                    tracing::debug!(%e, "translator not ready yet");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
                Err(e) => return Err(format!("translator unreachable: {e}")),
            }
        };
        if !resp.status().is_success() {
            return Err(format!("translator returned {}", resp.status()));
        }
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        let expected = crate::pages::dimensions_of(TEST_PAGE);
        match crate::pages::dimensions_of(&bytes) {
            Some(d) if Some(d) == expected => Ok(()),
            Some((w, h)) => Err(format!("test page came back as {w}x{h}")),
            None => Err("test page result is not an image".into()),
        }
    }

    /// Every service runs, the reader answers and its library queries work, the watcher
    /// answers, and the translator returns the test page at full size.
    /// With the user's own Suwayomi only Biboo's part is checked: their server being down
    /// is no reason to undo a Repair.
    pub async fn health_check(&self) -> Result<(), String> {
        let stack = self.stack().await.map_err(|e| e.to_string())?;
        let external = self.external_reader().await;
        if !external {
            self.wait_for_reader(Duration::from_secs(300))
                .await
                .map_err(|e| format!("reader: {}", e.detail.unwrap_or(e.message)))?;
            self.suwayomi()
                .await
                .health()
                .await
                .map_err(|e| format!("reader: {}", e.detail.unwrap_or(e.message)))?;
        }
        self.wait_for_watcher(Duration::from_secs(240))
            .await
            .map_err(|e| format!("watcher: {}", e.detail.unwrap_or(e.message)))?;
        let ps = stack.ps().await.map_err(|e| e.to_string())?;
        for &svc in compose::services(external) {
            if !ps.iter().any(|s| s.service == svc && s.running()) {
                return Err(format!("{svc} is not running"));
            }
        }
        self.translate_test_page().await
    }

    pub async fn new_install_info(&self) -> InstallInfo {
        InstallInfo {
            app_version: self.app_version.clone(),
            stack_version: install_state::STACK_VERSION,
            settings_schema: CURRENT_SCHEMA,
            image_tags: compose::image_tags(
                &self.app_version,
                self.settings.read().await.reader_channel(),
            ),
            installed_at: fsutil::now_iso(),
            previous: None,
        }
    }

    /// Replaces channel tags by the digests they point to now, so install.json records
    /// what actually runs.
    pub async fn pin_running_images(&self, images: &mut BTreeMap<String, String>) {
        let Some(cli) = self.cli().await else {
            return;
        };
        for svc in crate::reader_update::UPDATED_SERVICES {
            if let Some(image) = images.get(svc).filter(|i| !i.contains('@')).cloned() {
                if let Some(digest) = crate::reader_update::repo_digest(cli, &image).await {
                    images.insert(svc.into(), digest);
                }
            }
        }
    }

    // ------------------------------------------------------------- setup progress

    pub async fn step(
        &self,
        id: SetupStepId,
        state: StepState,
        detail: Option<String>,
        progress: Option<Progress>,
    ) {
        self.set_setup(|s| {
            if state == StepState::Running {
                s.phase = id.phase();
                s.error = None;
            }
            let st = s.step_mut(id);
            st.state = state;
            if detail.is_some() {
                st.detail = detail;
            }
            st.progress = progress;
        })
        .await;
    }

    // ------------------------------------------------------------- backup

    /// Copies install.json, settings, compose file, translator config, the selection file
    /// and the reader's database into `state\backups\<from>-<time>\`.
    pub async fn snapshot(&self, from: &str) -> AppResult<PathBuf> {
        let dir = self.paths.backups().join(format!(
            "{from}-{}",
            chrono::Utc::now().format("%Y%m%d-%H%M%S")
        ));
        std::fs::create_dir_all(&dir).map_err(|e| AppError::io("creating backup", e))?;
        let settings_src = self
            .settings_backup_before_migration
            .clone()
            .unwrap_or_else(|| self.paths.settings_file());
        for (src, name) in [
            (self.paths.install_file(), "install.json"),
            (settings_src, "settings.json"),
            (self.paths.compose_file(), "docker-compose.yaml"),
            (self.paths.translator_config(), "translator-config.json"),
            (self.paths.watcher_settings(), "biboo-settings.json"),
        ] {
            if src.exists() {
                std::fs::copy(&src, dir.join(name)).map_err(|e| AppError::io("backing up", e))?;
            }
        }
        if self.external_reader().await {
            // Biboo's own reader isn't running; the user's Suwayomi is never backed up.
            return Ok(dir);
        }
        let (library, reader) = (self.library_dir().await, dir.join("reader"));
        tokio::task::spawn_blocking(move || {
            crate::reader_update::backup_reader_state(&library, &reader)
        })
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(|e| AppError::io("backing up the reader's database", e))?;
        Ok(dir)
    }

    /// Puts the backed-up files back (install.json, settings, compose file, configs).
    /// Containers are not touched.
    pub async fn restore_snapshot_files(&self, dir: &Path) -> AppResult<()> {
        for (name, dst) in [
            ("install.json", self.paths.install_file()),
            ("settings.json", self.paths.settings_file()),
            ("docker-compose.yaml", self.paths.compose_file()),
            ("translator-config.json", self.paths.translator_config()),
            ("biboo-settings.json", self.paths.watcher_settings()),
        ] {
            let src = dir.join(name);
            if src.exists() {
                let bytes = std::fs::read(&src).map_err(|e| AppError::io("reading backup", e))?;
                fsutil::atomic_write(&dst, &bytes)
                    .map_err(|e| AppError::io("restoring backup", e))?;
            }
        }
        if let Ok(settings::Loaded::Existing { settings, .. }) =
            settings::load(&self.paths.settings_file())
        {
            *self.settings.write().await = settings;
        }
        Ok(())
    }

    /// Back to the snapshot: files, the reader's database, and the previous containers.
    pub async fn roll_back(&self, dir: &Path) -> AppResult<()> {
        self.restore_snapshot_files(dir).await?;
        let stack = self.stack().await?;
        if self.external_reader().await || !dir.join("reader").exists() {
            // Nothing of a reader to restore (the restored settings name the user's own).
            stack.up(&[], false).await?;
            return Ok(());
        }
        stack.stop(&["suwayomi"]).await?;
        let (backup, library) = (dir.join("reader"), self.library_dir().await);
        tokio::task::spawn_blocking(move || {
            crate::reader_update::restore_reader_state(&backup, &library)
        })
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(|e| AppError::io("restoring the reader's database", e))?;
        // The previous images are kept until the next successful provisioning.
        stack.up(&[], false).await?;
        self.wait_for_reader(Duration::from_secs(300)).await
    }

    /// Installs that imported before settings were carried over: read the old setup's
    /// compose file again (its containers may be gone) and carry its reader settings once.
    /// Part of provisioning only.
    pub async fn carry_settings_of_earlier_import(&self) {
        let (done, source) = {
            let p = self.persisted.lock().await;
            (p.import_settings_carried, p.imported.last().cloned())
        };
        if done || self.external_reader().await {
            return;
        }
        let env = source
            .as_deref()
            .and_then(|p| crate::import::compose_env_in_folder(Path::new(p)));
        match env.filter(|e| !e.is_empty()) {
            Some(env) => {
                if let Ok(s) = self.stack().await {
                    let _ = s.stop(&["suwayomi"]).await;
                }
                let library = self.library_dir().await;
                if let Err(e) = self.carry_reader_settings(&env, &library).await {
                    tracing::warn!(target: "setup", error = ?e, "could not carry the imported setup's reader settings");
                }
            }
            None => {
                self.update_persisted(|p| p.import_settings_carried = true)
                    .await
            }
        }
    }
}

impl SetupState {
    /// The app found no provisioned stack.
    pub fn not_set_up() -> Self {
        let mut s = SetupState::initial();
        s.phase = SetupPhase::Failed;
        s.error = Some(engine::not_set_up());
        s
    }
}

impl Core {
    /// The setup state the app starts with: ready when the installer provisioned a stack.
    pub fn initial_setup(&self) -> SetupState {
        match start_action(&self.paths) {
            StartupAction::Start => SetupState::ready(),
            StartupAction::NotSetUp => SetupState::not_set_up(),
        }
    }

    /// Runs on every launch: bring up the stack the installer provisioned, waiting for
    /// Docker if it is still starting. No setup, upgrade or migration happens here.
    pub async fn start(self: &Arc<Self>) {
        if start_action(&self.paths) == StartupAction::NotSetUp {
            tracing::error!(target: "setup", "no provisioned stack; run the installer");
            self.set_setup(|s| *s = SetupState::not_set_up()).await;
            return;
        }
        let mut delay = 10u64;
        loop {
            match self.ensure_runtime(true).await {
                Ok(_) => break,
                Err(e) => {
                    tracing::warn!(error = ?e, "runtime not available at start-up");
                    self.notify_once(
                        "runtime",
                        "Docker isn't running",
                        "Translation is paused until Docker runs. Open Biboo to start it.",
                        notify::home(),
                    )
                    .await;
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    delay = (delay * 2).min(300);
                }
            }
        }
        {
            let _guard = self.long_op.lock().await;
            if let Err(e) = self.bring_up().await {
                tracing::error!(target: "setup", error = ?e, "start-up failed");
            }
        }
        self.refresh_kick.notify_one();
        self.watchdog_kick.notify_one();
    }
}

/// Start or "not set up", from what the installer left: a readable install record and
/// the compose file. The recorded version is never read.
fn start_action(paths: &crate::paths::AppPaths) -> StartupAction {
    let record = install_state::load_record(&paths.install_file());
    install_state::decide_startup(&record, paths.compose_file().exists())
}

pub fn spawn_start(core: &CoreRef) {
    let core = core.clone();
    tauri::async_runtime::spawn(async move {
        core.start().await;
        core.started.store(true, Ordering::Relaxed);
    });
}

/// The service whose container Docker could not bind, from `compose up` output such as
/// `... on endpoint biboo-desktop-translator-1 (…): Bind for 0.0.0.0:8000 failed: port is already allocated`.
fn service_that_failed_to_bind(output: &str) -> Option<&'static str> {
    let line = output.lines().find(|l| {
        l.contains("port is already allocated")
            || l.contains("address already in use")
            || l.contains("Only one usage of each socket address")
    })?;
    compose::SERVICES
        .into_iter()
        .find(|svc| line.contains(&format!("{}-{svc}-", compose::PROJECT)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_service_that_could_not_bind() {
        // Real output from this machine (2026-12-14), with an old stack on 8000.
        let out = " Container biboo-desktop-flaresolverr-1 Started \n Container biboo-desktop-translator-1 Error response from daemon: failed to set up container networking: driver failed programming external connectivity on endpoint biboo-desktop-translator-1 (9cd4): Bind for 0.0.0.0:8000 failed: port is already allocated \n Container biboo-desktop-biboo-1 not started: interrupted by the failure of Container biboo-desktop-translator-1 \n";
        assert_eq!(service_that_failed_to_bind(out), Some("translator"));
        assert_eq!(
            service_that_failed_to_bind("Container biboo-desktop-suwayomi-1 Starting"),
            None
        );
    }

    #[test]
    fn context_hash_changes_with_content_and_names() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("Dockerfile"), "FROM x").unwrap();
        let a = context_hash(d.path()).unwrap();
        assert_eq!(a, context_hash(d.path()).unwrap());
        std::fs::write(d.path().join("Dockerfile"), "FROM y").unwrap();
        let b = context_hash(d.path()).unwrap();
        assert_ne!(a, b);
        std::fs::write(d.path().join("extra.py"), "").unwrap();
        assert_ne!(b, context_hash(d.path()).unwrap());
    }

    #[test]
    fn test_page_is_full_size() {
        assert_eq!(crate::pages::dimensions_of(TEST_PAGE), Some((764, 1200)));
    }

    #[test]
    fn the_app_never_starts_without_a_provisioned_stack() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::paths::AppPaths::new(dir.path());
        assert_eq!(start_action(&paths), StartupAction::NotSetUp);
        // Nothing was created by looking.
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
        std::fs::create_dir_all(paths.install_file().parent().unwrap()).unwrap();
        std::fs::create_dir_all(paths.compose_file().parent().unwrap()).unwrap();
        let info = install_state::InstallInfo {
            app_version: "0.0.1".into(),
            stack_version: 1,
            settings_schema: 1,
            image_tags: BTreeMap::new(),
            installed_at: "2026-12-14T00:00:00Z".into(),
            previous: None,
        };
        install_state::save(&paths.install_file(), &info).unwrap();
        assert_eq!(
            start_action(&paths),
            StartupAction::NotSetUp,
            "no compose file"
        );
        std::fs::write(paths.compose_file(), b"name: x\n").unwrap();
        assert_eq!(start_action(&paths), StartupAction::Start);
        let s = SetupState::not_set_up();
        assert_eq!(s.phase, SetupPhase::Failed);
        assert_eq!(s.error.unwrap().code, ErrorCode::NotSetUp);
    }
}
