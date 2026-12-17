// In-memory implementation of BibooApi for UI work and tests without the backend.
// Deterministic: fixed sample series plus a seeded generator (same data as docs/mockup).
import type {
  AppError,
  BibooApi,
  ChapterInfo,
  DetectedReader,
  EventMap,
  EventName,
  ExternalReader,
  FolderPurpose,
  ImportCandidate,
  ImportProgress,
  ListSeriesArgs,
  ReaderLocation,
  MatchingArgs,
  NowStatus,
  Overview,
  Problem,
  RecentGroup,
  RuntimeStatus,
  SeriesFilter,
  SeriesPage,
  SeriesRow,
  Settings,
  SettingsPatch,
  SetupState,
  SetupStep,
  Unlisten,
  WindowErrorReport,
} from "./types";

/** `repairing`: a repair is halfway. `notSetUp`: the installer never ran. `failed`: a repair was rolled back. */
export type SetupScenario = "ready" | "repairing" | "notSetUp" | "failed";

export interface MockOptions {
  setup?: SetupScenario;
  /** Offer an import candidate (neither imported nor declined). */
  importCandidate?: boolean;
  /** A new setup with no series, listed before any other candidate. */
  emptyCandidate?: boolean;
  /** Free space on the target drive for the candidate, in bytes. */
  freeBytes?: number;
  /** Docker is not running: translation paused by the runtime. */
  runtimeStopped?: boolean;
  /** Nothing waiting, nothing translating. */
  upToDate?: boolean;
  /** Advance progress with timers (dev server). Off in tests. */
  live?: boolean;
  /** Artificial latency per command in ms (0 = resolve on the next microtask). */
  latencyMs?: number;
  /** Number of series in the library. */
  seriesCount?: number;
  /** Include an already-imported and a declined setup in the import history. */
  handledCandidates?: boolean;
  /** Translation stopped with an error (NowStatus "error"). */
  translationError?: boolean;
  /** Run library moves on timers. Tests turn this off and drive the move themselves. */
  autoMove?: boolean;
  /** Make the next automatic library move fail. */
  moveFails?: boolean;
  /** A library move is already running when the window opens (7.9 of 18.4 GB copied). */
  movingAtStart?: boolean;
  /** Release channel the reader starts on (default preview). */
  readerChannel?: "stable" | "preview";
  /** Start with the user's own Suwayomi; "problems" also shows what its checks can find. */
  externalReader?: "off" | "ok" | "problems";
}

/** Addresses the mock's `detect_external_reader` knows. */
export const MOCK_READERS = {
  /** In Docker; a bind mount for downloads and a volume for the local source. */
  docker: "http://localhost:4567",
  /** Asks for a login: username "me", password "pw". */
  login: "http://localhost:4570",
};

const EMPTY_LOCATION: ReaderLocation = { kind: "folder", path: "", volume: "", subpath: "" };

interface Item {
  id: number;
  title: string;
  coverUrl?: string;
  total: number;
  translated: number;
  state: "translating" | "waiting" | "problem" | "uptodate";
  enabled: boolean;
  updated: number; // minutes since last change; smaller = more recent
  failedChapter?: number;
}

const GB = 1024 ** 3;
const BASE_TIME = Date.parse("2026-12-14T14:05:00Z");

function seeded(seed: number) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const PREFIX = [
  "The Last",
  "Tomorrow's",
  "Saturday",
  "Moonlit",
  "Borrowed",
  "Rainy Day",
  "Little",
  "Northern",
  "Clockwork",
  "Midnight",
  "Seaside",
  "Hundredth",
  "Quiet",
  "Winter",
  "Lantern",
  "Stray",
  "Velvet",
  "Iron",
  "Paper",
  "Faraway",
];
const NOUN = [
  "Witch",
  "Courier",
  "Bakery",
  "Swordsmith",
  "Detective",
  "Dragon Keeper",
  "Student Council",
  "Tea House",
  "Exorcist",
  "Cartographer",
];

const FIXED: Omit<Item, "enabled">[] = [
  { id: 1, title: "Spy x Family", total: 12, translated: 11, state: "translating", updated: 2 },
  {
    id: 2,
    title: "Isekai Meikyuu de Harem o",
    total: 15,
    translated: 14,
    state: "problem",
    failedChapter: 3,
    updated: 30,
  },
  { id: 3, title: "Nige Jouzu no Wakagimi", total: 12, translated: 9, state: "waiting", updated: 45 },
  { id: 4, title: "Shinobi Ramen Club", total: 24, translated: 20, state: "waiting", updated: 60 },
  { id: 5, title: "Paper Moon Courier", total: 34, translated: 31, state: "waiting", updated: 90 },
  { id: 6, title: "Tensei Shitara Slime Datta Ken", total: 48, translated: 48, state: "uptodate", updated: 200 },
  { id: 7, title: "Hanabi After School", total: 18, translated: 16, state: "waiting", updated: 300 },
  { id: 8, title: "The Ninth Lighthouse", total: 41, translated: 39, state: "waiting", updated: 400 },
];

export function buildLibrary(count = 200): Item[] {
  const rand = seeded(20261214);
  const items: Item[] = FIXED.slice(0, count).map((f) => ({ ...f, enabled: true }));
  const used = new Set(items.map((i) => i.title));
  let k = 0;
  let g = 0;
  while (items.length < count) {
    let title = PREFIX[k % PREFIX.length] + " " + NOUN[Math.floor(k / PREFIX.length) % NOUN.length];
    if (k >= PREFIX.length * NOUN.length) title += " " + (Math.floor(k / (PREFIX.length * NOUN.length)) + 1);
    k++;
    if (used.has(title)) continue;
    used.add(title);
    const total = 5 + Math.floor(rand() * 215);
    const partial = Math.floor(total * rand() * 0.5);
    const updated = 500 + Math.floor(rand() * 20000);
    const off = g % 16 === 7;
    items.push({
      id: 100 + g,
      title,
      total,
      translated: off ? partial : total,
      state: "uptodate",
      enabled: !off,
      updated,
    });
    g++;
  }
  return items;
}

