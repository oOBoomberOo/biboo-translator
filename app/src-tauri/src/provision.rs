//! Provisioning: the only install logic in the product. Run by the installer before it
//! writes any file (`Biboo.exe --provision` from its temp folder, headless) and by
//! "Repair setup" in the app. The same routine for a first install, an upgrade, a
//! reinstall or any version over any other; versions are never compared.
//!
//! 1. Preflight, changing nothing: Docker installed and running (started when installed
//!    but stopped, bounded wait), Compose v2, free disk space.
//! 2. No existing setup: configure, pull and build images, start, health check, record.
//!    Existing setup: back up, build what changed, switch, the same health check, and go
//!    back to the previous images if anything fails.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use crate::build_progress::LineGate;
use crate::cancel::Cancel;
use crate::control;
use crate::engine::{Engine, Sink};
use crate::error::{AppError, AppResult, ErrorCode};
use crate::fsutil;
use crate::gpu;
use crate::install_state::{self, InstallInfo, Record};
use crate::installer_ui::{Handles, InstallerUi};
use crate::paths::AppPaths;
use crate::runtime;
use crate::stack;
use crate::types::*;

// Exit codes of `--preflight` / `--provision`; installer.nsi tests the same numbers.
pub const EXIT_OK: i32 = 0;
pub const EXIT_DOCKER_UNAVAILABLE: i32 = 10;
pub const EXIT_NOT_ENOUGH_DISK: i32 = 11;
/// Provisioning failed; nothing that was running changed.
pub const EXIT_FAILED: i32 = 12;
/// The new stack failed; the previous containers run again.
pub const EXIT_ROLLED_BACK: i32 = 13;
/// The new stack failed and going back failed too.
pub const EXIT_ROLLBACK_FAILED: i32 = 14;
/// Biboo is still running (the installer stops it first).
pub const EXIT_APP_RUNNING: i32 = 15;
/// Missing or wrong command-line arguments.
pub const EXIT_USAGE: i32 = 16;
/// The user cancelled; nothing was changed (what this run created was removed).
pub const EXIT_CANCELLED: i32 = 17;

const GB: u64 = 1024 * 1024 * 1024;
/// Free space needed on the drive of Biboo's data folder (Docker's disk is on the system
/// drive too): a first install pulls the reader (~1 GB) and builds the translator image
/// (~10 GB with its models) plus build cache and the library's first chapters.
pub const FIRST_INSTALL_BYTES: u64 = 25 * GB;
/// An existing setup rebuilds at most the translator and watcher images next to the old
/// ones, which are kept until the switch succeeded.
pub const SWITCH_BYTES: u64 = 12 * GB;

/// What provisioning does, from the install record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Fresh,
    Switch(InstallInfo),
}

/// An unreadable record is an error: the existing setup can't be backed up or restored
/// without it, and setting up over it as if new is not what was asked.
pub fn plan(record: &Record) -> AppResult<Plan> {
    match record {
        Record::Missing => Ok(Plan::Fresh),
        Record::Found(info) => Ok(Plan::Switch(info.clone())),
        Record::Corrupt(why) => Err(AppError::new(
            ErrorCode::Io,
            "Biboo's install record is damaged, so the existing setup can't be updated safely.",
        )
        .with_detail(format!("state\\install.json: {why}"))),
    }
}

pub fn required_space(plan: &Plan) -> u64 {
    match plan {
        Plan::Fresh => FIRST_INSTALL_BYTES,
        Plan::Switch(_) => SWITCH_BYTES,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    DockerUnavailable(AppError),
    NotEnoughDisk {
        need: u64,
        free: u64,
    },
    /// Nothing that was running changed.
    Failed(AppError),
    RolledBack(String),
    RollbackFailed(String),
    /// The user stopped it before anything that runs was switched; what this run
    /// created is gone again.
    Cancelled,
}

impl Outcome {
    pub fn exit_code(&self) -> i32 {
        match self {
            Outcome::Ok => EXIT_OK,
            Outcome::Cancelled => EXIT_CANCELLED,
            Outcome::DockerUnavailable(_) => EXIT_DOCKER_UNAVAILABLE,
            Outcome::NotEnoughDisk { .. } => EXIT_NOT_ENOUGH_DISK,
            Outcome::Failed(_) => EXIT_FAILED,
            Outcome::RolledBack(_) => EXIT_ROLLED_BACK,
            Outcome::RollbackFailed(_) => EXIT_ROLLBACK_FAILED,
        }
    }

    /// What the window shows (and the headless run prints) when it didn't work.
    pub fn error(&self) -> Option<AppError> {
        match self {
            Outcome::Ok => None,
            Outcome::Cancelled => Some(AppError::new(
                ErrorCode::Cancelled,
                "Setup was cancelled. Nothing was changed.",
            )),
            Outcome::DockerUnavailable(e) | Outcome::Failed(e) => Some(e.clone()),
            Outcome::NotEnoughDisk { need, free } => Some(AppError::new(
                ErrorCode::DiskFull,
                format!(
                    "Biboo needs about {} of free space, and {} is free. Free up some space, then try again.",
                    fsutil::human_bytes(*need),
                    fsutil::human_bytes(*free)
                ),
            )),
            Outcome::RolledBack(reason) => Some(
                AppError::new(
                    ErrorCode::Internal,
                    "The new setup didn't pass its checks, so the previous one was restored and runs again.",
                )
                .with_detail(reason.clone()),
            ),
            Outcome::RollbackFailed(reason) => Some(
                AppError::new(
                    ErrorCode::Internal,
                    "The new setup didn't pass its checks, and restoring the previous one didn't work either.",
                )
                .with_detail(reason.clone()),
            ),
        }
    }
}

// ---------------------------------------------------------------- preflight

/// Read-only view of the PC for the preflight.
#[allow(async_fn_in_trait)]
pub trait Probe {
    /// Docker installed, running (started and waited for if stopped) and Compose v2.
    async fn docker(&mut self) -> AppResult<()>;
    fn free_bytes(&self) -> AppResult<u64>;
    fn record(&self) -> Record;
}

/// Everything is checked before anything changes; a failure changes nothing.
pub async fn preflight(probe: &mut impl Probe) -> Result<Plan, Outcome> {
    if let Err(e) = probe.docker().await {
        return Err(Outcome::DockerUnavailable(e));
    }
    let plan = plan(&probe.record()).map_err(Outcome::Failed)?;
    let need = required_space(&plan);
    let free = probe.free_bytes().map_err(Outcome::Failed)?;
    if free < need {
        return Err(Outcome::NotEnoughDisk { need, free });
    }
    Ok(plan)
}

fn free_bytes(paths: &AppPaths) -> AppResult<u64> {
    fsutil::free_space(&paths.root).map_err(|e| AppError::io("reading the free disk space", e))
}

/// The preflight of `--preflight`: no engine, so not even settings are written.
struct SystemProbe<'a> {
    paths: &'a AppPaths,
}

impl Probe for SystemProbe<'_> {
    async fn docker(&mut self) -> AppResult<()> {
        let noop = |_s: RuntimeStatus| {};
        let d = runtime::detect(&self.paths.logs.to_string_lossy(), true, &noop).await;
        match (d.cli, d.error) {
            (Some(_), _) => Ok(()),
            (None, Some(e)) => Err(e),
            (None, None) => Err(runtime::missing_error()),
        }
    }
    fn free_bytes(&self) -> AppResult<u64> {
        free_bytes(self.paths)
    }
    fn record(&self) -> Record {
        install_state::load_record(&self.paths.install_file())
    }
}

/// The preflight inside a provisioning run (keeps the engine's Docker CLI).
struct EngineProbe<'a> {
    engine: &'a Engine,
}

impl Probe for EngineProbe<'_> {
    async fn docker(&mut self) -> AppResult<()> {
        self.engine.ensure_runtime(true).await.map(|_| ())
    }
    fn free_bytes(&self) -> AppResult<u64> {
        free_bytes(&self.engine.paths)
    }
    fn record(&self) -> Record {
        install_state::load_record(&self.engine.paths.install_file())
    }
}

