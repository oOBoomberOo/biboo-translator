// TypeScript mirror of the backend's wire types (app/src-tauri/src/types.rs). Keep both in step.

export type ErrorCode =
  | "runtimeMissing" // no docker found
  | "runtimeStopped" // installed but not running and could not be started
  | "runtimeUnusable" // found but unusable (e.g. WSL disabled, no compose v2)
  | "notSetUp" // the installer has not set Biboo up on this PC
  | "portInUse"
  | "invalidSetting"
  | "notFound"
  | "busy" // another long operation is running
  | "diskFull"
  | "io"
  | "internal"
  | "readerUnreachable" // the user's own Suwayomi doesn't answer at its address
  | "readerLogin"; // the user's own Suwayomi wants a login Biboo doesn't have, or refused it

export interface AppError {
  code: ErrorCode;
  message: string;
  detail?: string;
  /** Dotted settings path the error belongs to, e.g. "advanced.readerPort" (invalidSetting / portInUse). */
  field?: string;
}

export type SetupPhase = "checkingPc" | "checkingGpu" | "preparingTranslator" | "startingReader" | "ready" | "failed";

export interface SetupStep {
  id: "checkingPc" | "checkingGpu" | "preparingTranslator" | "startingReader";
  label: string;
  state: "pending" | "running" | "done" | "failed";
  detail?: string;
  progress?: { done: number; total: number; unit: "bytes" | "steps" };
}

export interface SetupState {
  phase: SetupPhase;
  steps: SetupStep[];
  error?: AppError;
}

export interface RuntimeStatus {
  kind: "dockerDesktop" | "dockerEngine" | "dockerInWsl" | "none";
  state: "running" | "starting" | "stopped" | "missing" | "unusable";
  checks: { name: string; result: string }[];
  logPath: string;
}

export interface GpuStatus {
  mode: "gpu" | "cpu";
  name?: string;
  driverVersion?: string;
  reasonCpu?: string;
}

export interface NowStatus {
  state: "idle" | "translating" | "paused" | "pausedRuntime" | "error";
  /** Plain reason when state == "error". */
  message?: string;
  current?: {
    seriesId: number;
    series: string;
    chapter: string;
    page: number;
    pages: number;
    startedAt: string;
  };
  /** The cause is a setting: offer Open Settings and Check again instead of Repair setup. */
  fixInSettings?: boolean;
}

export interface QueueSummary {
  chapters: number;
  series: number;
  next: {
    seriesId: number;
    series: string;
    chapter: string;
    moreInSeries: number;
    coverUrl?: string;
  }[];
}

export interface Problem {
  id: string;
  seriesId: number;
  series: string;
  chapter: string;
  message: string;
  detail: string;
  attempts: number;
  lastAttemptAt: string;
  coverUrl?: string;
  /** The fix is a setting: offer Open Settings next to Try again. */
  fixInSettings?: boolean;
}

export interface RecentGroup {
  seriesId: number;
  series: string;
  chapters: string;
  chapterIds: string[];
  finishedAt: string;
}

export interface Overview {
  setup: SetupState;
  runtime: RuntimeStatus;
  gpu: GpuStatus;
  now: NowStatus;
  upNext: QueueSummary;
  problems: Problem[];
  recent: RecentGroup[];
  readerUrl: string;
  appVersion: string;
}

export type SeriesFilter = "all" | "translating" | "waiting" | "off" | "problems";
export type SeriesSort = "recentlyUpdated" | "name" | "mostWaiting";

export type SeriesStatus =
  | { kind: "none" }
  | { kind: "translating"; chapter: string }
  | { kind: "waiting"; chapters: number }
  | { kind: "paused"; chapter: string }
  | { kind: "problem"; failedChapters: number; problemId: string };

export interface SeriesRow {
  id: number;
  title: string;
  coverUrl?: string;
  chaptersDownloaded: number;
  chaptersTranslated: number;
  enabled: boolean;
  status: SeriesStatus;
  updatedAt: string;
}

export interface SeriesPage {
  total: number;
  counts: Record<SeriesFilter, number>;
  items: SeriesRow[];
}

export interface AdvancedSettings {
  readerPort: number;
  translatorPort: number;
  libraryDir: string;
  gpu: "auto" | "always" | "never";
  translator: "sugoi";
  detectionSensitivity: number;
  /** Release channel the reader follows. Stable -> preview is allowed, preview -> stable is refused. */
  readerChannel: "stable" | "preview";
  /** Biboo's own Suwayomi, or one the user already has. */
  readerMode: "managed" | "external";
  /** The user's own Suwayomi. Kept while readerMode is "managed". */
  externalReader: ExternalReader;
}

/** A folder on this PC, or a folder inside a Docker volume. */
export interface ReaderLocation {
  kind: "folder" | "volume";
  /** kind "folder": full path. */
  path: string;
  /** kind "volume": the volume's name. */
  volume: string;
  /** kind "volume": folder inside the volume ("" for its root). */
  subpath: string;
}

export interface ExternalReader {
  /** e.g. http://localhost:4567 */
  url: string;
  username: string;
  /** Always "" from the backend; send it only to set a new one. */
  password: string;
  downloads: ReaderLocation;
  local: ReaderLocation;
}

/** What `detect_external_reader` found out from an address. */
export interface DetectedReader {
  url: string;
  version?: string;
  downloads?: ReaderLocation;
  local?: ReaderLocation;
  downloadsAsCbz?: boolean;
  foundBy: string;
}