const iso = (minutesAgo: number) => new Date(BASE_TIME - minutesAgo * 60_000).toISOString();
const err = (code: AppError["code"], message: string, detail?: string, field?: string): AppError => {
  const e: AppError = { code, message };
  if (detail !== undefined) e.detail = detail;
  if (field !== undefined) e.field = field;
  return e;
};

const STEP_LABELS: Record<SetupStep["id"], string> = {
  checkingPc: "Checking your PC",
  checkingGpu: "Checking your graphics card",
  preparingTranslator: "Downloading the translator",
  startingReader: "Starting the reader",
};
const STEP_IDS: SetupStep["id"][] = ["checkingPc", "checkingGpu", "preparingTranslator", "startingReader"];
const TRANSLATOR_BYTES = 4.9 * GB;

const DEFAULT_SETTINGS: Settings = {
  schema: 1,
  targetLanguage: "ENG",
  availableTargetLanguages: [{ code: "ENG", label: "English" }],
  textStyle: "comic",
  translateNewSeriesByDefault: true,
  startWithWindows: true,
  notifyChapterTranslated: true,
  advanced: {
    readerPort: 4568,
    translatorPort: 8000,
    libraryDir: "C:\\Users\\you\\AppData\\Local\\BibooDesktop\\library",
    gpu: "auto",
    translator: "sugoi",
    detectionSensitivity: 50,
    readerChannel: "preview",
    readerMode: "managed",
    externalReader: {
      url: "",
      username: "",
      password: "",
      downloads: { ...EMPTY_LOCATION },
      local: { ...EMPTY_LOCATION },
    },
  },
  reader: { version: "v2.4.2512", checkedAt: new Date(Date.now() - 5 * 60 * 1000).toISOString() },
  externalReaderPasswordSet: false,
};

/** Ports the mock pretends another program is using. */
export const MOCK_BUSY_PORTS = [4567, 5432, 8080];

/** Folders the mock recognises as an existing setup for `add_import_folder`. */
export const MOCK_SETUP_FOLDERS = ["C:\\Users\\you\\Documents\\manga-setup"];

export class MockApi implements BibooApi {
  readonly opts: Required<MockOptions>;
  items: Item[];
  settings: Settings = structuredClone(DEFAULT_SETTINGS);
  setup: SetupState;
  runtime: RuntimeStatus;
  paused = false;
  page = 4;
  candidates: ImportCandidate[];
  importProgress: ImportProgress = {
    state: "idle",
    copiedBytes: 0,
    totalBytes: 0,
    blankChaptersFound: [],
    oldSetupStopped: false,
  };
  calls: { command: string; args?: unknown }[] = [];
  private failures = new Map<string, AppError[]>();
  private handlers = new Map<EventName, Set<(p: never) => void>>();
  private timers = new Set<ReturnType<typeof setTimeout>>();
  private recent: RecentGroup[];