// ---------------------------------------------------------------- provisioning

/// The steps of provisioning, so their order, the restore and the rollback are testable.
#[allow(async_fn_in_trait)]
pub trait ProvisionOps {
    /// Existing setup: back up records, configuration and the reader's database.
    async fn snapshot(&mut self, plan: &Plan) -> AppResult<()>;
    /// Configuration, GPU decision, images. Running containers are not touched.
    async fn prepare(&mut self, plan: &Plan) -> AppResult<()>;
    /// Start (or switch) the containers.
    async fn start(&mut self, plan: &Plan) -> AppResult<()>;
    async fn health(&mut self) -> Result<(), String>;
    /// Record what runs and point the compose file at the installed build contexts.
    async fn commit(&mut self, plan: &Plan) -> AppResult<()>;
    /// Existing setup, nothing started yet: put the backed-up files back.
    async fn restore_files(&mut self) -> AppResult<()>;
    /// Existing setup after the switch: files, database and the previous containers.
    async fn roll_back(&mut self) -> AppResult<()>;
    /// First install that failed after starting: remove what was started.
    async fn take_down(&mut self);
    /// The user asked to stop.
    fn cancelled(&self) -> bool;
    /// First install that was cancelled: remove its containers and network, the images it
    /// built or downloaded and the folders it created, so the PC is as before.
    async fn clean_up(&mut self);
    /// From here on stopping isn't safe (an existing setup is about to be switched over,
    /// a first install is about to be recorded): the Cancel button goes off and later
    /// requests are ignored. False when a request got in first: the run stops instead.
    fn lock_cancel(&mut self) -> bool;
}

fn text(e: &AppError) -> String {
    match &e.detail {
        Some(d) => format!("{}: {d}", e.message),
        None => e.message.clone(),
    }
}

/// Stops a run that was cancelled before anything running changed: an existing setup gets
/// its backed-up files back; a first install loses what it created.
async fn stop_cancelled(ops: &mut impl ProvisionOps, switch: bool) -> Outcome {
    tracing::warn!(target: "setup", switch, "provisioning cancelled");
    if switch {
        if let Err(r) = ops.restore_files().await {
            return Outcome::RollbackFailed(format!("cancelled; restoring files: {}", text(&r)));
        }
    } else {
        ops.clean_up().await;
    }
    Outcome::Cancelled
}

pub async fn run(ops: &mut impl ProvisionOps, plan: &Plan) -> Outcome {
    let switch = matches!(plan, Plan::Switch(_));
    if ops.cancelled() {
        return stop_cancelled(ops, switch).await;
    }
    if switch {
        if let Err(e) = ops.snapshot(plan).await {
            return Outcome::Failed(e);
        }
    }
    if let Err(e) = ops.prepare(plan).await {
        if ops.cancelled() || e.code == ErrorCode::Cancelled {
            return stop_cancelled(ops, switch).await;
        }
        if switch {
            if let Err(r) = ops.restore_files().await {
                tracing::error!(target: "setup", error = ?r, "restoring the backed-up files failed");
                return Outcome::RollbackFailed(format!(
                    "{}; restoring files: {}",
                    text(&e),
                    text(&r)
                ));
            }
        }
        return Outcome::Failed(e);
    }
    // An existing setup: the last point where it can stop with nothing changed. Its
    // switch is never stopped halfway.
    if switch && !ops.lock_cancel() {
        return stop_cancelled(ops, true).await;
    }
    // A first install can still stop while it starts and is checked: what it started is
    // removed. Once it is being recorded it is too late.
    let mut stoppable = !switch;
    let failure = match ops.start(plan).await {
        Err(e) => Some(format!("starting: {}", text(&e))),
        Ok(()) => match ops.health().await {
            Err(r) => Some(format!("health check: {r}")),
            Ok(()) => {
                if stoppable {
                    if !ops.lock_cancel() {
                        return stop_cancelled(ops, false).await;
                    }
                    stoppable = false;
                }
                ops.commit(plan)
                    .await
                    .err()
                    .map(|e| format!("recording the setup: {}", text(&e)))
            }
        },
    };
    if stoppable && ops.cancelled() {
        return stop_cancelled(ops, false).await;
    }
    let Some(reason) = failure else {
        return Outcome::Ok;
    };
    tracing::error!(target: "setup", %reason, switch, "provisioning failed");
    if !switch {
        ops.take_down().await;
        return Outcome::Failed(
            AppError::new(ErrorCode::Internal, "Biboo couldn't be set up.").with_detail(reason),
        );
    }
    // Rolled back means the previous stack runs and passes the same health check.
    match ops.roll_back().await {
        Err(e) => Outcome::RollbackFailed(format!("{reason}; going back: {}", text(&e))),
        Ok(()) => match ops.health().await {
            Ok(()) => Outcome::RolledBack(reason),
            Err(r) => Outcome::RollbackFailed(format!(
                "{reason}; the previous setup didn't pass its health check either: {r}"
            )),
        },
    }
}

impl Outcome {
    /// Stopped before anything that runs was changed: the preflight failed, or the
    /// images couldn't be prepared and the backed-up files are back.
    pub fn nothing_changed(&self) -> bool {
        matches!(
            self,
            Outcome::DockerUnavailable(_)
                | Outcome::NotEnoughDisk { .. }
                | Outcome::Failed(_)
                | Outcome::Cancelled
        )
    }
}

/// The setup state after a provisioning run. The window routes on the phase.
/// - Success, or a rollback whose restored stack passed the health check: `ready`.
/// - Nothing changed, with the state from before a Repair (`before`): that state again,
///   so `ready` stays `ready` and `failed` stays `failed`.
/// - Otherwise (rollback failed; or the installer's run, which has no earlier state):
///   `failed` with the error.
pub fn settle(s: &mut SetupState, before: Option<&SetupState>, outcome: &Outcome) {
    match (outcome, before) {
        // Committing already marked the steps done and the phase ready.
        (Outcome::Ok, _) => s.phase = SetupPhase::Ready,
        // The reason is shown as a Problem in the overview (`repair_problem`).
        (Outcome::RolledBack(_), _) => *s = SetupState::ready(),
        (o, Some(before)) if o.nothing_changed() => *s = before.clone(),
        _ => {
            s.phase = SetupPhase::Failed;
            for st in &mut s.steps {
                if st.state == StepState::Running {
                    st.state = StepState::Failed;
                }
            }
            s.error = outcome.error();
        }
    }
}

/// Id of the overview Problem left by a Repair that was rolled back or couldn't run.
/// "Try again" on it (`retry_problem`) runs the repair again; it is never retried
/// automatically.
pub const REPAIR_PROBLEM_ID: &str = "repair";
pub const REPAIR_ROLLED_BACK_MESSAGE: &str =
    "Repair didn't work, so your previous setup is still running";
pub const REPAIR_UNCHANGED_MESSAGE: &str = "Repair couldn't run. Nothing was changed.";

/// The Problem a Repair leaves in the overview: when it was rolled back (the previous
/// setup runs) or stopped before changing anything. A failed rollback is the setup
/// error itself.
pub fn repair_problem(outcome: &Outcome, logs: &Path, at: String) -> Option<Problem> {
    let (message, reason) = match outcome {
        Outcome::RolledBack(reason) => (REPAIR_ROLLED_BACK_MESSAGE, reason.clone()),
        o if o.nothing_changed() => {
            let e = o.error()?;
            let reason = match e.detail {
                Some(d) => format!("{} ({d})", e.message.trim_end_matches('.')),
                None => e.message.trim_end_matches('.').to_string(),
            };
            (REPAIR_UNCHANGED_MESSAGE, reason)
        }
        _ => return None,
    };
    Some(Problem {
        id: REPAIR_PROBLEM_ID.into(),
        series_id: 0,
        series: String::new(),
        chapter: String::new(),
        message: message.into(),
        detail: format!(
            "{reason}. Details are in the log folder: {}",
            logs.display()
        ),
        attempts: 1,
        last_attempt_at: at,
        cover_url: None,
        fix_in_settings: false,
    })
}

