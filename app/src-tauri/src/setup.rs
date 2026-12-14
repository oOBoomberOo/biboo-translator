//! First run, start-up, upgrade and rollback.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::compose::{self, ComposeInput};
use crate::core::{Core, CoreRef};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::fsutil;
use crate::gpu::{self, GpuVerification};
use crate::install_state::{self, HealthOutcome, InstallInfo, StartupAction, UpgradeResolution};
use crate::notify;
use crate::runtime;
use crate::settings::{self, CURRENT_SCHEMA};
use crate::stack::{self, Stack};
use crate::types::*;
use crate::watcher;

const TEST_PAGE: &[u8] = include_bytes!("../assets/test-page.png");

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

impl Core {
    // ------------------------------------------------------------- runtime

    /// Detects (and starts) the runtime, updating the cached status. Returns the CLI.
    pub async fn ensure_runtime(
        self: &Arc<Self>,
        try_start: bool,
    ) -> AppResult<runtime::DockerCli> {
        let log_path = self.paths.logs.to_string_lossy().into_owned();
        let core = self.clone();
        let on_state = move |s: RuntimeStatus| {
            let core = core.clone();
            tauri::async_runtime::spawn(async move {
                *core.runtime.write().await = s;
                core.mark_dirty();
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
    /// file for `images`, in the engine's path style.
    pub async fn write_stack_files(&self, images: &BTreeMap<String, String>) -> AppResult<()> {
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
        let res = self.resource_stack_dir();
        let (tctx, bctx) = (res.join("translator"), res.join("biboo"));
        let (th, bh) = {
            let (t, b) = (tctx.clone(), bctx.clone());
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
            config_dir: cli.host_path(&self.paths.stack_config()),
            watcher_state_dir: cli.host_path(&self.paths.watcher_state_dir()),
            translator_result_dir: cli.host_path(&self.paths.translator_result()),
            translator_context: cli.host_path(&tctx),
            biboo_context: cli.host_path(&bctx),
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
    /// build-context hash exists (re-tagged if it has another version's tag), pinned
    /// third-party images are pulled when missing. `progress(done, total, detail)`.
    pub async fn ensure_images(
        &self,
        images: &BTreeMap<String, String>,
        progress: &(dyn Fn(u64, u64, &str) + Send + Sync),
    ) -> AppResult<()> {
        let cli = self.require_cli().await?;
        let stack = self.stack().await?;
        let res = self.resource_stack_dir();
        let mut done_units = 0u64;
        let total_units = 4u64;
        for (svc, dir, label) in [
            ("biboo", res.join("biboo"), "Preparing the watcher"),
            (
                "translator",
                res.join("translator"),
                "Downloading and preparing translation files",
            ),
        ] {
            let tag = images.get(svc).cloned().unwrap_or_default();
            let hash = {
                let d = dir.clone();
                tokio::task::spawn_blocking(move || context_hash(&d))
                    .await
                    .map_err(|e| AppError::internal(e.to_string()))??
            };
            let current = stack::image_label(cli, &tag, compose::CONTEXT_HASH_LABEL).await;
            if current.as_deref() == Some(hash.as_str()) {
                done_units += 1;
                progress(done_units, total_units, label);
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
                progress(done_units, total_units, label);
                let mut on_step = |d: u64, t: u64| {
                    // Map build steps into this unit for a smooth bar.
                    let frac = (d * 100).checked_div(t).unwrap_or(0);
                    progress(done_units * 100 + frac, total_units * 100, label);
                };
                stack.build(svc, &mut on_step).await?;
            }
            done_units += 1;
            progress(done_units * 100, total_units * 100, label);
        }
        for svc in crate::reader_update::UPDATED_SERVICES {
            let image = images.get(svc).cloned().unwrap_or_default();
            let exists = stack::image_exists(cli, &image).await;
            // A channel tag (no digest yet) is pulled so a new stack starts on the
            // channel's current release; a recorded digest only when it is missing.
            let channel_tag = !image.contains('@');
            if !exists || channel_tag {
                progress(
                    done_units * 100,
                    total_units * 100,
                    "Downloading the reader",
                );
                match stack.pull(&[svc]).await {
                    Ok(()) => {}
                    Err(e) if exists => {
                        tracing::warn!(target: "setup", service = svc, error = ?e, "pull failed; using the local image")
                    }
                    Err(e) => return Err(e),
                }
            }
            done_units += 1;
            progress(
                done_units * 100,
                total_units * 100,
                "Downloading the reader",
            );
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
        self.wait_for_reader(Duration::from_secs(300)).await?;
        let client = self.suwayomi().await;
        let schema = client.introspect().await?;
        *self.schema.write().await = Some(schema);
        if let Ok(v) = client.version().await {
            self.note_reader_release(&v).await;
        }
        client.ensure_category(compose::AUTO_TRANSLATE_TAG).await?;
        self.wait_for_watcher(Duration::from_secs(240)).await?;
        Ok(())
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

    pub async fn health_check(&self) -> HealthOutcome {
        let stack = match self.stack().await {
            Ok(s) => s,
            Err(e) => return HealthOutcome::Failed(e.to_string()),
        };
        if let Err(e) = self.wait_for_reader(Duration::from_secs(300)).await {
            return HealthOutcome::Failed(format!("reader: {}", e.detail.unwrap_or(e.message)));
        }
        if let Err(e) = self.wait_for_watcher(Duration::from_secs(240)).await {
            return HealthOutcome::Failed(format!("watcher: {}", e.detail.unwrap_or(e.message)));
        }
        match stack.ps().await {
            Ok(ps) => {
                for svc in compose::SERVICES {
                    if !ps.iter().any(|s| s.service == svc && s.running()) {
                        return HealthOutcome::Failed(format!("{svc} is not running"));
                    }
                }
            }
            Err(e) => return HealthOutcome::Failed(e.to_string()),
        }
        match self.translate_test_page().await {
            Ok(()) => HealthOutcome::Healthy,
            Err(e) => HealthOutcome::Failed(e),
        }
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

    // ------------------------------------------------------------- first run

    async fn step(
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

    async fn fail_setup(&self, id: SetupStepId, err: AppError) {
        tracing::error!(target: "setup", step = ?id, error = ?err, "setup failed");
        self.set_setup(|s| {
            s.phase = SetupPhase::Failed;
            s.step_mut(id).state = StepState::Failed;
            s.error = Some(err);
        })
        .await;
    }

    /// The first-run assistant. Every step is idempotent, so a restart simply runs it
    /// again and finished work (images, files) is reused.
    pub async fn run_setup(self: &Arc<Self>) {
        let Ok(_guard) = self.long_op.try_lock() else {
            return;
        };
        self.set_setup(|s| *s = SetupState::initial()).await;

        // 1. Checking your PC
        self.step(SetupStepId::CheckingPc, StepState::Running, None, None)
            .await;
        let cli = match self.ensure_runtime(true).await {
            Ok(c) => c,
            Err(e) => return self.fail_setup(SetupStepId::CheckingPc, e).await,
        };
        let images = compose::image_tags(
            &self.app_version,
            self.settings.read().await.reader_channel(),
        );
        let translator = images["translator"].clone();
        if !stack::image_exists(cli, &translator).await {
            let free = fsutil::free_space(&self.paths.root).unwrap_or(u64::MAX);
            const NEED: u64 = 25 * 1024 * 1024 * 1024;
            if free < NEED {
                let e = AppError::new(
                    ErrorCode::DiskFull,
                    format!("Biboo needs about 25 GB of free space to set up, and {} is free. Free up some space, then click Try again.", fsutil::human_bytes(free)),
                );
                return self.fail_setup(SetupStepId::CheckingPc, e).await;
            }
        }
        let kind = match self.runtime.read().await.kind {
            RuntimeKind::DockerDesktop => "Docker Desktop is running",
            RuntimeKind::DockerInWsl => "Docker (in WSL) is running",
            _ => "Docker is running",
        };
        self.step(
            SetupStepId::CheckingPc,
            StepState::Done,
            Some(kind.into()),
            None,
        )
        .await;

        // 2. Checking your graphics card
        self.step(SetupStepId::CheckingGpu, StepState::Running, None, None)
            .await;
        let g = self.decide_gpu(&translator, false).await;
        self.step(
            SetupStepId::CheckingGpu,
            StepState::Done,
            Some(gpu::step_detail(&g)),
            None,
        )
        .await;

        // 3. Preparing the translator
        self.step(
            SetupStepId::PreparingTranslator,
            StepState::Running,
            None,
            None,
        )
        .await;
        if let Err(e) = self.write_stack_files(&images).await {
            return self.fail_setup(SetupStepId::PreparingTranslator, e).await;
        }
        let core = self.clone();
        let progress = move |done: u64, total: u64, detail: &str| {
            let core = core.clone();
            let detail = detail.to_string();
            tauri::async_runtime::spawn(async move {
                core.set_setup(|s| {
                    let st = s.step_mut(SetupStepId::PreparingTranslator);
                    st.detail = Some(detail);
                    st.progress = Some(Progress {
                        done,
                        total,
                        unit: ProgressUnit::Steps,
                    });
                })
                .await;
            });
        };
        if let Err(e) = self.ensure_images(&images, &progress).await {
            return self.fail_setup(SetupStepId::PreparingTranslator, e).await;
        }
        // Now that the image exists, confirm the GPU really works inside Docker.
        let before = self.gpu.read().await.mode;
        let g = self.decide_gpu(&translator, true).await;
        if g.mode != before {
            if let Err(e) = self.write_stack_files(&images).await {
                return self.fail_setup(SetupStepId::PreparingTranslator, e).await;
            }
            self.step(
                SetupStepId::CheckingGpu,
                StepState::Done,
                Some(gpu::step_detail(&g)),
                None,
            )
            .await;
        }
        self.step(
            SetupStepId::PreparingTranslator,
            StepState::Done,
            Some("Ready".into()),
            None,
        )
        .await;

        // 4. Starting the reader
        self.step(SetupStepId::StartingReader, StepState::Running, None, None)
            .await;
        if let Err(e) = self.start_stack().await {
            return self.fail_setup(SetupStepId::StartingReader, e).await;
        }
        let mut info = self.new_install_info().await;
        self.pin_running_images(&mut info.image_tags).await;
        if let Ok(Some(old)) = install_state::load(&self.paths.install_file()) {
            info.previous = Some(old.as_previous());
        }
        if let Err(e) = install_state::save(&self.paths.install_file(), &info) {
            return self.fail_setup(SetupStepId::StartingReader, e).await;
        }
        self.update_persisted(|p| p.setup_completed = true).await;
        self.step(SetupStepId::StartingReader, StepState::Done, None, None)
            .await;
        self.set_setup(|s| s.phase = SetupPhase::Ready).await;
        tracing::info!(target: "setup", "setup finished");
        self.refresh_kick.notify_one();
    }

    // ------------------------------------------------------------- start-up

    /// Runs on every launch: wait for the runtime, then fresh setup, upgrade, or repair.
    pub async fn startup(self: &Arc<Self>) {
        let record = install_state::load_record(&self.paths.install_file());
        let has_library = self.library_dir().await.join("database.mv.db").is_file();
        let action = install_state::decide_startup(&record, has_library, &self.app_version);
        tracing::info!(target: "setup", ?action, version = %self.app_version, "start-up");
        let corrupt = matches!(record, install_state::Record::Corrupt(_));
        if let install_state::Record::Corrupt(why) = &record {
            let aside = self.paths.install_file().with_extension(format!(
                "json.broken-{}",
                chrono::Utc::now().format("%Y%m%d-%H%M%S")
            ));
            tracing::warn!(target: "setup", %why, aside = %aside.display(), "install.json unreadable; repairing with the library kept");
            let _ = std::fs::rename(self.paths.install_file(), &aside);
        }
        if let StartupAction::Downgrade { installed } = &action {
            let e = AppError::new(
                ErrorCode::InvalidSetting,
                format!("A newer version of Biboo ({installed}) set up this PC. Install that version again to keep using it."),
            );
            self.set_setup(|s| {
                s.phase = SetupPhase::Failed;
                s.error = Some(e);
            })
            .await;
            return;
        }
        let completed = self.persisted.lock().await.setup_completed;
        if !completed || action == StartupAction::Fresh {
            self.run_setup().await;
            return;
        }
        // Set up before: wait for the runtime with backoff (Docker Desktop may still be
        // starting after login).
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
        match action {
            StartupAction::Upgrade { from } => self.run_upgrade(&from).await,
            _ => match self.repair_stack().await {
                Ok(()) if corrupt || !self.paths.install_file().exists() => {
                    // Write a fresh record of what now runs.
                    let mut info = self.new_install_info().await;
                    self.pin_running_images(&mut info.image_tags).await;
                    if let Err(e) = install_state::save(&self.paths.install_file(), &info) {
                        tracing::error!(target: "setup", error = ?e, "could not write install.json");
                    }
                }
                Ok(()) => {}
                Err(e) => tracing::error!(target: "setup", error = ?e, "repair at start-up failed"),
            },
        }
        self.refresh_kick.notify_one();
        self.watchdog_kick.notify_one();
    }

    /// Same version: regenerate files, make sure images exist, bring everything up.
    pub async fn repair_stack(self: &Arc<Self>) -> AppResult<()> {
        let _guard = self.long_op.lock().await;
        self.carry_settings_of_earlier_import().await;
        let images = self.active_images().await;
        let translator = images.get("translator").cloned().unwrap_or_default();
        self.decide_gpu(&translator, true).await;
        self.write_stack_files(&images).await?;
        self.ensure_images(&images, &|_, _, _| {}).await?;
        self.start_stack().await
    }

    /// Installs that imported before settings were carried over: read the old setup's
    /// compose file again (its containers may be gone) and carry its reader settings once.
    async fn carry_settings_of_earlier_import(&self) {
        let (done, source) = {
            let p = self.persisted.lock().await;
            (p.import_settings_carried, p.imported.last().cloned())
        };
        if done {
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

    // ------------------------------------------------------------- upgrade

    pub async fn run_upgrade(self: &Arc<Self>, from: &str) {
        if self.persisted.lock().await.failed_upgrade_to.as_deref()
            == Some(self.app_version.as_str())
        {
            tracing::info!(target: "setup", "upgrade to this version was rolled back before; keeping the previous stack");
            if let Err(e) = self.repair_stack().await {
                tracing::error!(target: "setup", error = ?e, "repair of rolled-back stack failed");
            }
            return;
        }
        let _guard = self.long_op.lock().await;
        let Ok(Some(old)) = install_state::load(&self.paths.install_file()) else {
            return;
        };
        tracing::info!(target: "setup", %from, to = %self.app_version, "upgrading");
        let backup = match self.snapshot(from) {
            Ok(b) => b,
            Err(e) => {
                tracing::error!(target: "setup", error = ?e, "snapshot failed; not upgrading");
                return;
            }
        };
        let mut new = self.new_install_info().await;
        // The reader and FlareSolverr are not tied to Biboo versions: keep what runs.
        for svc in crate::reader_update::UPDATED_SERVICES {
            if let Some(running) = old.image_tags.get(svc) {
                new.image_tags.insert(svc.into(), running.clone());
            }
        }
        let changed = install_state::changed_services(&old.image_tags, &new.image_tags);
        tracing::info!(target: "setup", ?changed, "services with new images");

        let attempt = async {
            let translator = new.image_tags["translator"].clone();
            self.decide_gpu(&translator, false).await;
            self.write_stack_files(&new.image_tags).await?;
            self.ensure_images(&new.image_tags, &|_, _, _| {}).await?;
            self.decide_gpu(&translator, true).await;
            self.write_stack_files(&new.image_tags).await?;
            // compose recreates only services whose image or configuration changed.
            self.stack().await?.up(&[], false).await?;
            AppResult::Ok(())
        };
        let health = match attempt.await {
            Ok(()) => self.health_check().await,
            Err(e) => {
                HealthOutcome::Failed(format!("{}: {}", e.message, e.detail.unwrap_or_default()))
            }
        };
        match install_state::resolve_upgrade(&old, new, health) {
            UpgradeResolution::Commit(info) => {
                if let Err(e) = install_state::save(&self.paths.install_file(), &info) {
                    tracing::error!(error = ?e, "could not write install.json");
                }
                if let Some(cli) = self.cli().await {
                    let local = stack::list_our_images(cli).await;
                    for img in install_state::removable_images(&info, &local) {
                        stack::remove_image(cli, &img).await;
                    }
                }
                self.update_persisted(|p| p.failed_upgrade_to = None).await;
                tracing::info!(target: "setup", "upgrade committed");
                notify::show(
                    &self.app,
                    &format!("Updated to version {}", self.app_version),
                    "Everything was kept and translation continues.",
                    notify::home(),
                );
            }
            UpgradeResolution::RollBack { restore, reason } => {
                tracing::error!(target: "setup", %reason, "upgrade failed its health check; rolling back");
                if let Err(e) = self.restore_snapshot(&backup, &restore).await {
                    tracing::error!(target: "setup", error = ?e, "rollback failed");
                }
                let v = self.app_version.clone();
                self.update_persisted(|p| p.failed_upgrade_to = Some(v))
                    .await;
                notify::show(
                    &self.app,
                    "The update didn't work, so we kept your previous version.",
                    "Your library and settings are unchanged.",
                    notify::home(),
                );
            }
        }
    }

    /// Copies install.json, settings, compose file, translator config and the selection
    /// file into `state\backups\<from>-<time>\`.
    fn snapshot(&self, from: &str) -> AppResult<PathBuf> {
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
        Ok(dir)
    }

    async fn restore_snapshot(&self, dir: &Path, restore: &InstallInfo) -> AppResult<()> {
        install_state::save(&self.paths.install_file(), restore)?;
        for (name, dst) in [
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
        // The previous images are kept until the next successful upgrade.
        let stack = self.stack().await?;
        stack.up(&[], false).await?;
        self.wait_for_reader(Duration::from_secs(300)).await
    }
}

pub fn spawn_startup(core: &CoreRef) {
    let core = core.clone();
    tauri::async_runtime::spawn(async move {
        core.startup().await;
        core.started
            .store(true, std::sync::atomic::Ordering::Relaxed);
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
}