  constructor(options: MockOptions = {}) {
    this.opts = {
      setup: "ready",
      importCandidate: false,
      emptyCandidate: false,
      freeBytes: 114.9 * GB,
      runtimeStopped: false,
      upToDate: false,
      live: false,
      latencyMs: 0,
      seriesCount: 200,
      handledCandidates: true,
      translationError: false,
      autoMove: true,
      moveFails: false,
      movingAtStart: false,
      readerChannel: "preview",
      externalReader: "off",
      ...(Object.fromEntries(Object.entries(options).filter(([, v]) => v !== undefined)) as MockOptions),
    };
    this.settings.advanced.readerChannel = this.opts.readerChannel;
    if (this.opts.externalReader !== "off") {
      this.settings.advanced.readerMode = "external";
      this.settings.advanced.externalReader = {
        url: MOCK_READERS.docker,
        username: "",
        password: "",
        downloads: { ...EMPTY_LOCATION, path: "D:\\Suwayomi\\downloads" },
        local: { ...EMPTY_LOCATION, kind: "volume", volume: "suwayomi_data", subpath: "local" },
      };
      this.settings.reader = { version: "v2.0.1727" };
    }
    if (this.opts.externalReader === "problems") {
      const at = new Date().toISOString();
      const p = (id: string, message: string, detail: string): Problem => ({
        id,
        seriesId: 0,
        series: "",
        chapter: "",
        message,
        detail,
        attempts: 1,
        lastAttemptAt: at,
        fixInSettings: true,
      });
      this.extraProblems = [
        p(
          "reader:login",
          "Your Suwayomi asks for a login, so Biboo can't see your library",
          "Suwayomi at http://localhost:4567 answered HTTP 401 Unauthorized. Enter its username and password in Settings > Suwayomi.",
        ),
        p(
          "reader:local-write",
          "Biboo can't write to your Suwayomi's local folder, so translated chapters can't be saved",
          "D:\\Suwayomi\\local: access denied. Check that the folder in Settings > Suwayomi is right and that Docker can share that drive.",
        ),
        p(
          "reader:version",
          "Your Suwayomi (v1.0.0) is too old for the series list, so Biboo shows translations only",
          "Translation still works. Update Suwayomi to see your library here. Missing: mangas",
        ),
      ];
    }
    this.items = buildLibrary(this.opts.seriesCount);
    if (this.opts.upToDate) {
      for (const it of this.items) {
        if (it.enabled && it.state !== "uptodate") {
          it.state = "uptodate";
          it.translated = it.total;
        }
      }
    }
    this.runtime = this.makeRuntime();
    this.setup = this.makeSetup(this.opts.setup);
    this.candidates = [];
    if (this.opts.emptyCandidate) {
      this.candidates.push({
        id: "compose-empty",
        path: "F:\\projects\\suwayomi",
        source: "composeLabels",
        series: 0,
        translatedPages: 0,
        bytes: 80 * 1024 ** 2,
        freeBytes: this.opts.freeBytes,
        running: true,
        status: "new",
      });
    }
    if (this.opts.importCandidate) {
      this.candidates.push({
        id: "compose-biboo-translator",
        path: "C:\\Users\\you\\Desktop\\biboo-translator",
        source: "composeLabels",
        series: 10,
        translatedPages: 1287,
        bytes: 18.4 * GB,
        freeBytes: this.opts.freeBytes,
        running: true,
        status: "new",
      });
    }
    if (this.opts.handledCandidates) {
      this.candidates.push(
        {
          id: "folder-archive",
          path: "D:\\DesktopArchive\\biboo-translator",
          source: "folderScan",
          series: 8,
          translatedPages: 902,
          bytes: 12.1 * GB,
          freeBytes: this.opts.freeBytes,
          running: false,
          status: "imported",
        },
        {
          id: "compose-suwayomi",
          path: "F:\\projects\\suwayomi",
          source: "composeLabels",
          series: 3,
          translatedPages: 0,
          bytes: 2.6 * GB,
          freeBytes: this.opts.freeBytes,
          running: true,
          status: "declined",
        },
      );
    }
    this.recent = this.makeRecent();
    if (this.opts.movingAtStart) {
      this.moveTarget = "D:\\Manga\\Biboo library";
      this.libraryMove = {
        state: "copying",
        copiedBytes: 7.9 * GB,
        totalBytes: this.libraryBytes,
        blankChaptersFound: [],
        oldSetupStopped: false,
      };
    }
    if (this.opts.live) this.startLive();
  }

  // ---- test helpers ------------------------------------------------------

  /** Make the next call to `command` reject with `error`. */
  failNext(command: string, error: AppError) {
    const list = this.failures.get(command) ?? [];
    list.push(error);
    this.failures.set(command, list);
  }

  emit<E extends EventName>(event: E, payload: EventMap[E]) {
    for (const h of this.handlers.get(event) ?? []) (h as (p: EventMap[E]) => void)(structuredClone(payload));
  }

  dispose() {
    for (const t of this.timers) clearTimeout(t);
    this.timers.clear();
  }

  // ---- internals ---------------------------------------------------------

  private async run<T>(command: string, args: unknown, fn: () => T): Promise<T> {
    this.calls.push({ command, args });
    if (this.opts.latencyMs > 0) await new Promise((r) => setTimeout(r, this.opts.latencyMs));
    else await Promise.resolve();
    const queued = this.failures.get(command);
    if (queued?.length) throw queued.shift();
    return structuredClone(fn());
  }

  private later(ms: number, fn: () => void) {
    const t = setTimeout(() => {
      this.timers.delete(t);
      fn();
    }, ms);
    this.timers.add(t);
  }

  private makeRuntime(): RuntimeStatus {
    return {
      kind: "dockerDesktop",
      state: this.opts.runtimeStopped ? "stopped" : "running",
      logPath: "%LOCALAPPDATA%\\BibooDesktop\\logs\\setup.log",
      checks: [
        { name: "docker command", result: "found" },
        { name: "Docker Desktop", result: this.opts.runtimeStopped ? "stopped" : "running" },
        { name: "docker compose", result: "v2.40.3" },
      ],
    };
  }

  private steps(states: SetupStep["state"][], downloaded = 3.1 * GB): SetupStep[] {
    return STEP_IDS.map((id, i) => {
      const step: SetupStep = { id, label: STEP_LABELS[id], state: states[i] };
      if (id === "checkingGpu" && states[i] === "done") step.detail = "NVIDIA GeForce RTX 5050";
      if (id === "preparingTranslator" && states[i] === "running") {
        step.progress = { done: downloaded, total: TRANSLATOR_BYTES, unit: "bytes" };
      }
      if (id === "startingReader" && states[i] === "running") {
        step.progress = { done: 2, total: 4, unit: "steps" };
      }
      return step;
    });
  }

  private makeSetup(s: SetupScenario): SetupState {
    switch (s) {
      case "ready":
        return { phase: "ready", steps: this.steps(["done", "done", "done", "done"]) };
      case "repairing":
        return { phase: "preparingTranslator", steps: this.steps(["done", "done", "running", "pending"]) };
      case "notSetUp":
        return {
          phase: "failed",
          steps: this.steps(["pending", "pending", "pending", "pending"]),
          error: err(
            "notSetUp",
            "Biboo isn't set up on this PC. Run the installer again.",
            "no install record under %LOCALAPPDATA%\\BibooDesktop",
          ),
        };
      case "failed":
        return {
          phase: "failed",
          steps: this.steps(["done", "done", "failed", "pending"]),
          error: err(
            "diskFull",
            "There isn't enough free space on drive C: to download the translator.",
            "write models/sugoi/model.bin: no space left on device",
          ),
        };
    }
  }