/// The folders a first install creates (the stack's files, Biboo's state, the default
/// library), and which of them did not exist before this run. Recorded before anything
/// is written, so a cancelled first install removes exactly what it created.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreatedPaths {
    new_dirs: Vec<PathBuf>,
}

impl CreatedPaths {
    pub fn before(paths: &AppPaths) -> CreatedPaths {
        CreatedPaths {
            new_dirs: [
                paths.stack.clone(),
                paths.state.clone(),
                paths.default_library(),
            ]
            .into_iter()
            .filter(|d| !d.exists())
            .collect(),
        }
    }

    /// Removes the folders this run created; folders that existed before stay.
    pub fn remove(&self) {
        for d in &self.new_dirs {
            if d.exists() {
                match std::fs::remove_dir_all(d) {
                    Ok(()) => {
                        tracing::info!(target: "setup", dir = %d.display(), "removed what the cancelled setup created")
                    }
                    Err(e) => {
                        tracing::error!(target: "setup", dir = %d.display(), %e, "could not remove what the cancelled setup created")
                    }
                }
            }
        }
    }
}

/// The real steps.
struct EngineSteps {
    engine: Arc<Engine>,
    backup: Option<PathBuf>,
    new: Option<InstallInfo>,
    fresh: bool,
    created: CreatedPaths,
    /// First install: the images that were not on this PC before this run.
    new_images: Vec<String>,
}

impl EngineSteps {
    /// A first install's start and health check stop when cancelled; an existing setup's
    /// switch is never interrupted.
    async fn unless_cancelled<T>(
        &self,
        work: impl std::future::Future<Output = T>,
        cancelled: T,
    ) -> T {
        if !self.fresh {
            return work.await;
        }
        tokio::select! {
            r = work => r,
            _ = self.engine.cancel.requested() => cancelled,
        }
    }
}

impl ProvisionOps for EngineSteps {
    async fn snapshot(&mut self, plan: &Plan) -> AppResult<()> {
        let from = match plan {
            Plan::Switch(old) => old.app_version.clone(),
            Plan::Fresh => "none".into(),
        };
        let dir = self.engine.snapshot(&from).await?;
        tracing::info!(target: "setup", backup = %dir.display(), "backed up the existing setup");
        self.backup = Some(dir);
        Ok(())
    }

    async fn prepare(&mut self, plan: &Plan) -> AppResult<()> {
        let e = &self.engine;
        e.step(SetupStepId::CheckingGpu, StepState::Running, None, None)
            .await;
        let mut new = e.new_install_info().await;
        if let Plan::Switch(old) = plan {
            // The reader and FlareSolverr follow their channels, not Biboo versions.
            for svc in crate::reader_update::UPDATED_SERVICES {
                if let Some(running) = old.image_tags.get(svc) {
                    new.image_tags.insert(svc.into(), running.clone());
                }
            }
            let changed = install_state::changed_services(&old.image_tags, &new.image_tags);
            tracing::info!(target: "setup", ?changed, "services with new images");
        }
        let translator = new.image_tags["translator"].clone();
        let g = e.decide_gpu(&translator, false).await;
        e.step(
            SetupStepId::CheckingGpu,
            StepState::Done,
            Some(gpu::step_detail(&g)),
            None,
        )
        .await;

        e.step(
            SetupStepId::PreparingTranslator,
            StepState::Running,
            None,
            None,
        )
        .await;
        e.write_stack_files_with(&new.image_tags, &e.resources)
            .await?;
        if self.fresh {
            if let Some(cli) = e.cli().await {
                for image in new.image_tags.values() {
                    if !stack::image_exists(cli, image).await {
                        self.new_images.push(image.clone());
                    }
                }
            }
        }
        // Updates are applied in the order they happen, by one consumer: a task per
        // update (as before) finished in any order, so the percentage jumped back.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(u64, u64, String)>();
        let engine = self.engine.clone();
        let consumer = tokio::spawn(async move {
            let mut best = 0u64;
            while let Some((done, total, detail)) = rx.recv().await {
                best = best.max(done);
                engine
                    .set_setup(|s| {
                        let st = s.step_mut(SetupStepId::PreparingTranslator);
                        st.detail = Some(detail);
                        st.progress = Some(Progress {
                            done: best,
                            total,
                            unit: ProgressUnit::Steps,
                        });
                    })
                    .await;
            }
        });
        let progress = move |done: u64, total: u64, detail: &str| {
            let _ = tx.send((done, total, detail.to_string()));
        };
        let built = e.ensure_images(&new.image_tags, &progress).await;
        // Closing the channel ends the consumer once every update is shown.
        drop(progress);
        let _ = consumer.await;
        built?;
        // Now that the image exists, confirm the GPU really works inside Docker.
        let before = e.gpu.read().await.mode;
        let g = e.decide_gpu(&translator, true).await;
        if g.mode != before {
            e.write_stack_files_with(&new.image_tags, &e.resources)
                .await?;
            e.step(
                SetupStepId::CheckingGpu,
                StepState::Done,
                Some(gpu::step_detail(&g)),
                None,
            )
            .await;
        }
        e.step(
            SetupStepId::PreparingTranslator,
            StepState::Done,
            Some("Ready".into()),
            None,
        )
        .await;
        self.new = Some(new);
        Ok(())
    }

    async fn start(&mut self, _plan: &Plan) -> AppResult<()> {
        let e = &self.engine;
        e.step(SetupStepId::StartingReader, StepState::Running, None, None)
            .await;
        e.carry_settings_of_earlier_import().await;
        // compose recreates only the services whose image or configuration changed.
        let cancelled = Err(AppError::new(ErrorCode::Cancelled, "Setup was cancelled."));
        let engine = self.engine.clone();
        self.unless_cancelled(async move { engine.start_stack().await }, cancelled)
            .await
    }

    async fn health(&mut self) -> Result<(), String> {
        self.engine
            .step(
                SetupStepId::StartingReader,
                StepState::Running,
                Some("Translating a test page".into()),
                None,
            )
            .await;
        let engine = self.engine.clone();
        self.unless_cancelled(
            async move { engine.health_check().await },
            Err("cancelled".into()),
        )
        .await
    }

    async fn commit(&mut self, plan: &Plan) -> AppResult<()> {
        let e = &self.engine;
        let mut info = self
            .new
            .take()
            .ok_or_else(|| AppError::internal("commit before prepare"))?;
        e.pin_running_images(&mut info.image_tags).await;
        if let Plan::Switch(old) = plan {
            info = old.upgraded(info);
        }
        // From now on the compose file names the installed build contexts, not the
        // installer's temp folder (Compose leaves `build` out of its config hash, so the
        // running containers are not recreated for this).
        e.write_stack_files(&info.image_tags).await?;
        install_state::save(&e.paths.install_file(), &info)?;
        if let Some(cli) = e.cli().await {
            let local = stack::list_our_images(cli).await;
            for img in install_state::removable_images(&info, &local) {
                stack::remove_image(cli, &img).await;
            }
        }
        e.step(SetupStepId::StartingReader, StepState::Done, None, None)
            .await;
        e.set_setup(|s| s.phase = SetupPhase::Ready).await;
        tracing::info!(target: "setup", version = %info.app_version, "provisioning committed");
        Ok(())
    }

    async fn restore_files(&mut self) -> AppResult<()> {
        match &self.backup {
            Some(dir) => self.engine.restore_snapshot_files(dir).await,
            None => Ok(()),
        }
    }

    async fn roll_back(&mut self) -> AppResult<()> {
        let dir = self
            .backup
            .clone()
            .ok_or_else(|| AppError::internal("no backup to go back to"))?;
        self.engine.roll_back(&dir).await
    }

    async fn take_down(&mut self) {
        if let Ok(s) = self.engine.stack().await {
            if let Err(e) = s.down(false).await {
                tracing::error!(target: "setup", error = ?e, "removing the containers of the failed setup failed");
            }
        }
    }

    fn cancelled(&self) -> bool {
        self.engine.cancel.is_requested()
    }

