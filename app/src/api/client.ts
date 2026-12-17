// Tauri implementation of BibooApi: one function per backend command.
import { invoke } from "@tauri-apps/api/core";
import { listen as tauriListen } from "@tauri-apps/api/event";
import type {
  DetectedReader,
  ExternalReader,
  AppError,
  BibooApi,
  ChapterInfo,
  ErrorCode,
  EventMap,
  EventName,
  FolderPurpose,
  ImportCandidate,
  ImportProgress,
  ListSeriesArgs,
  MatchingArgs,
  Overview,
  SeriesPage,
  Settings,
  SettingsPatch,
  SetupState,
  Unlisten,
} from "./types";

const CODES: ReadonlySet<ErrorCode> = new Set<ErrorCode>([
  "runtimeMissing",
  "runtimeStopped",
  "runtimeUnusable",
  "notSetUp",
  "portInUse",
  "invalidSetting",
  "notFound",
  "busy",
  "diskFull",
  "io",
  "internal",
]);

export function isAppError(value: unknown): value is AppError {
  if (typeof value !== "object" || value === null) return false;
  const v = value as Record<string, unknown>;
  return (
    typeof v.code === "string" &&
    CODES.has(v.code as ErrorCode) &&
    typeof v.message === "string" &&
    (v.field === undefined || typeof v.field === "string")
  );
}

/** Turns anything a command can reject with into an AppError. */
export function toAppError(err: unknown): AppError {
  if (isAppError(err)) return err;
  const detail =
    typeof err === "string"
      ? err
      : err instanceof Error
        ? err.message
        : (() => {
            try {
              return JSON.stringify(err);
            } catch {
              return String(err);
            }
          })();
  return { code: "internal", message: "Something went wrong. Please try again.", detail };
}

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (err) {
    throw toAppError(err);
  }
}

export const tauriApi: BibooApi = {
  getOverview: () => call<Overview>("get_overview"),
  listSeries: (args: ListSeriesArgs) =>
    call<SeriesPage>("list_series", {
      search: args.search,
      filter: args.filter,
      sort: args.sort,
      offset: args.offset,
      limit: args.limit,
    }),
  setSeriesEnabled: (ids, enabled) => call<void>("set_series_enabled", { ids, enabled }),
  setSeriesEnabledMatching: (args: MatchingArgs) =>
    call<{ changed: number }>("set_series_enabled_matching", {
      search: args.search,
      filter: args.filter,
      enabled: args.enabled,
    }),
  retryProblem: (id) => call<void>("retry_problem", { id }),
  listChapters: (seriesId) => call<ChapterInfo[]>("list_chapters", { seriesId }),
  retranslate: (seriesId, chapterIds) => call<void>("retranslate", { seriesId, chapterIds }),
  skipCurrent: () => call<void>("skip_current"),
  pauseTranslation: () => call<void>("pause_translation"),
  resumeTranslation: () => call<void>("resume_translation"),
  getSettings: () => call<Settings>("get_settings"),
  updateSettings: (patch: SettingsPatch) => call<Settings>("update_settings", { patch }),
  openReader: () => call<void>("open_reader"),
  openSeriesInReader: (seriesId) => call<void>("open_series_in_reader", { seriesId }),
  openLogFolder: () => call<void>("open_log_folder"),
  startRuntime: () => call<void>("start_runtime"),
  getSetupState: () => call<SetupState>("get_setup_state"),
  scanImportCandidates: (includeHandled) => call<ImportCandidate[]>("scan_import_candidates", { includeHandled }),
  addImportFolder: (path) => call<ImportCandidate>("add_import_folder", { path }),
  startImport: (candidateId) => call<void>("start_import", { candidateId }),
  declineImport: (candidateId) => call<void>("decline_import", { candidateId }),
  getImportProgress: () => call<ImportProgress>("get_import_progress"),
  getLibraryMoveProgress: () => call<ImportProgress>("get_library_move_progress"),
  repairSetup: () => call<void>("repair_setup"),
  detectExternalReader: (reader: ExternalReader) => call<DetectedReader>("detect_external_reader", { reader }),
  // Reporting an error must never cause another one, so a failure here is dropped.
  logWindowError: (report) =>
    invoke<void>("log_window_error", { message: report.message, stack: report.stack, source: report.source }).then(
      () => undefined,
      () => undefined,
    ),
  saveErrorReport: () => call<{ path: string }>("save_error_report"),
  chooseFolder: (purpose: FolderPurpose) => call<string | null>("choose_folder", { purpose }),

  async listen<E extends EventName>(event: E, handler: (payload: EventMap[E]) => void): Promise<Unlisten> {
    return tauriListen<EventMap[E]>(event, (e) => handler(e.payload));
  },
};

// Typed listen helpers, one per event.
export const onOverviewChanged = (h: (o: Overview) => void) => tauriApi.listen("overview-changed", h);
export const onSetupProgress = (h: (s: SetupState) => void) => tauriApi.listen("setup-progress", h);
export const onImportProgress = (h: (p: ImportProgress) => void) => tauriApi.listen("import-progress", h);
export const onLibraryMoveProgress = (h: (p: ImportProgress) => void) => tauriApi.listen("library-move-progress", h);
export const onSeriesChanged = (h: (p: EventMap["series-changed"]) => void) => tauriApi.listen("series-changed", h);
export const onNavigate = (h: (p: EventMap["navigate"]) => void) => tauriApi.listen("navigate", h);
