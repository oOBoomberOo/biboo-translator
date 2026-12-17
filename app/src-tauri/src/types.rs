//! Wire types shared with the window. `app/src/api/types.ts` mirrors them exactly.

use serde::{Deserialize, Serialize};

use crate::error::AppError;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SetupPhase {
    CheckingPc,
    CheckingGpu,
    PreparingTranslator,
    StartingReader,
    Ready,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub enum SetupStepId {
    CheckingPc,
    CheckingGpu,
    PreparingTranslator,
    StartingReader,
}

impl SetupStepId {
    pub const ALL: [SetupStepId; 4] = [
        SetupStepId::CheckingPc,
        SetupStepId::CheckingGpu,
        SetupStepId::PreparingTranslator,
        SetupStepId::StartingReader,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SetupStepId::CheckingPc => "Checking your PC",
            SetupStepId::CheckingGpu => "Checking your graphics card",
            SetupStepId::PreparingTranslator => "Preparing the translator",
            SetupStepId::StartingReader => "Starting the reader",
        }
    }

    pub fn phase(self) -> SetupPhase {
        match self {
            SetupStepId::CheckingPc => SetupPhase::CheckingPc,
            SetupStepId::CheckingGpu => SetupPhase::CheckingGpu,
            SetupStepId::PreparingTranslator => SetupPhase::PreparingTranslator,
            SetupStepId::StartingReader => SetupPhase::StartingReader,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum StepState {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ProgressUnit {
    Bytes,
    Steps,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub done: u64,
    pub total: u64,
    pub unit: ProgressUnit,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SetupStep {
    pub id: SetupStepId,
    pub label: String,
    pub state: StepState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<Progress>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SetupState {
    pub phase: SetupPhase,
    pub steps: Vec<SetupStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<AppError>,
}

impl SetupState {
    /// The start of a provisioning run (Repair): every step pending.
    pub fn initial() -> Self {
        Self {
            phase: SetupPhase::CheckingPc,
            steps: SetupStepId::ALL
                .iter()
                .map(|id| SetupStep {
                    id: *id,
                    label: id.label().to_string(),
                    state: StepState::Pending,
                    detail: None,
                    progress: None,
                })
                .collect(),
            error: None,
        }
    }

    pub fn ready() -> Self {
        let mut s = Self::initial();
        s.phase = SetupPhase::Ready;
        for step in &mut s.steps {
            step.state = StepState::Done;
        }
        s
    }

    pub fn step_mut(&mut self, id: SetupStepId) -> &mut SetupStep {
        let idx = self
            .steps
            .iter()
            .position(|s| s.id == id)
            .expect("every step id is present");
        &mut self.steps[idx]
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeKind {
    DockerDesktop,
    DockerEngine,
    DockerInWsl,
    None,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeState {
    Running,
    Starting,
    Stopped,
    Missing,
    Unusable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub name: String,
    pub result: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub kind: RuntimeKind,
    pub state: RuntimeState,
    pub checks: Vec<Check>,
    pub log_path: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum GpuMode {
    Gpu,
    Cpu,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GpuStatus {
    pub mode: GpuMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_cpu: Option<String>,
}

impl GpuStatus {
    pub fn cpu() -> Self {
        Self {
            mode: GpuMode::Cpu,
            name: None,
            driver_version: None,
            reason_cpu: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum NowState {
    Idle,
    Translating,
    Paused,
    PausedRuntime,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CurrentWork {
    pub series_id: i64,
    pub series: String,
    pub chapter: String,
    pub page: u32,
    pub pages: u32,
    pub started_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NowStatus {
    pub state: NowState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<CurrentWork>,
    /// The cause is a setting (e.g. the user's Suwayomi folder): the window offers Open
    /// Settings and Check again instead of Repair setup.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fix_in_settings: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QueueNext {
    pub series_id: i64,
    pub series: String,
    pub chapter: String,
    pub more_in_series: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QueueSummary {
    pub chapters: u32,
    pub series: u32,
    pub next: Vec<QueueNext>,
}

/// `save_error_report`'s result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavedReport {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    pub id: String,
    pub series_id: i64,
    pub series: String,
    pub chapter: String,
    pub message: String,
    pub detail: String,
    pub attempts: u32,
    pub last_attempt_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    /// The fix is a setting: the window offers Open Settings next to Try again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fix_in_settings: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RecentGroup {
    pub series_id: i64,
    pub series: String,
    pub chapters: String,
    pub chapter_ids: Vec<String>,
    pub finished_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    pub setup: SetupState,
    pub runtime: RuntimeStatus,
    pub gpu: GpuStatus,
    pub now: NowStatus,
    pub up_next: QueueSummary,
    pub problems: Vec<Problem>,
    pub recent: Vec<RecentGroup>,
    pub reader_url: String,
    pub app_version: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub enum SeriesFilter {
    All,
    Translating,
    Waiting,
    Off,
    Problems,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SeriesSort {
    RecentlyUpdated,
    Name,
    MostWaiting,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SeriesStatus {
    None,
    Translating {
        chapter: String,
    },
    Waiting {
        chapters: u32,
    },
    Paused {
        chapter: String,
    },
    #[serde(rename_all = "camelCase")]
    Problem {
        failed_chapters: u32,
        problem_id: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SeriesRow {
    pub id: i64,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_url: Option<String>,
    pub chapters_downloaded: u32,
    pub chapters_translated: u32,
    pub enabled: bool,
    pub status: SeriesStatus,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SeriesCounts {
    pub all: u32,
    pub translating: u32,
    pub waiting: u32,
    pub off: u32,
    pub problems: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SeriesPage {
    pub total: u32,
    pub counts: SeriesCounts,
    pub items: Vec<SeriesRow>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ImportSource {
    ComposeLabels,
    FolderScan,
    Manual,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ImportStatus {
    New,
    Declined,
    Imported,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportCandidate {
    pub id: String,
    pub path: String,
    pub source: ImportSource,
    pub series: u32,
    pub translated_pages: u64,
    pub bytes: u64,
    pub free_bytes: u64,
    pub running: bool,
    pub status: ImportStatus,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ImportState {
    Idle,
    Copying,
    Verifying,
    Repairing,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlankChapter {
    pub series: String,
    pub chapter: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ImportProgress {
    pub state: ImportState,
    pub copied_bytes: u64,
    pub total_bytes: u64,
    pub blank_chapters_found: Vec<BlankChapter>,
    /// The old compose project was taken down (`docker compose down`).
    pub old_setup_stopped: bool,
    /// A Docker-found setup whose `down` failed: it still runs.
    pub old_setup_stop_failed: bool,
    /// The old setup's folder, set with `old_setup_stopped` (its files are kept there).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_setup_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<AppError>,
}

impl ImportProgress {
    pub fn idle() -> Self {
        Self {
            state: ImportState::Idle,
            copied_bytes: 0,
            total_bytes: 0,
            blank_chapters_found: Vec::new(),
            old_setup_stopped: false,
            old_setup_stop_failed: false,
            old_setup_path: None,
            error: None,
        }
    }
}

/// A downloaded chapter for the "Translate again" range dialog (`list_chapters`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChapterInfo {
    /// The watcher's chapter id.
    pub id: String,
    pub name: String,
    pub number: f64,
    pub translated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Navigate {
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<SeriesFilter>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SeriesChanged {
    pub ids: Vec<i64>,
}

/// URL the WebView loads for a series cover. Tauri 2.13.1 serves custom schemes on
/// Windows as `http://<scheme>.localhost/` (see `tauri::protocol::origin`).
pub fn cover_url(series_id: i64) -> String {
    if cfg!(windows) {
        format!("http://{}.localhost/{series_id}", crate::cover::SCHEME)
    } else {
        format!("{}://localhost/{series_id}", crate::cover::SCHEME)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_status_wire_shape() {
        let v = serde_json::to_value(SeriesStatus::Problem {
            failed_chapters: 2,
            problem_id: "abc".into(),
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"kind":"problem","failedChapters":2,"problemId":"abc"})
        );
        let v = serde_json::to_value(SeriesStatus::None).unwrap();
        assert_eq!(v, serde_json::json!({"kind":"none"}));
    }

    #[test]
    fn progress_unit_on_wire() {
        let p = Progress {
            done: 1,
            total: 4,
            unit: ProgressUnit::Steps,
        };
        assert_eq!(
            serde_json::to_value(p).unwrap(),
            serde_json::json!({"done":1,"total":4,"unit":"steps"})
        );
    }

    #[cfg(windows)]
    #[test]
    fn cover_url_uses_windows_custom_scheme_origin() {
        assert_eq!(cover_url(42), "http://biboo-cover.localhost/42");
    }
}