    async fn clean_up(&mut self) {
        // Containers and network first (compose needs its file), then the images that
        // weren't here before (one that something else uses by now stays: no force),
        // then the folders. Docker's build cache is shared with the PC's other projects
        // and is left alone.
        self.take_down().await;
        if let Some(cli) = self.engine.cli().await {
            for image in &self.new_images {
                stack::remove_image(cli, image).await;
            }
        }
        self.created.remove();
    }

    fn lock_cancel(&mut self) -> bool {
        let locked = self.engine.cancel.lock();
        if locked {
            self.engine.allow_cancel(false);
        }
        locked
    }
}

/// Preflight and provisioning on `engine`, reporting progress through its sink.
/// `before`: the app's setup state when a Repair started, given back when the run
/// changed nothing (the installer's run has none). `created`: what didn't exist before
/// this run (removed again when a first install is cancelled).
pub async fn provision(
    engine: &Arc<Engine>,
    before: Option<&SetupState>,
    created: CreatedPaths,
) -> Outcome {
    let gpu_before = engine.gpu.read().await.clone();
    engine.set_setup(|s| *s = SetupState::initial()).await;
    engine
        .step(
            SetupStepId::CheckingPc,
            StepState::Running,
            Some("Checking Docker".into()),
            None,
        )
        .await;
    let outcome = match preflight(&mut EngineProbe { engine }).await {
        Err(o) => o,
        Ok(plan) => {
            let kind = match engine.runtime.read().await.kind {
                RuntimeKind::DockerDesktop => "Docker Desktop is running",
                RuntimeKind::DockerInWsl => "Docker (in WSL) is running",
                _ => "Docker is running",
            };
            engine
                .step(
                    SetupStepId::CheckingPc,
                    StepState::Done,
                    Some(kind.into()),
                    None,
                )
                .await;
            tracing::info!(target: "setup", fresh = plan == Plan::Fresh, version = %engine.app_version, "provisioning");
            let mut steps = EngineSteps {
                engine: engine.clone(),
                backup: None,
                new: None,
                fresh: plan == Plan::Fresh,
                created,
                new_images: Vec::new(),
            };
            run(&mut steps, &plan).await
        }
    };
    if let Some(err) = outcome.error() {
        tracing::error!(target: "setup", code = outcome.exit_code(), error = ?err, "provisioning did not finish");
    }
    if outcome.nothing_changed() {
        // The running stack was written with this GPU decision; preparing may have
        // made another one.
        *engine.gpu.write().await = gpu_before;
    }
    engine.set_setup(|s| settle(s, before, &outcome)).await;
    outcome
}

// ---------------------------------------------------------------- headless runs

/// One progress line for the installer's log from a setup state: the running (or failed)
/// step's detail (what is happening, e.g. "Installing system packages: 142 of 331"), or
/// its label when it has none; one label per line, never "step: detail". A line without
/// numbers of its own gets the step's percentage, in steps of 5.
pub fn progress_line(state: &SetupState) -> Option<String> {
    let st = state
        .steps
        .iter()
        .find(|s| s.state == StepState::Running || s.state == StepState::Failed)
        .or_else(|| {
            state
                .steps
                .iter()
                .rev()
                .find(|s| s.state == StepState::Done)
        })?;
    let mut line = st.detail.clone().unwrap_or_else(|| st.label.clone());
    if !line.chars().any(|c| c.is_ascii_digit()) {
        if let Some(p) = st.progress.as_ref().filter(|p| p.total > 0) {
            let pct = (p.done * 100 / p.total).min(100) / 5 * 5;
            line.push_str(&format!(" ({pct}%)"));
        }
    }
    if st.state == StepState::Failed {
        line.push_str(" - failed");
    }
    Some(line)
}

/// What the installer's status text says: the running step's detail, or its label.
pub fn status_text(state: &SetupState) -> String {
    let running = state
        .steps
        .iter()
        .find(|s| s.state == StepState::Running || s.state == StepState::Failed);
    match running {
        Some(st) => st.detail.clone().unwrap_or_else(|| st.label.clone()),
        None => state
            .steps
            .iter()
            .rev()
            .find(|s| s.state == StepState::Done)
            .map(|s| s.detail.clone().unwrap_or_else(|| s.label.clone()))
            .unwrap_or_default(),
    }
}

/// Provisioning's progress for the installer's bar, 0..=1, by the real work of each step:
/// checks are quick, preparing the images is most of it (its own fraction comes from the
/// builds and downloads), starting and the test page are the rest.
pub fn overall_fraction(state: &SetupState) -> f64 {
    if state.phase == SetupPhase::Ready {
        return 1.0;
    }
    let weight = |id: SetupStepId| match id {
        SetupStepId::CheckingPc => 0.02,
        SetupStepId::CheckingGpu => 0.01,
        SetupStepId::PreparingTranslator => 0.87,
        SetupStepId::StartingReader => 0.10,
    };
    state
        .steps
        .iter()
        .map(|st| {
            let w = weight(st.id);
            match st.state {
                StepState::Done => w,
                StepState::Running => {
                    let inner = match (&st.progress, st.id) {
                        (Some(p), _) if p.total > 0 => p.done as f64 / p.total as f64,
                        // The test page comes after the start: a real boundary.
                        (_, SetupStepId::StartingReader)
                            if st.detail.as_deref() == Some("Translating a test page") =>
                        {
                            0.5
                        }
                        _ => 0.0,
                    };
                    w * inner.clamp(0.0, 1.0)
                }
                _ => 0.0,
            }
        })
        .sum::<f64>()
        .min(1.0)
}

/// Writes progress lines to stdout (the installer streams them into its details list),
/// paced by a `LineGate`, and drives the installer's bar and status text when it passed
/// their handles. `tick` (four times a second) writes what was held back.
#[derive(Clone)]
pub struct PrintSink {
    gate: Arc<std::sync::Mutex<LineGate>>,
    ui: Arc<std::sync::Mutex<Option<InstallerUi>>>,
    /// Cancel was requested: the status stays `STOPPING` and no more progress is written.
    stopping: Arc<std::sync::atomic::AtomicBool>,
}

impl Default for PrintSink {
    fn default() -> Self {
        PrintSink::new(None)
    }
}

impl PrintSink {
    pub fn new(ui: Option<InstallerUi>) -> Self {
        PrintSink {
            gate: Arc::new(std::sync::Mutex::new(LineGate::new(Instant::now()))),
            ui: Arc::new(std::sync::Mutex::new(ui)),
            stopping: Arc::default(),
        }
    }

    fn with_ui(&self, f: impl FnOnce(&mut InstallerUi)) {
        let mut ui = self.ui.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(ui) = ui.as_mut() {
            f(ui);
        }
    }

    fn is_stopping(&self) -> bool {
        self.stopping.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn tick(&self) {
        if self.is_stopping() {
            return;
        }
        let now = Instant::now();
        let line = {
            let mut g = self.gate.lock().unwrap_or_else(|p| p.into_inner());
            g.tick(now)
        };
        if let Some(l) = line {
            say(&l);
        }
        self.with_ui(|ui| ui.tick(now));
    }

    /// Cancel was requested: the Cancel button goes off and the status says so.
    pub fn stopping(&self) {
        self.stopping
            .store(true, std::sync::atomic::Ordering::SeqCst);
        say(STOPPING);
        self.with_ui(|ui| {
            ui.allow_cancel(false);
            ui.say_now(STOPPING);
        });
    }

    /// Provisioning succeeded: the installer's own bar positions carry on from here.
    pub fn hand_back(&self) {
        self.with_ui(|ui| ui.hand_back());
    }
}

/// The same words as `bibooCancelling` in English.nsh (the installer writes them first).
pub const STOPPING: &str = "Stopping...";

pub fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
    tracing::info!(target: "setup", "{line}");
}

impl Sink for PrintSink {
    fn setup_changed(&self, state: &SetupState) {
        if self.is_stopping() {
            return;
        }
        let now = Instant::now();
        let (text, f) = (status_text(state), overall_fraction(state));
        self.with_ui(|ui| ui.update(&text, f, now));
        let Some(line) = progress_line(state) else {
            return;
        };
        let out = {
            let mut g = self.gate.lock().unwrap_or_else(|p| p.into_inner());
            g.offer(line, now)
        };
        if let Some(l) = out {
            say(&l);
        }
    }