export interface Settings {
  schema: number;
  targetLanguage: "ENG" | (string & {});
  /** Read-only; targetLanguage must be one of these. */
  availableTargetLanguages: { code: string; label: string }[];
  textStyle: "comic" | "clean" | "large";
  translateNewSeriesByDefault: boolean;
  startWithWindows: boolean;
  notifyChapterTranslated: boolean;
  advanced: AdvancedSettings;
  /** Read-only: the reader release that runs and when Biboo last looked for a newer one. */
  reader: { version?: string; checkedAt?: string };
  /** Read-only: the own Suwayomi's password is saved (it is never sent to the window). */
  externalReaderPasswordSet: boolean;
}

/** `update_settings` takes a deep partial of Settings. */
export type SettingsPatch = Partial<
  Omit<Settings, "advanced" | "availableTargetLanguages" | "reader" | "externalReaderPasswordSet">
> & {
  advanced?: Partial<Omit<AdvancedSettings, "externalReader">> & {
    externalReader?: Partial<ExternalReader>;
  };
};

export interface ImportCandidate {
  id: string;
  path: string;
  source: "composeLabels" | "folderScan" | "manual";
  series: number;
  translatedPages: number;
  bytes: number;
  freeBytes: number;
  /** Its containers are running (informational). */
  running: boolean;
  status: "new" | "declined" | "imported";
}

export interface ImportProgress {
  state: "idle" | "copying" | "verifying" | "repairing" | "done" | "failed";
  copiedBytes: number;
  totalBytes: number;
  blankChaptersFound: { series: string; chapter: string }[];
  /** The old setup's containers were stopped after copying. Its files are never deleted. */
  oldSetupStopped: boolean;
  /** Folder of the stopped setup; set when oldSetupStopped is true. */
  oldSetupPath?: string;
  error?: AppError;
}

export interface ChapterInfo {
  /** The watcher's chapter id, as in RecentGroup.chapterIds. */
  id: string;
  name: string;
  /** Suwayomi chapter number; `list_chapters` is ordered by it. */
  number: number;
  translated: boolean;
}

export interface ListSeriesArgs {
  search?: string;
  filter: SeriesFilter;
  sort: SeriesSort;
  offset: number;
  limit: number;
}

export interface MatchingArgs {
  search?: string;
  filter: SeriesFilter;
  enabled: boolean;
}

export type FolderPurpose = "library" | "import" | "suwayomi";

export interface WindowErrorReport {
  message: string;
  stack?: string;
  /** Where the window caught it. */
  source?: "error" | "unhandledrejection" | "render";
}

export type NavigateTarget = "home" | "series" | "settings";

export interface NavigatePayload {
  to: NavigateTarget;
  filter?: SeriesFilter;
}

export interface SeriesChangedPayload {
  ids: number[];
}

export interface EventMap {
  "overview-changed": Overview;
  "setup-progress": SetupState;
  "import-progress": ImportProgress;
  "library-move-progress": ImportProgress;
  "series-changed": SeriesChangedPayload;
  navigate: NavigatePayload;
}

export type EventName = keyof EventMap;
export type Unlisten = () => void;

/** The window's whole view of the backend. Implemented by the Tauri client and the mock. */
export interface BibooApi {
  getOverview(): Promise<Overview>;
  listSeries(args: ListSeriesArgs): Promise<SeriesPage>;
  setSeriesEnabled(ids: number[], enabled: boolean): Promise<void>;
  setSeriesEnabledMatching(args: MatchingArgs): Promise<{ changed: number }>;
  retryProblem(id: string): Promise<void>;
  /** Downloaded chapters of a series, ordered by chapter number. */
  listChapters(seriesId: number): Promise<ChapterInfo[]>;
  retranslate(seriesId: number, chapterIds: string[]): Promise<void>;
  skipCurrent(): Promise<void>;
  pauseTranslation(): Promise<void>;
  resumeTranslation(): Promise<void>;
  getSettings(): Promise<Settings>;
  updateSettings(patch: SettingsPatch): Promise<Settings>;
  openReader(): Promise<void>;
  /** Opens the series' translated copy in the reader (the original when nothing is translated). */
  openSeriesInReader(seriesId: number): Promise<void>;
  openLogFolder(): Promise<void>;
  startRuntime(): Promise<void>;
  getSetupState(): Promise<SetupState>;
  scanImportCandidates(includeHandled: boolean): Promise<ImportCandidate[]>;
  addImportFolder(path: string): Promise<ImportCandidate>;
  startImport(candidateId: string): Promise<void>;
  declineImport(candidateId: string): Promise<void>;
  getImportProgress(): Promise<ImportProgress>;
  /** `state: "idle"` when no library move is running. */
  getLibraryMoveProgress(): Promise<ImportProgress>;
  /** Runs the installer's setup steps again, in the app. Progress arrives as `setup-progress`. */
  repairSetup(): Promise<void>;
  /** Connects to the user's own Suwayomi with what they typed and finds its folders. Saves nothing. */
  detectExternalReader(reader: ExternalReader): Promise<DetectedReader>;
  /** Writes an error from the window to the log. Never rejects. */
  logWindowError(report: WindowErrorReport): Promise<void>;
  /** Saves a zip with settings and logs to the Desktop and shows it in Explorer. Can take half a minute. */
  saveErrorReport(): Promise<{ path: string }>;
  /** Native folder picker run by the backend. Resolves null when cancelled. */
  chooseFolder(purpose: FolderPurpose): Promise<string | null>;
  listen<E extends EventName>(event: E, handler: (payload: EventMap[E]) => void): Promise<Unlisten>;
}