  private makeRecent(): RecentGroup[] {
    const by = (id: number) => this.items.find((i) => i.id === id)!;
    const plain = this.items
      .filter((i) => i.id >= 100 && i.enabled)
      .sort((a, b) => a.updated - b.updated)
      .slice(0, 3);
    const group = (it: Item | undefined, from: number, to: number, minutesAgo: number): RecentGroup | null => {
      if (!it) return null;
      const ids: string[] = [];
      for (let c = from; c <= to; c++) ids.push(`${it.id}-${c}`);
      return {
        seriesId: it.id,
        series: it.title,
        chapters: from === to ? `Chapter ${from}` : `Chapters ${from}–${to}`,
        chapterIds: ids,
        finishedAt: iso(minutesAgo),
      };
    };
    const rows = [
      group(by(1), 10, 11, 3),
      group(by(6), 48, 48, 138),
      group(plain[0], (plain[0]?.total ?? 3) - 2, plain[0]?.total ?? 3, 950),
      group(plain[1], plain[1]?.total ?? 1, plain[1]?.total ?? 1, 1105),
      group(plain[2], (plain[2]?.total ?? 2) - 1, plain[2]?.total ?? 2, 2460),
    ];
    return rows.filter((r): r is RecentGroup => r !== null);
  }

  private category(it: Item): SeriesFilter | "none" {
    if (!it.enabled) return "off";
    if (it.state === "translating") return "translating";
    if (it.state === "waiting") return "waiting";
    if (it.state === "problem") return "problems";
    return "none";
  }

  private nowState(): NowStatus["state"] {
    if (this.runtime.state !== "running") return "pausedRuntime";
    if (this.paused) return "paused";
    if (this.opts.translationError) return "error";
    return this.items.some((i) => i.enabled && i.state === "translating") ? "translating" : "idle";
  }

  private row(it: Item): SeriesRow {
    const now = this.nowState();
    let status: SeriesRow["status"] = { kind: "none" };
    if (it.enabled) {
      if (it.state === "translating") {
        const chapter = `Chapter ${it.translated + 1}`;
        status =
          now === "paused" || now === "pausedRuntime" ? { kind: "paused", chapter } : { kind: "translating", chapter };
      } else if (it.state === "waiting") status = { kind: "waiting", chapters: it.total - it.translated };
      else if (it.state === "problem") status = { kind: "problem", failedChapters: 1, problemId: `p-${it.id}` };
    }
    return {
      id: it.id,
      title: it.title,
      coverUrl: it.coverUrl,
      chaptersDownloaded: it.total,
      chaptersTranslated: it.translated,
      enabled: it.enabled,
      status,
      updatedAt: iso(it.updated),
    };
  }

  private matching(search: string | undefined, filter: SeriesFilter): Item[] {
    const q = (search ?? "").trim().toLowerCase();
    return this.items.filter(
      (it) => (filter === "all" || this.category(it) === filter) && (!q || it.title.toLowerCase().includes(q)),
    );
  }

  private counts(): Record<SeriesFilter, number> {
    const c: Record<SeriesFilter, number> = { all: this.items.length, translating: 0, waiting: 0, off: 0, problems: 0 };
    for (const it of this.items) {
      const cat = this.category(it);
      if (cat !== "none") c[cat]++;
    }
    return c;
  }

  private problems(): Problem[] {
    return this.items
      .filter((it) => it.enabled && it.state === "problem")
      .map((it) => ({
        id: `p-${it.id}`,
        seriesId: it.id,
        series: it.title,
        chapter: `Chapter ${it.failedChapter ?? it.translated + 1}`,
        message: `Chapter ${it.failedChapter ?? it.translated + 1} couldn't be translated`,
        detail: "Tried 3 times. Page 7 couldn't be read.",
        attempts: 3,
        lastAttemptAt: iso(it.updated),
        coverUrl: it.coverUrl,
      }));
  }

  overview(): Overview {
    const state = this.nowState();
    const current = this.items.find((i) => i.enabled && i.state === "translating");
    const waiting = this.items.filter((i) => i.enabled && i.state === "waiting").sort((a, b) => a.updated - b.updated);
    return {
      setup: this.setup,
      runtime: this.runtime,
      gpu: { mode: "gpu", name: "NVIDIA GeForce RTX 5050", driverVersion: "581.57" },
      now: {
        state,
        message: state === "error" ? "The translator stopped responding and couldn't be restarted." : undefined,
        current:
          current && state !== "idle"
            ? {
                seriesId: current.id,
                series: current.title,
                chapter: `Chapter ${current.translated + 1}`,
                page: this.page,
                pages: 30,
                startedAt: iso(1),
              }
            : undefined,
      },
      upNext: {
        chapters: waiting.reduce((s, i) => s + i.total - i.translated, 0),
        series: waiting.length,
        next: waiting.slice(0, 3).map((i) => ({
          seriesId: i.id,
          series: i.title,
          chapter: `Chapter ${i.translated + 1}`,
          moreInSeries: i.total - i.translated - 1,
          coverUrl: i.coverUrl,
        })),
      },
      problems: [...this.extraProblems, ...this.problems()],
      recent: this.recent.slice(0, 5),
      readerUrl:
        this.settings.advanced.readerMode === "external"
          ? this.settings.advanced.externalReader.url
          : `http://localhost:${this.settings.advanced.readerPort}`,
      appVersion: "0.1.0",
    };
  }

  private changed(ids: number[]) {
    this.emit("series-changed", { ids });
    this.emit("overview-changed", this.overview());
  }