    fn cancel_allowed(&self, allowed: bool) {
        self.with_ui(|ui| ui.allow_cancel(allowed));
    }
}

/// Listens for the installer's Cancel (its event, when it passed one) and for the
/// installer going away.
fn watch_for_cancel(event: Option<&str>) -> Cancel {
    let cancel = Cancel::new();
    if let Some(event) = event {
        crate::cancel::watch_event(&cancel, event);
    }
    crate::cancel::watch_parent(&cancel);
    cancel
}

fn block_on<F: std::future::Future<Output = i32>>(f: F) -> i32 {
    match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt.block_on(f),
        Err(e) => {
            say(&format!("Biboo couldn't start its setup: {e}"));
            EXIT_FAILED
        }
    }
}

fn report(outcome: &Outcome) -> i32 {
    match outcome.error() {
        None => say("Biboo is set up."),
        Some(e) => say(&match &e.detail {
            Some(d) => format!("{} ({d})", e.message),
            None => e.message.clone(),
        }),
    }
    outcome.exit_code()
}

/// `Biboo.exe --preflight`: the checks only. Writes nothing. Stops when cancelled (it can
/// wait minutes for Docker Desktop to start).
pub fn run_preflight(paths: &AppPaths, cancel_event: Option<&str>) -> i32 {
    block_on(async {
        let cancel = watch_for_cancel(cancel_event);
        say("Checking Docker");
        let mut probe = SystemProbe { paths };
        tokio::select! {
            r = preflight(&mut probe) => match r {
                Ok(_) => {
                    say("Docker is ready and there is enough free space.");
                    EXIT_OK
                }
                Err(o) => report(&o),
            },
            _ = cancel.requested() => report(&Outcome::Cancelled),
        }
    })
}

/// `Biboo.exe --provision --resources <stack dir> --install-dir <dir> [--ui-progress <h>
/// --ui-status <h> --ui-cancel <h>]`, run by the installer from its temp folder before it
/// writes any file.
pub fn run_provision(
    paths: AppPaths,
    resources: &Path,
    install_dir: &Path,
    handles: Handles,
    cancel_event: Option<&str>,
) -> i32 {
    if control::instance_running() {
        say("Biboo is still running. Close it from the tray, then try again.");
        return EXIT_APP_RUNNING;
    }
    for ctx in ["translator", "biboo"] {
        if !resources.join(ctx).join("Dockerfile").is_file() {
            say(&format!(
                "The installer's build files are missing ({}).",
                resources.join(ctx).display()
            ));
            return EXIT_USAGE;
        }
    }
    let installed = install_dir.join("resources").join("stack");
    // Before anything is written: what a cancelled first install has to remove again.
    let created = CreatedPaths::before(&paths);
    let cancel_event = cancel_event.map(str::to_string);
    block_on(async move {
        let cancel = watch_for_cancel(cancel_event.as_deref());
        let sink = PrintSink::new(InstallerUi::new(handles));
        let mut engine = match Engine::new(
            paths,
            VERSION.to_string(),
            resources.to_path_buf(),
            installed,
            Box::new(sink.clone()),
        ) {
            Ok(e) => e,
            Err(e) => return report(&Outcome::Failed(e)),
        };
        engine.cancel = cancel.clone();
        let engine = Arc::new(engine);
        // Held-back lines and status updates.
        let ticking = sink.clone();
        let ticker = tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                ticking.tick();
            }
        });
        let stopping = sink.clone();
        let on_cancel = tokio::spawn(async move {
            cancel.requested().await;
            stopping.stopping();
        });
        let outcome = provision(&engine, None, created).await;
        ticker.abort();
        on_cancel.abort();
        sink.tick();
        if outcome == Outcome::Ok {
            sink.hand_back();
        }
        report(&outcome)
    })
}