  private startLive() {
    const tick = () => {
      if (this.setup.phase === "ready" && this.nowState() === "translating") {
        this.page = this.page >= 30 ? 1 : this.page + 1;
        this.emit("overview-changed", this.overview());
      }
      this.later(2000, tick);
    };
    this.later(2000, tick);
    if (this.opts.setup === "repairing") this.advanceSetup(3.1 * GB);
  }

  /** Problems that don't come from a series, e.g. a repair that was rolled back. */
  extraProblems: Problem[] = [];

  /** Test helper: the running repair is rolled back; the previous setup runs again and a problem says so. */
  rollBackRepair(message = "Repair didn't work, so your previous setup is still running") {
    this.extraProblems = [
      {
        id: "repair",
        seriesId: 0,
        series: "",
        chapter: "",
        message,
        detail: "write models/sugoi/model.bin: no space left on device",
        attempts: 1,
        lastAttemptAt: iso(0),
      },
    ];
    this.finishRepair();
  }

  /** Test helper: the running repair finishes now. */
  finishRepair() {
    this.setup = this.makeSetup("ready");
    this.emit("setup-progress", this.setup);
    this.emit("overview-changed", this.overview());
  }

  private advanceSetup(downloaded: number) {
    if (downloaded < TRANSLATOR_BYTES) {
      this.setup = {
        phase: "preparingTranslator",
        steps: this.steps(["done", "done", "running", "pending"], downloaded),
      };
      this.emit("setup-progress", this.setup);
      this.emit("overview-changed", this.overview());
      if (this.opts.live) this.later(700, () => this.advanceSetup(Math.min(TRANSLATOR_BYTES, downloaded + 0.2 * GB)));
      return;
    }
    this.setup = { phase: "startingReader", steps: this.steps(["done", "done", "done", "running"]) };
    this.emit("setup-progress", this.setup);
    this.later(1500, () => {
      this.setup = this.makeSetup("ready");
      this.emit("setup-progress", this.setup);
      this.emit("overview-changed", this.overview());
    });
  }

  private validate(patch: SettingsPatch) {
    const a = patch.advanced;
    const next = { ...this.settings.advanced, ...a };
    if (a?.readerPort !== undefined || a?.translatorPort !== undefined) {
      for (const [field, value] of [
        ["readerPort", a.readerPort],
        ["translatorPort", a.translatorPort],
      ] as const) {
        if (value === undefined) continue;
        if (!Number.isInteger(value) || value < 1024 || value > 65535) {
          throw err(
            "invalidSetting",
            "Choose a number between 1024 and 65535.",
            `${field}=${value}`,
            `advanced.${field}`,
          );
        }
        if (MOCK_BUSY_PORTS.includes(value)) {
          throw err(
            "portInUse",
            `Another program is already using ${value}.`,
            `bind 127.0.0.1:${value}: address in use`,
            `advanced.${field}`,
          );
        }
      }
      if (next.readerPort === next.translatorPort) {
        throw err(
          "portInUse",
          "The reader and the translator can't use the same number.",
          `port ${next.readerPort} assigned twice`,
          a.translatorPort !== undefined ? "advanced.translatorPort" : "advanced.readerPort",
        );
      }
    }
    if (a?.detectionSensitivity !== undefined && (a.detectionSensitivity < 0 || a.detectionSensitivity > 100)) {
      throw err(
        "invalidSetting",
        "Choose a value between 0 and 100.",
        `detectionSensitivity=${a.detectionSensitivity}`,
        "advanced.detectionSensitivity",
      );
    }
    if (a?.readerChannel === "stable" && this.settings.advanced.readerChannel === "preview") {
      throw err(
        "invalidSetting",
        "Stable (v2.4.2373) is older than the reader that last opened your library (v2.4.2512), so it can't read it yet.",
        "readerChannel preview -> stable",
        "advanced.readerChannel",
      );
    }
    if (a?.libraryDir !== undefined && !/^[A-Za-z]:\\/.test(a.libraryDir)) {
      throw err(
        "invalidSetting",
        "Choose a folder on a drive of this PC.",
        `libraryDir=${a.libraryDir}`,
        "advanced.libraryDir",
      );
    }
    if (patch.textStyle !== undefined && !["comic", "clean", "large"].includes(patch.textStyle)) {
      throw err("invalidSetting", "That text style isn't available.", `textStyle=${patch.textStyle}`, "textStyle");
    }
    if (
      patch.targetLanguage !== undefined &&
      !this.settings.availableTargetLanguages.some((l) => l.code === patch.targetLanguage)
    ) {
      throw err(
        "invalidSetting",
        "That language isn't available.",
        `targetLanguage=${patch.targetLanguage}`,
        "targetLanguage",
      );
    }
  }

  private runImport(c: ImportCandidate, copied: number) {
    const total = c.bytes;
    if (copied < total) {
      this.importProgress = {
        state: "copying",
        copiedBytes: copied,
        totalBytes: total,
        blankChaptersFound: [],
        oldSetupStopped: false,
      };
      this.emit("import-progress", this.importProgress);
      this.later(400, () => this.runImport(c, Math.min(total, copied + 0.8 * GB)));
      return;
    }
    this.importProgress = {
      state: "verifying",
      copiedBytes: total,
      totalBytes: total,
      blankChaptersFound: [],
      oldSetupStopped: false,
    };
    this.emit("import-progress", this.importProgress);
    this.later(1200, () => {
      this.importProgress = {
        state: "repairing",
        copiedBytes: total,
        totalBytes: total,
        blankChaptersFound: [{ series: "Biboo Repro", chapter: "Chapter 1" }],
        // Only setups found through Docker are stopped; a plain folder has nothing to stop.
        oldSetupStopped: c.source === "composeLabels",
        ...(c.source === "composeLabels" ? { oldSetupPath: c.path } : {}),
      };
      this.emit("import-progress", this.importProgress);
      this.later(1500, () => {
        this.importProgress = { ...this.importProgress, state: "done" };
        this.candidates = this.candidates.map((x) => (x.id === c.id ? { ...x, status: "imported" as const } : x));
        this.emit("import-progress", this.importProgress);
        this.emit("overview-changed", this.overview());
      });
    });
  }

  // ---- BibooApi ----------------------------------------------------------

  getOverview() {
    return this.run("get_overview", undefined, () => this.overview());
  }

  listSeries(args: ListSeriesArgs) {
    return this.run("list_series", args, (): SeriesPage => {
      const view = this.matching(args.search, args.filter);
      const waitingOf = (it: Item) => (it.enabled && it.state === "waiting" ? it.total - it.translated : 0);
      view.sort((a, b) => {
        if (args.sort === "name") return a.title.localeCompare(b.title);
        if (args.sort === "mostWaiting") return waitingOf(b) - waitingOf(a) || a.title.localeCompare(b.title);
        return a.updated - b.updated || a.id - b.id;
      });
      return {
        total: view.length,
        counts: this.counts(),
        items: view.slice(args.offset, args.offset + args.limit).map((it) => this.row(it)),
      };
    });
  }

  setSeriesEnabled(ids: number[], enabled: boolean) {
    return this.run("set_series_enabled", { ids, enabled }, () => {
      for (const it of this.items) if (ids.includes(it.id)) it.enabled = enabled;
      this.changed(ids);
    });
  }

  setSeriesEnabledMatching(args: MatchingArgs) {
    return this.run("set_series_enabled_matching", args, () => {
      const hits = this.matching(args.search, args.filter).filter((it) => it.enabled !== args.enabled);
      for (const it of hits) it.enabled = args.enabled;
      this.changed(hits.map((h) => h.id));
      return { changed: hits.length };
    });
  }

  retryProblem(id: string) {
    return this.run("retry_problem", { id }, () => {
      if (id.startsWith("reader:")) {
        // "Check again": the mock's checks find nothing wrong now.
        this.extraProblems = this.extraProblems.filter((p) => !p.id.startsWith("reader:"));
        this.emit("overview-changed", this.overview());
        return;
      }
      const it = this.items.find((i) => `p-${i.id}` === id);
      if (!it) throw err("notFound", "That problem was already resolved.");
      it.state = "waiting";
      it.translated = Math.min(it.translated, it.total - 1);
      this.changed([it.id]);
    });
  }

  listChapters(seriesId: number) {
    return this.run("list_chapters", { seriesId }, (): ChapterInfo[] => {
      const it = this.items.find((i) => i.id === seriesId);
      if (!it) throw err("notFound", "That series is no longer in your library.");
      return Array.from({ length: it.total }, (_, i) => ({
        id: `${it.id}-${i + 1}`,
        name: `Chapter ${i + 1}`,
        number: i + 1,
        translated: i < it.translated,
      }));
    });
  }

  retranslate(seriesId: number, chapterIds: string[]) {
    return this.run("retranslate", { seriesId, chapterIds }, () => {
      const it = this.items.find((i) => i.id === seriesId);
      if (!it) throw err("notFound", "That series is no longer in your library.");
      it.translated = Math.max(0, it.translated - chapterIds.length);
      if (it.state !== "translating") it.state = "waiting";
      this.recent = this.recent.filter((r) => r.seriesId !== seriesId || r.chapterIds.join() !== chapterIds.join());
      this.changed([seriesId]);
    });
  }

  skipCurrent() {
    return this.run("skip_current", undefined, () => {
      const it = this.items.find((i) => i.enabled && i.state === "translating");
      if (!it) throw err("notFound", "Nothing is being translated right now.");
      it.state = "uptodate";
      const next = this.items
        .filter((i) => i.enabled && i.state === "waiting")
        .sort((a, b) => a.updated - b.updated)[0];
      if (next) next.state = "translating";
      this.page = 1;
      this.changed(next ? [it.id, next.id] : [it.id]);
    });
  }

  pauseTranslation() {
    return this.run("pause_translation", undefined, () => {
      this.paused = true;
      this.changed(this.items.filter((i) => i.state === "translating").map((i) => i.id));
    });
  }

  resumeTranslation() {
    return this.run("resume_translation", undefined, () => {
      this.paused = false;
      this.changed(this.items.filter((i) => i.state === "translating").map((i) => i.id));
    });
  }

  getSettings() {
    return this.run("get_settings", undefined, () => this.settings);
  }

  updateSettings(patch: SettingsPatch) {
    return this.run("update_settings", { patch }, () => {
      this.validate(patch);
      const { libraryDir, ...advanced } = patch.advanced ?? {};
      const moving = libraryDir !== undefined && libraryDir !== this.settings.advanced.libraryDir;
      if (
        moving &&
        this.libraryMove &&
        (this.libraryMove.state === "copying" || this.libraryMove.state === "verifying")
      ) {
        throw err("busy", "Your library is already being moved.", undefined, "advanced.libraryDir");
      }
      const { externalReader, ...rest } = advanced;
      const { password, ...readerRest } = externalReader ?? {};
      if (password !== undefined) this.externalPassword = password;
      this.settings = {
        ...this.settings,
        ...patch,
        availableTargetLanguages: this.settings.availableTargetLanguages,
        reader: this.settings.reader,
        externalReaderPasswordSet: this.externalPassword !== "",
        advanced: {
          ...this.settings.advanced,
          ...rest,
          externalReader: { ...this.settings.advanced.externalReader, ...readerRest, password: "" },
        },
      } as Settings;
      if (rest.readerMode !== undefined || externalReader !== undefined) {
        this.emit("overview-changed", this.overview());
      }
      if (patch.advanced?.readerPort !== undefined) this.emit("overview-changed", this.overview());
      // The library folder only changes once the move finishes.
      if (moving) this.startLibraryMove(libraryDir);
      return this.settings;
    });
  }