/// The app's version (Cargo.toml; tauri.conf.json carries the same, checked by a test).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn info(v: &str) -> InstallInfo {
        InstallInfo {
            app_version: v.into(),
            stack_version: 1,
            settings_schema: 1,
            image_tags: BTreeMap::new(),
            installed_at: "2026-12-14T00:00:00Z".into(),
            previous: None,
        }
    }

    #[test]
    fn plan_follows_the_record_never_the_version() {
        assert_eq!(plan(&Record::Missing).unwrap(), Plan::Fresh);
        for v in ["0.0.1", "0.1.0", "9.9.9"] {
            assert_eq!(
                plan(&Record::Found(info(v))).unwrap(),
                Plan::Switch(info(v))
            );
        }
        let e = plan(&Record::Corrupt("trailing comma".into())).unwrap_err();
        assert!(e.detail.unwrap().contains("trailing comma"));
        assert_eq!(required_space(&Plan::Fresh), FIRST_INSTALL_BYTES);
        assert_eq!(required_space(&Plan::Switch(info("0.1.0"))), SWITCH_BYTES);
    }

    #[test]
    fn outcomes_map_to_distinct_exit_codes() {
        let e = || AppError::internal("x");
        let all = [
            (Outcome::Ok, EXIT_OK),
            (Outcome::DockerUnavailable(e()), EXIT_DOCKER_UNAVAILABLE),
            (
                Outcome::NotEnoughDisk { need: 1, free: 0 },
                EXIT_NOT_ENOUGH_DISK,
            ),
            (Outcome::Failed(e()), EXIT_FAILED),
            (Outcome::RolledBack("r".into()), EXIT_ROLLED_BACK),
            (Outcome::RollbackFailed("r".into()), EXIT_ROLLBACK_FAILED),
            (Outcome::Cancelled, EXIT_CANCELLED),
        ];
        let mut codes: Vec<i32> = all.iter().map(|(o, _)| o.exit_code()).collect();
        for (o, code) in &all {
            assert_eq!(o.exit_code(), *code, "{o:?}");
            assert_eq!(o.error().is_none(), *code == EXIT_OK);
        }
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), all.len());
        // installer.nsi tests these numbers.
        let nsi = include_str!("../windows/installer.nsi");
        for code in [
            EXIT_DOCKER_UNAVAILABLE,
            EXIT_NOT_ENOUGH_DISK,
            EXIT_FAILED,
            EXIT_ROLLED_BACK,
            EXIT_ROLLBACK_FAILED,
            EXIT_APP_RUNNING,
        ] {
            assert!(
                nsi.contains(&format!("$R0 == {code}")),
                "installer.nsi handles {code}"
            );
        }
    }

    // ------------------------------------------------------------ fakes

    struct FakeProbe {
        docker: AppResult<()>,
        free: u64,
        record: Record,
        calls: Vec<&'static str>,
    }

    impl Probe for FakeProbe {
        async fn docker(&mut self) -> AppResult<()> {
            self.calls.push("docker");
            self.docker.clone()
        }
        fn free_bytes(&self) -> AppResult<u64> {
            Ok(self.free)
        }
        fn record(&self) -> Record {
            self.record.clone()
        }
    }

    fn probe(docker: AppResult<()>, free: u64, record: Record) -> FakeProbe {
        FakeProbe {
            docker,
            free,
            record,
            calls: vec![],
        }
    }

    #[tokio::test]
    async fn preflight_failures_stop_before_anything() {
        let no_docker = Err(AppError::new(
            ErrorCode::RuntimeMissing,
            "Docker isn't installed.",
        ));
        let mut p = probe(no_docker, 100 * GB, Record::Missing);
        assert!(matches!(
            preflight(&mut p).await,
            Err(Outcome::DockerUnavailable(_))
        ));
        let mut p = probe(Ok(()), 5 * GB, Record::Missing);
        assert_eq!(
            preflight(&mut p).await,
            Err(Outcome::NotEnoughDisk {
                need: FIRST_INSTALL_BYTES,
                free: 5 * GB
            })
        );
        // A switch needs less than a first install.
        let mut p = probe(Ok(()), 15 * GB, Record::Found(info("0.1.0")));
        assert_eq!(preflight(&mut p).await, Ok(Plan::Switch(info("0.1.0"))));
        let mut p = probe(Ok(()), 100 * GB, Record::Corrupt("x".into()));
        assert!(matches!(preflight(&mut p).await, Err(Outcome::Failed(_))));
    }

    #[tokio::test]
    async fn the_installer_preflight_writes_nothing() {
        // `--preflight` reads the record and free space of a data folder that doesn't
        // exist yet; it must not create it.
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(dir.path().join("BibooDesktop"));
        let p = SystemProbe { paths: &paths };
        assert_eq!(p.record(), Record::Missing);
        assert!(p.free_bytes().unwrap() > 0);
        assert!(!dir.path().join("BibooDesktop").exists());
    }

    #[derive(Default)]
    struct Fake {
        log: Vec<String>,
        fail: Vec<&'static str>,
        /// The user clicks Cancel while this step runs (a build that is being cancelled
        /// ends with an error, like the real one).
        cancel_during: Option<&'static str>,
        cancel: Cancel,
    }

    impl Fake {
        fn failing(steps: &[&'static str]) -> Fake {
            Fake {
                fail: steps.to_vec(),
                ..Default::default()
            }
        }
        fn cancelled_during(step: &'static str) -> Fake {
            Fake {
                cancel_during: Some(step),
                ..Default::default()
            }
        }
        /// Each entry of `fail` fails one call of that step.
        fn step(&mut self, s: &'static str) -> AppResult<()> {
            self.log.push(s.into());
            if self.cancel_during == Some(s) {
                self.cancel.request();
                if self.cancel.is_requested() && matches!(s, "prepare" | "start" | "health") {
                    return Err(AppError::new(ErrorCode::Cancelled, "Setup was cancelled."));
                }
            }
            if let Some(i) = self.fail.iter().position(|f| *f == s) {
                self.fail.remove(i);
                return Err(AppError::internal(format!("{s} failed")));
            }
            Ok(())
        }
    }

    impl ProvisionOps for Fake {
        async fn snapshot(&mut self, _: &Plan) -> AppResult<()> {
            self.step("snapshot")
        }
        async fn prepare(&mut self, _: &Plan) -> AppResult<()> {
            self.step("prepare")
        }
        async fn start(&mut self, _: &Plan) -> AppResult<()> {
            self.step("start")
        }
        async fn health(&mut self) -> Result<(), String> {
            self.step("health")
                .map_err(|e| e.detail.unwrap_or_default())
        }
        async fn commit(&mut self, _: &Plan) -> AppResult<()> {
            self.step("commit")
        }
        async fn restore_files(&mut self) -> AppResult<()> {
            self.step("restore_files")
        }
        async fn roll_back(&mut self) -> AppResult<()> {
            self.step("roll_back")
        }
        async fn take_down(&mut self) {
            let _ = self.step("take_down");
        }
        fn cancelled(&self) -> bool {
            self.cancel.is_requested()
        }
        async fn clean_up(&mut self) {
            let _ = self.step("clean_up");
        }
        fn lock_cancel(&mut self) -> bool {
            let _ = self.step("lock_cancel");
            self.cancel.lock()
        }
    }

    #[tokio::test]
    async fn cancelling_a_first_install_removes_what_it_created() {
        // While the images are built or downloaded, while it starts, during its check.
        for (during, log) in [
            ("prepare", &["prepare", "clean_up"][..]),
            ("start", &["prepare", "start", "clean_up"]),
            ("health", &["prepare", "start", "health", "clean_up"]),
        ] {
            let mut f = Fake::cancelled_during(during);
            let out = run(&mut f, &Plan::Fresh).await;
            assert_eq!(out, Outcome::Cancelled, "{during}");
            assert_eq!(out.exit_code(), EXIT_CANCELLED);
            assert_eq!(f.log, log, "{during}");
        }
        // Clicked before anything started.
        let mut f = Fake::default();
        f.cancel.request();
        assert_eq!(run(&mut f, &Plan::Fresh).await, Outcome::Cancelled);
        assert_eq!(f.log, ["clean_up"]);
        // Too late: it is being recorded, so it is finished and the installer goes on.
        let mut f = Fake::cancelled_during("commit");
        assert_eq!(run(&mut f, &Plan::Fresh).await, Outcome::Ok);
        assert_eq!(
            f.log,
            ["prepare", "start", "health", "lock_cancel", "commit"]
        );
    }

    #[tokio::test]
    async fn cancelling_an_update_leaves_the_running_setup_alone() {
        // Before the switch: the backed-up files go back, nothing is started or stopped.
        let mut f = Fake::cancelled_during("prepare");
        assert_eq!(run(&mut f, &switch()).await, Outcome::Cancelled);
        assert_eq!(f.log, ["snapshot", "prepare", "restore_files"]);
        let mut f = Fake::cancelled_during("snapshot");
        assert_eq!(run(&mut f, &switch()).await, Outcome::Cancelled);
        assert_eq!(
            f.log,
            ["snapshot", "prepare", "lock_cancel", "restore_files"]
        );
        // During the switch a click is ignored: the switch is never left halfway.
        for during in ["start", "health", "commit"] {
            let mut f = Fake::cancelled_during(during);
            assert_eq!(run(&mut f, &switch()).await, Outcome::Ok, "{during}");
            assert_eq!(
                f.log,
                [
                    "snapshot",
                    "prepare",
                    "lock_cancel",
                    "start",
                    "health",
                    "commit"
                ]
            );
        }
        // If the files can't be put back, that is said, not "nothing was changed".
        let mut f = Fake::cancelled_during("prepare");
        f.fail = vec!["restore_files"];
        assert!(matches!(
            run(&mut f, &switch()).await,
            Outcome::RollbackFailed(_)
        ));
    }

    #[test]
    fn a_cancel_is_not_a_failure_for_the_installer() {
        let out = Outcome::Cancelled;
        assert!(out.nothing_changed());
        assert_eq!(
            out.error().unwrap().message,
            "Setup was cancelled. Nothing was changed."
        );
        let nsi = include_str!("../windows/installer.nsi");
        // Both steps that can be cancelled end the installer through BibooCancelled,
        // which saves no report and starts a Biboo that was stopped again.
        assert_eq!(
            nsi.matches(&format!("$R0 == {EXIT_CANCELLED}")).count(),
            2,
            "preflight and provision"
        );
        let cancelled = macro_body(nsi, "BibooCancelled");
        assert!(!cancelled.contains("BibooSaveReport"));
        assert!(!cancelled.contains("--save-report"));
        assert!(cancelled.contains("$(bibooCancelled)"));
        assert!(cancelled.contains("RunAsUser"));
        assert!(cancelled.contains(&format!("SetErrorLevel {EXIT_CANCELLED}")));
        let strings = include_str!("../windows/English.nsh");
        assert!(strings.contains(
            "LangString bibooCancelled ${LANG_ENGLISH} \"Setup was cancelled. Nothing was changed.\""
        ));
        assert!(strings.contains(&format!(
            "LangString bibooCancelling ${{LANG_ENGLISH}} \"{STOPPING}\""
        )));
    }

    #[test]
    fn the_installer_hands_over_its_bar_and_cancel_only_when_interactive() {
        let nsi = include_str!("../windows/installer.nsi");
        let lines = install_section(nsi);
        let provision = lines
            .iter()
            .find(|l| l.contains("--provision"))
            .expect("--provision");
        // The handles and the event are in a variable that is empty for silent and
        // passive installs.
        assert!(provision.contains("$BibooUiArgs"), "{provision}");
        let ui = macro_body(nsi, "BibooFindUi");
        for needle in [
            "${IfNot} ${Silent}",
            "${AndIf} $PassiveMode <> 1",
            "GetDlgItem $BibooBar $BibooPage 1004",
            "GetDlgItem $BibooStatus $BibooPage 1006",
            "GetDlgItem $BibooCancelButton $HWNDPARENT 2",
            "--ui-progress $BibooBar --ui-status $BibooStatus --ui-cancel $BibooCancelButton",
            "--cancel-event",
        ] {
            assert!(ui.contains(needle), "BibooFindUi: {needle}");
        }
        // Cancel is on only around the two steps that can be stopped, and off again
        // before any file of the installation is written.
        let at = |needle: &str| {
            lines
                .iter()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("Section Install has no line with {needle}"))
        };
        let last_off = lines
            .iter()
            .rposition(|l| l.contains("!insertmacro BibooAllowCancel 0"))
            .expect("Cancel goes off");
        assert!(at("--provision") < last_off && last_off < at("SetOutPath $INSTDIR"));
        assert!(at("!insertmacro BibooAllowCancel 1") < at("--preflight"));
        // The click: one question, then the event; never closes the installer itself.
        let click = nsi
            .split("Function BibooOnCancel")
            .nth(1)
            .and_then(|f| f.split("FunctionEnd").next())
            .expect("BibooOnCancel");
        assert!(nsi.contains("!define MUI_CUSTOMFUNCTION_ABORT BibooOnCancel"));
        assert_eq!(click.matches("MessageBox MB_YESNO").count(), 1);
        assert!(click.contains("$(bibooCancelAsk)"));
        assert!(click.contains("--cancel-provision $BibooCancelArg"));
        // It runs beside the install thread: no plugin call and no stack use in it.
        for forbidden in ["::", "Push ", "Pop ", "$R0", "$0"] {
            assert!(!click.contains(forbidden), "BibooOnCancel uses {forbidden}");
        }
    }

    fn switch() -> Plan {
        Plan::Switch(info("0.1.0"))
    }

    #[tokio::test]
    async fn first_install_and_switch_succeed() {
        let mut f = Fake::default();
        assert_eq!(run(&mut f, &Plan::Fresh).await, Outcome::Ok);
        // Cancel goes off before a first install is recorded, and before an update's
        // switch begins.
        assert_eq!(
            f.log,
            ["prepare", "start", "health", "lock_cancel", "commit"]
        );
        let mut f = Fake::default();
        assert_eq!(run(&mut f, &switch()).await, Outcome::Ok);
        assert_eq!(
            f.log,
            [
                "snapshot",
                "prepare",
                "lock_cancel",
                "start",
                "health",
                "commit"
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_build_changes_nothing_that_runs() {
        let mut f = Fake::failing(&["prepare"]);
        assert!(matches!(run(&mut f, &switch()).await, Outcome::Failed(_)));
        assert_eq!(f.log, ["snapshot", "prepare", "restore_files"]);
        let mut f = Fake::failing(&["snapshot"]);
        assert!(matches!(run(&mut f, &switch()).await, Outcome::Failed(_)));
        assert_eq!(f.log, ["snapshot"]);
    }

    #[tokio::test]
    async fn a_failed_switch_rolls_back() {
        for failing in ["start", "health", "commit"] {
            let mut f = Fake::failing(&[failing]);
            let out = run(&mut f, &switch()).await;
            assert!(
                matches!(&out, Outcome::RolledBack(r) if r.contains(failing)),
                "{out:?}"
            );
            // The restored stack is health-checked before it counts as rolled back.
            assert_eq!(
                f.log[f.log.len() - 2..],
                ["roll_back", "health"],
                "{failing}"
            );
            assert!(!f.log.contains(&"take_down".to_string()));
        }
        let mut f = Fake::failing(&["health", "roll_back"]);
        assert!(matches!(
            run(&mut f, &switch()).await,
            Outcome::RollbackFailed(_)
        ));
        // Restored, but the previous setup doesn't work either: nothing works.
        let mut f = Fake::failing(&["health", "health"]);
        assert!(matches!(
            run(&mut f, &switch()).await,
            Outcome::RollbackFailed(_)
        ));
    }

    #[test]
    fn a_rolled_back_repair_leaves_biboo_usable() {
        let mut s = SetupState::initial();
        s.step_mut(SetupStepId::StartingReader).state = StepState::Running;
        let out = Outcome::RolledBack("health check: test page came back as 1x1".into());
        settle(&mut s, Some(&SetupState::ready()), &out);
        assert_eq!(s.phase, SetupPhase::Ready);
        assert_eq!(s.error, None);
        let logs = Path::new("C:\\Users\\u\\AppData\\Local\\BibooDesktop\\logs");
        let p = repair_problem(&out, logs, "2026-12-14T00:00:00Z".into()).unwrap();
        assert_eq!(p.id, "repair");
        assert_eq!(
            p.message,
            "Repair didn't work, so your previous setup is still running"
        );
        assert!(
            p.detail.contains("test page came back as 1x1"),
            "{}",
            p.detail
        );
        assert!(p.detail.contains("BibooDesktop\\logs"), "{}", p.detail);
    }

    /// The outcomes of a run that stopped before changing anything.
    fn unchanged_outcomes() -> Vec<Outcome> {
        vec![
            Outcome::DockerUnavailable(AppError::new(
                ErrorCode::RuntimeStopped,
                "Docker isn't running.",
            )),
            Outcome::NotEnoughDisk {
                need: 12 * GB,
                free: 3 * GB,
            },
            Outcome::Failed(
                AppError::internal("build failed").with_detail("translator: exit code 1"),
            ),
        ]
    }

    /// A Repair in progress, as the window sees it while the steps run.
    fn running() -> SetupState {
        let mut s = SetupState::initial();
        s.step_mut(SetupStepId::PreparingTranslator).state = StepState::Running;
        s
    }

    #[test]
    fn a_repair_that_changed_nothing_leaves_ready_as_ready() {
        let before = SetupState::ready();
        let logs = Path::new("C:\\Users\\u\\AppData\\Local\\BibooDesktop\\logs");
        for out in unchanged_outcomes() {
            let mut s = running();
            settle(&mut s, Some(&before), &out);
            assert_eq!(s, before, "{out:?}");
            let p = repair_problem(&out, logs, "2026-12-14T00:00:00Z".into()).unwrap();
            assert_eq!(p.id, "repair");
            assert_eq!(p.message, "Repair couldn't run. Nothing was changed.");
            let reason = out.error().unwrap();
            assert!(
                p.detail.contains(reason.message.trim_end_matches('.')),
                "{}",
                p.detail
            );
            assert!(p.detail.contains("BibooDesktop\\logs"), "{}", p.detail);
        }
        let build = repair_problem(&unchanged_outcomes()[2], logs, String::new()).unwrap();
        assert!(
            build.detail.contains("translator: exit code 1"),
            "{}",
            build.detail
        );
    }

    #[test]
    fn a_repair_that_changed_nothing_leaves_failed_as_failed() {
        let mut broken = SetupState::ready();
        broken.phase = SetupPhase::Failed;
        broken.error = Some(AppError::internal("The reader didn't start."));
        for before in [SetupState::not_set_up(), broken] {
            for out in unchanged_outcomes() {
                let mut s = running();
                settle(&mut s, Some(&before), &out);
                assert_eq!(s, before, "{out:?}");
                assert_eq!(s.phase, SetupPhase::Failed);
                assert!(repair_problem(&out, Path::new("logs"), String::new()).is_some());
            }
        }
    }

    #[test]
    fn a_failed_rollback_or_the_installers_run_is_failed() {
        // Rollback failed: nothing works, whatever the state was before.
        let out = Outcome::RollbackFailed("r".into());
        let mut s = running();
        settle(&mut s, Some(&SetupState::ready()), &out);
        assert_eq!(s.phase, SetupPhase::Failed);
        assert!(s.error.is_some());
        assert_eq!(
            s.step_mut(SetupStepId::PreparingTranslator).state,
            StepState::Failed
        );
        assert_eq!(repair_problem(&out, Path::new("logs"), String::new()), None);
        // The installer's run has no earlier state: its log shows the failed step.
        for out in unchanged_outcomes() {
            let mut s = running();
            settle(&mut s, None, &out);
            assert_eq!(s.phase, SetupPhase::Failed, "{out:?}");
            assert_eq!(s.error, out.error());
            assert!(progress_line(&s).unwrap().ends_with(" - failed"));
        }
        let mut s = SetupState::initial();
        settle(&mut s, None, &Outcome::Ok);
        assert_eq!(s.phase, SetupPhase::Ready);
    }

    #[tokio::test]
    async fn a_failed_first_install_leaves_no_containers() {
        let mut f = Fake::failing(&["health"]);
        let out = run(&mut f, &Plan::Fresh).await;
        assert_eq!(out.exit_code(), EXIT_FAILED);
        assert_eq!(f.log, ["prepare", "start", "health", "take_down"]);
        let mut f = Fake::failing(&["prepare"]);
        assert_eq!(run(&mut f, &Plan::Fresh).await.exit_code(), EXIT_FAILED);
        assert_eq!(f.log, ["prepare"], "nothing started, nothing to remove");
    }

    #[test]
    fn progress_lines_for_the_installer_log() {
        let mut s = SetupState::initial();
        assert_eq!(progress_line(&s), None);
        s.step_mut(SetupStepId::CheckingPc).state = StepState::Running;
        s.step_mut(SetupStepId::CheckingPc).detail = Some("Checking Docker".into());
        assert_eq!(progress_line(&s).unwrap(), "Checking Docker");
        s.step_mut(SetupStepId::CheckingPc).state = StepState::Done;
        // One label per line: the watcher's build is not "Preparing the translator: ...".
        let t = s.step_mut(SetupStepId::PreparingTranslator);
        t.state = StepState::Running;
        t.detail = Some("Preparing the watcher".into());
        t.progress = Some(Progress {
            done: 1_000,
            total: 4_000,
            unit: ProgressUnit::Steps,
        });
        assert_eq!(progress_line(&s).unwrap(), "Preparing the watcher (25%)");
        // A line with numbers of its own gets no percentage on top.
        let t = s.step_mut(SetupStepId::PreparingTranslator);
        t.detail = Some("Installing system packages: 142 of 331".into());
        assert_eq!(
            progress_line(&s).unwrap(),
            "Installing system packages: 142 of 331"
        );
        // Without a detail, the step's label.
        s.step_mut(SetupStepId::PreparingTranslator).detail = None;
        assert_eq!(progress_line(&s).unwrap(), "Preparing the translator (25%)");
    }

    /// The lines of `Section Install`, without comments.
    fn install_section(nsi: &str) -> Vec<&str> {
        nsi.lines()
            .map(str::trim)
            .skip_while(|l| *l != "Section Install")
            .take_while(|l| *l != "SectionEnd")
            .filter(|l| !l.is_empty() && !l.starts_with(';'))
            .collect()
    }

    #[test]
    fn the_installer_provisions_before_it_installs_anything() {
        let nsi = include_str!("../windows/installer.nsi");
        let lines = install_section(nsi);
        let at = |needle: &str| {
            lines
                .iter()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("Section Install has no line with {needle}"))
        };
        let (preflight, quit, provision) = (
            at("--preflight"),
            at("--quit-for-update"),
            at("--provision"),
        );
        assert!(preflight < quit && quit < provision);
        // Before provisioning succeeded, only the installer's temp folder is written.
        for l in &lines[..provision] {
            assert!(
                !l.contains("$INSTDIR"),
                "touches the installation early: {l}"
            );
            for write in [
                "WriteReg",
                "WriteUninstaller",
                "CreateShortCut",
                "Call Create",
                "Delete ",
                "RMDir",
                "CopyFiles",
                "Rename ",
                "NSIS_HOOK",
                "APP_ASSOCIATE",
            ] {
                assert!(!l.contains(write), "writes before provisioning: {l}");
            }
            if l.starts_with("SetOutPath") || l.starts_with("CreateDirectory") {
                assert!(l.contains("$PLUGINSDIR"), "{l}");
            }
        }
        // Every exit code of the provisioning stops the install.
        let checks = &lines[provision..at("SetOutPath $INSTDIR")];
        assert!(checks.iter().any(|l| l.contains("$R0 != 0")));
        // And the installation itself comes after.
        for needle in [
            "SetOutPath $INSTDIR",
            "File \"${MAINBINARYSRCPATH}\"",
            "WriteUninstaller",
            "WriteRegStr SHCTX \"${UNINSTKEY}\" \"DisplayVersion\"",
            "Call CreateOrUpdateStartMenuShortcut",
        ] {
            assert!(at(needle) > provision, "{needle} before --provision");
        }
        // Nothing compares versions any more.
        assert!(!nsi.contains("nsis_tauri_utils::SemverCompare"));
        // No hook runs install work after the files are copied.
        let hooks = include_str!("../windows/hooks.nsh");
        assert!(!hooks.contains("NSIS_HOOK_POSTINSTALL"));
        assert!(!hooks.contains("NSIS_HOOK_PREINSTALL"));
        assert!(!hooks.contains("--switch-stack"));
        // Uninstall: when the stack can't be taken down, nothing is removed.
        let pre_uninstall: String = hooks
            .split("!macro NSIS_HOOK_PREUNINSTALL")
            .nth(1)
            .and_then(|m| m.split("!macroend").next())
            .expect("PREUNINSTALL hook")
            .into();
        let stop = pre_uninstall.find("--stop-stack").expect("--stop-stack");
        let abort = pre_uninstall.find("Abort").expect("Abort");
        assert!(stop < abort && pre_uninstall.contains("${If} $R2 <> 0"));
    }

    /// The text of `!macro <name>` up to its `!macroend`.
    fn macro_body<'a>(script: &'a str, name: &str) -> &'a str {
        script
            .split(&format!("!macro {name}"))
            .nth(1)
            .and_then(|m| m.split("!macroend").next())
            .unwrap_or_else(|| panic!("no macro {name}"))
    }

    #[test]
    fn every_installer_failure_saves_an_error_report() {
        let nsi = include_str!("../windows/installer.nsi");
        let save = macro_body(nsi, "BibooSaveReport ");
        let run = save.find("--save-report").expect("runs --save-report");
        let desktop = save
            .find("$(bibooReportDesktop)")
            .expect("names the report");
        let logs = save
            .find("$(bibooLogs)")
            .expect("log folder when saving failed");
        assert!(
            run < desktop && desktop < logs,
            "the log folder only in the failure branch"
        );
        let stop = macro_body(nsi, "BibooStop ");
        let saved = stop
            .find("!insertmacro BibooSaveReport")
            .expect("BibooStop saves a report");
        for later in ["MessageBox", "WriteErrorToConsole", "Abort"] {
            assert!(saved < stop.find(later).unwrap(), "report before {later}");
        }
        // Every failure branch of the steps before installing stops through BibooStop.
        let lines = install_section(nsi);
        let first = lines
            .iter()
            .position(|l| l.contains("--preflight"))
            .unwrap();
        let installed = lines
            .iter()
            .position(|l| *l == "SetOutPath $INSTDIR")
            .unwrap();
        let steps = &lines[first..installed];
        let mut branches = 0;
        for (i, l) in steps.iter().enumerate() {
            assert!(
                !l.starts_with("Abort") && !l.starts_with("Quit"),
                "stops without a report: {l}"
            );
            if l.starts_with("${If} $R0") || l.starts_with("${ElseIf} $R0") || *l == "${Else}" {
                let next = steps[i + 1];
                if next.starts_with("StrCpy $BibooWasRunning") {
                    continue; // --quit-for-update succeeded
                }
                if next == "!insertmacro BibooCancelled" {
                    continue; // the user's own Cancel is not a failure
                }
                assert!(next.starts_with("!insertmacro BibooStop "), "{l} -> {next}");
                branches += 1;
            }
        }
        assert!(branches >= 10, "{branches} failure branches");
        // The uninstaller saves one before it stops too.
        let hooks = include_str!("../windows/hooks.nsh");
        let pre = macro_body(hooks, "NSIS_HOOK_PREUNINSTALL");
        let report = pre
            .find("!insertmacro BibooSaveReport")
            .expect("uninstall report");
        assert!(pre.find("${If} $R2 <> 0").unwrap() < report);
        assert!(report < pre.find("MessageBox").unwrap() && report < pre.find("Abort").unwrap());
    }

    #[test]
    fn the_version_matches_tauri_conf() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["version"], VERSION);
    }
}