  // ---- library move (also driven directly by tests) -------------------------

  libraryMove: ImportProgress | null = null;
  moveTarget: string | null = null;
  readonly libraryBytes = 18.4 * GB;

  private startLibraryMove(target: string) {
    this.moveTarget = target;
    this.libraryMove = {
      state: "copying",
      copiedBytes: 0,
      totalBytes: this.libraryBytes,
      blankChaptersFound: [],
      oldSetupStopped: false,
    };
    if (!this.opts.autoMove) return;
    const step = (copied: number) => {
      if (this.opts.moveFails && copied >= this.libraryBytes / 2) return this.failMove();
      if (copied < this.libraryBytes) {
        this.moveProgress(copied);
        this.later(this.opts.live ? 400 : 0, () => step(Math.min(this.libraryBytes, copied + 0.9 * GB)));
        return;
      }
      this.moveProgress(this.libraryBytes, "verifying");
      this.later(this.opts.live ? 1200 : 0, () => this.finishMove());
    };
    this.later(0, () => step(0));
  }

  moveProgress(copiedBytes: number, state: "copying" | "verifying" = "copying") {
    this.libraryMove = {
      state,
      copiedBytes,
      totalBytes: this.libraryBytes,
      blankChaptersFound: [],
      oldSetupStopped: false,
    };
    this.emit("library-move-progress", this.libraryMove);
  }

  finishMove() {
    if (this.moveTarget)
      this.settings = { ...this.settings, advanced: { ...this.settings.advanced, libraryDir: this.moveTarget } };
    this.moveTarget = null;
    this.libraryMove = {
      state: "done",
      copiedBytes: this.libraryBytes,
      totalBytes: this.libraryBytes,
      blankChaptersFound: [],
      oldSetupStopped: false,
    };
    this.emit("library-move-progress", this.libraryMove);
  }

  failMove() {
    this.moveTarget = null;
    this.libraryMove = {
      state: "failed",
      copiedBytes: this.libraryMove?.copiedBytes ?? 0,
      totalBytes: this.libraryBytes,
      blankChaptersFound: [],
      oldSetupStopped: false,
      error: err(
        "diskFull",
        "There isn't enough free space on the new drive.",
        "copy library/manga: no space left on device",
      ),
    };
    this.emit("library-move-progress", this.libraryMove);
  }

  openReader() {
    return this.run("open_reader", undefined, () => {
      if (this.runtime.state !== "running")
        throw err("runtimeStopped", "The reader isn't running because Docker is stopped.");
    });
  }

  openSeriesInReader(seriesId: number) {
    return this.run("open_series_in_reader", { seriesId }, () => undefined);
  }

  openLogFolder() {
    return this.run("open_log_folder", undefined, () => undefined);
  }

  startRuntime() {
    return this.run("start_runtime", undefined, () => {
      this.runtime = { ...this.runtime, state: "starting" };
      this.emit("overview-changed", this.overview());
      this.later(this.opts.live ? 2500 : 0, () => {
        this.runtime = { ...this.runtime, state: "running" };
        this.emit("overview-changed", this.overview());
      });
    });
  }

  getSetupState() {
    return this.run("get_setup_state", undefined, () => this.setup);
  }

  scanImportCandidates(includeHandled: boolean) {
    return this.run("scan_import_candidates", { includeHandled }, () =>
      includeHandled ? this.candidates : this.candidates.filter((c) => c.status === "new"),
    );
  }

  addImportFolder(path: string) {
    return this.run("add_import_folder", { path }, () => {
      const existing = this.candidates.find((c) => c.path.toLowerCase() === path.toLowerCase());
      if (existing) return existing;
      if (!MOCK_SETUP_FOLDERS.some((f) => f.toLowerCase() === path.toLowerCase())) {
        throw err(
          "notFound",
          "There's no manga library in that folder.",
          `no suwayomi data or biboo service under ${path}`,
        );
      }
      const c: ImportCandidate = {
        id: `manual-${this.candidates.length + 1}`,
        path,
        source: "manual",
        series: 4,
        translatedPages: 310,
        bytes: 3.2 * GB,
        freeBytes: this.opts.freeBytes,
        running: false,
        status: "new",
      };
      this.candidates.push(c);
      return c;
    });
  }

  startImport(candidateId: string) {
    return this.run("start_import", { candidateId }, () => {
      const c = this.candidates.find((x) => x.id === candidateId);
      if (!c) throw err("notFound", "That setup can no longer be found.");
      if (c.freeBytes < c.bytes) throw err("diskFull", "There isn't enough free space to bring this library over.");
      if (
        this.importProgress.state === "copying" ||
        this.importProgress.state === "verifying" ||
        this.importProgress.state === "repairing"
      ) {
        throw err("busy", "Your library is already being brought over.");
      }
      this.later(0, () => this.runImport(c, 0));
    });
  }

  declineImport(candidateId: string) {
    return this.run("decline_import", { candidateId }, () => {
      if (!this.candidates.some((x) => x.id === candidateId))
        throw err("notFound", "That setup can no longer be found.");
      this.candidates = this.candidates.map((x) => (x.id === candidateId ? { ...x, status: "declined" as const } : x));
    });
  }

  getImportProgress() {
    return this.run("get_import_progress", undefined, () => this.importProgress);
  }

  getLibraryMoveProgress() {
    return this.run(
      "get_library_move_progress",
      undefined,
      (): ImportProgress =>
        this.libraryMove ?? {
          state: "idle",
          copiedBytes: 0,
          totalBytes: 0,
          blankChaptersFound: [],
          oldSetupStopped: false,
        },
    );
  }

  /**
   * Starts the four setup steps again and returns at once. With `live` the steps advance on timers
   * until ready; in tests they stay at the translator step until `finishRepair()`.
   */
  repairSetup() {
    return this.run("repair_setup", undefined, () => {
      const running = this.setup.phase !== "ready" && this.setup.phase !== "failed";
      if (running) throw err("busy", "Biboo is already being repaired.");
      this.setup = { phase: "checkingPc", steps: this.steps(["running", "pending", "pending", "pending"]) };
      this.emit("setup-progress", this.setup);
      this.emit("overview-changed", this.overview());
      this.later(this.opts.live ? 1200 : 0, () => this.advanceSetup(0));
    });
  }

  logWindowError(report: WindowErrorReport) {
    return this.run("log_window_error", report, () => undefined).catch(() => undefined);
  }

  /** Collecting the logs takes a while in the real app; with `live` the mock waits a moment too. */
  async saveErrorReport() {
    const result = await this.run("save_error_report", undefined, () => ({
      path: "C:\\Users\\you\\Desktop\\Biboo error report 2026-12-14 14-05.zip",
    }));
    if (this.opts.live) await new Promise<void>((resolve) => this.later(1500, resolve));
    return result;
  }

  /** What the native picker "returns" per purpose; tests may change it (null = cancelled). */
  folderChoices: Record<FolderPurpose, string | null> = {
    library: "D:\\Manga\\Biboo library",
    import: MOCK_SETUP_FOLDERS[0],
    suwayomi: "E:\\Suwayomi\\local",
  };

  /** The own Suwayomi's saved password; never sent to the window. */
  externalPassword = "";

  detectExternalReader(reader: ExternalReader) {
    return this.run("detect_external_reader", { reader }, (): DetectedReader => {
      const url = reader.url.trim().replace(/\/+$/, "");
      if (!/^http:\/\//i.test(url)) {
        throw err(
          "invalidSetting",
          "Enter the address you open Suwayomi with, like http://localhost:4567.",
          undefined,
          "advanced.externalReader.url",
        );
      }
      if (url === MOCK_READERS.login) {
        const pw = reader.password || this.externalPassword;
        if (!reader.username) {
          throw err(
            "readerLogin",
            "Your Suwayomi asks for a login, so Biboo can't see your library",
            `Suwayomi at ${url} answered HTTP 401 Unauthorized. Enter its username and password in Settings > Suwayomi.`,
          );
        }
        if (reader.username !== "me" || pw !== "pw") {
          throw err(
            "readerLogin",
            "Your Suwayomi didn't accept Biboo's username and password",
            `Suwayomi at ${url}: Unauthorized. Check the username and password in Settings > Suwayomi.`,
          );
        }
        return {
          url,
          version: "v2.1.1867",
          downloads: { ...EMPTY_LOCATION, path: "C:\\Users\\you\\AppData\\Local\\Tachidesk\\downloads" },
          local: { ...EMPTY_LOCATION, path: "C:\\Users\\you\\AppData\\Local\\Tachidesk\\local" },
          downloadsAsCbz: false,
          foundBy: "Found from your Suwayomi's settings.",
        };
      }
      if (url === MOCK_READERS.docker) {
        return {
          url,
          version: "v2.0.1727",
          downloads: { ...EMPTY_LOCATION, path: "D:\\Suwayomi\\downloads" },
          local: { ...EMPTY_LOCATION, kind: "volume", volume: "suwayomi_data", subpath: "local" },
          downloadsAsCbz: true,
          foundBy: "Found from your Suwayomi's Docker container.",
        };
      }
      throw err("readerUnreachable", `Can't reach your Suwayomi at ${url}`, "connection refused");
    });
  }

  chooseFolder(purpose: FolderPurpose) {
    return this.run("choose_folder", { purpose }, () => this.folderChoices[purpose]);
  }

  async listen<E extends EventName>(event: E, handler: (payload: EventMap[E]) => void): Promise<Unlisten> {
    let set = this.handlers.get(event);
    if (!set) {
      set = new Set();
      this.handlers.set(event, set);
    }
    const h = handler as (p: never) => void;
    set.add(h);
    return () => {
      set.delete(h);
    };
  }
}

/** Reads a scenario from the dev URL, e.g. `?setup=notSetUp&import=1&stopped=1&error=1&movefail=1`. */
export function mockOptionsFromUrl(search: string): MockOptions {
  const q = new URLSearchParams(search);
  const setup = q.get("setup") as SetupScenario | null;
  const free = q.get("freeGb");
  const opts: MockOptions = {
    setup: setup ?? "ready",
    importCandidate: q.get("import") === "1",
    runtimeStopped: q.get("stopped") === "1",
    upToDate: q.get("uptodate") === "1",
    translationError: q.get("error") === "1",
    moveFails: q.get("movefail") === "1",
    live: true,
    latencyMs: 120,
  };
  if (free) opts.freeBytes = Number(free) * GB;
  const own = q.get("own");
  if (own === "ok" || own === "problems") opts.externalReader = own;
  return opts;
}
