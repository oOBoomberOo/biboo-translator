import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { useApi } from "../api";
import { toAppError } from "../api/client";
import type {
  AdvancedSettings,
  ImportCandidate,
  ImportProgress,
  Overview,
  Settings,
  SettingsPatch,
} from "../api/types";
import { DetailsToggle, InlineError, ProgressBar } from "../components/common";
import { ChevronIcon } from "../components/Icons";
import { SaveErrorReport } from "../components/SaveErrorReport";
import { formatCount, formatSize, formatSizeOf, formatWhen, lowerFirst, plural } from "../lib/format";
import { hasRoomFor, sizeLine } from "./ImportDialog";
import { OwnSuwayomiSection } from "./OwnSuwayomi";

const FIELD_KEYS = [
  "targetLanguage",
  "textStyle",
  "translateNewSeriesByDefault",
  "startWithWindows",
  "notifyChapterTranslated",
  "advanced.readerPort",
  "advanced.translatorPort",
  "advanced.libraryDir",
  "advanced.gpu",
  "advanced.translator",
  "advanced.detectionSensitivity",
  "advanced.readerChannel",
] as const;

export type FieldKey = (typeof FIELD_KEYS)[number];

const isFieldKey = (f: string | undefined): f is FieldKey => !!f && (FIELD_KEYS as readonly string[]).includes(f);

const TEXT_STYLES: [Settings["textStyle"], string][] = [
  ["comic", "Comic (default)"],
  ["clean", "Clean"],
  ["large", "Large"],
];

const GPU_CHOICES: [AdvancedSettings["gpu"], string][] = [
  ["auto", "Automatic"],
  ["always", "Always"],
  ["never", "Never"],
];

const READER_CHANNELS: [AdvancedSettings["readerChannel"], string][] = [
  ["stable", "Stable"],
  ["preview", "Preview"],
];

/** "Suwayomi v2.4.2512 (preview) · checked today, 14:31" */
function readerLine(s: Settings): string {
  const version = s.reader.version ? `Suwayomi ${s.reader.version}` : "Suwayomi";
  const checked = s.reader.checkedAt ? ` · checked ${lowerFirst(formatWhen(s.reader.checkedAt))}` : "";
  return `${version} (${s.advanced.readerChannel})${checked}`;
}

const IMPORT_STATUS: Record<ImportCandidate["status"], string | null> = {
  new: null,
  imported: "Already brought over",
  declined: "You chose not now",
};

function patchFor(field: FieldKey, value: unknown): SettingsPatch {
  if (field.startsWith("advanced.")) {
    return { advanced: { [field.slice("advanced.".length)]: value } as Partial<AdvancedSettings> };
  }
  return { [field]: value } as SettingsPatch;
}

function valueAt(s: Settings, field: FieldKey): unknown {
  if (field.startsWith("advanced.")) return s.advanced[field.slice("advanced.".length) as keyof AdvancedSettings];
  return s[field as keyof Settings];
}

function apply(s: Settings, field: FieldKey, value: unknown): Settings {
  if (field.startsWith("advanced.")) {
    return { ...s, advanced: { ...s.advanced, [field.slice("advanced.".length)]: value } };
  }
  return { ...s, [field]: value };
}

type Save = (field: FieldKey, value: unknown, options?: { optimistic?: boolean }) => Promise<boolean>;

interface Props {
  overview: Overview;
  /** Latest `library-move-progress`, kept by App so it survives leaving this page. */
  libraryMove: ImportProgress | null;
  onDismissMove: () => void;
  /** Reads the current library move from the backend (App applies it). */
  onReadMove: () => Promise<void>;
  onStartImport: (c: ImportCandidate) => Promise<void>;
  /** Starts a repair. The setup screen replaces this page while it runs. */
  onRepair: () => Promise<void>;
  /** A repair started from this page has finished and worked. */
  repairFinished: boolean;
}

export function SettingsScreen({
  overview,
  libraryMove,
  onDismissMove,
  onReadMove,
  onStartImport,
  onRepair,
  repairFinished,
}: Props) {
  const api = useApi();
  const [saved, setSaved] = useState<Settings | null>(null);
  const [draft, setDraft] = useState<Settings | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [errors, setErrors] = useState<Partial<Record<FieldKey, string>>>({});
  const [generalError, setGeneralError] = useState<string | null>(null);
  // Open when there is something to show in it: a library move, or the result of a repair.
  const [advancedOpen, setAdvancedOpen] = useState(libraryMove !== null && libraryMove.state !== "done");
  useEffect(() => {
    if (repairFinished) setAdvancedOpen(true);
  }, [repairFinished]);
  const savedRef = useRef<Settings | null>(null);
  savedRef.current = saved;

  const load = async () => {
    try {
      const s = await api.getSettings();
      setSaved(s);
      setDraft(s);
      setLoadError(null);
    } catch (e) {
      setLoadError(toAppError(e).message);
    }
  };
  useEffect(() => {
    void load();
  }, [api]);

  // Show a move that is already running as soon as this page opens.
  useEffect(() => {
    void onReadMove();
  }, [onReadMove]);

  // The library folder setting flips when the move finishes; read it again then.
  // A running move opens Advanced, where its progress is shown.
  const moveState = libraryMove?.state;
  useEffect(() => {
    if (moveState === "done") void load();
    if (moveState === "copying" || moveState === "verifying") setAdvancedOpen(true);
  }, [moveState]);

  /**
   * Saves one field. A failed save changes nothing on the backend, so the field goes back to its
   * saved value. The message is shown next to the field named by `AppError.field`, or at the top of
   * the page when the error doesn't name one.
   */
  const save: Save = async (field, value, options) => {
    if (options?.optimistic !== false) setDraft((d) => (d ? apply(d, field, value) : d));
    setErrors((e) => ({ ...e, [field]: undefined }));
    setGeneralError(null);
    try {
      const next = await api.updateSettings(patchFor(field, value));
      setSaved(next);
      setDraft((d) => (d ? apply(d, field, valueAt(next, field)) : next));
      return true;
    } catch (e) {
      const err = toAppError(e);
      const base = savedRef.current;
      const target = isFieldKey(err.field) ? err.field : null;
      if (base) {
        setDraft((d) => {
          if (!d) return d;
          let r = apply(d, field, valueAt(base, field));
          if (target) r = apply(r, target, valueAt(base, target));
          return r;
        });
      }
      if (target) setErrors((x) => ({ ...x, [target]: err.message }));
      else setGeneralError(err.message);
      return false;
    }
  };

  if (!draft) {
    return (
      <div className="pane">
        <h1 className="page-title">Settings</h1>
        {loadError ? (
          <>
            <InlineError message={loadError} />
            <button type="button" className="btn" onClick={() => void load()}>
              Try again
            </button>
          </>
        ) : (
          <p className="sr" role="status">
            Loading
          </p>
        )}
      </div>
    );
  }

  const langOptions: [string, string][] = draft.availableTargetLanguages.map((l) => [l.code, l.label]);
  if (!langOptions.some(([code]) => code === draft.targetLanguage))
    langOptions.unshift([draft.targetLanguage, draft.targetLanguage]);

  return (
    <div className="pane">
      <h1 className="page-title">Settings</h1>
      <InlineError message={generalError} />
      <ul className="list settings">
        <SelectRow
          label="Language to translate into"
          value={draft.targetLanguage}
          options={langOptions}
          error={errors.targetLanguage}
          onChange={(v) => void save("targetLanguage", v)}
        />
        <SelectRow
          label="Text style"
          value={draft.textStyle}
          options={TEXT_STYLES}
          error={errors.textStyle}
          onChange={(v) => void save("textStyle", v)}
        />
        <SwitchRow
          label="Translate new series automatically"
          checked={draft.translateNewSeriesByDefault}
          error={errors.translateNewSeriesByDefault}
          onChange={(v) => void save("translateNewSeriesByDefault", v)}
        />
        <SwitchRow
          label="Start with Windows"
          checked={draft.startWithWindows}
          error={errors.startWithWindows}
          onChange={(v) => void save("startWithWindows", v)}
        />
        <SwitchRow
          label="Notify me when a chapter is translated"
          checked={draft.notifyChapterTranslated}
          error={errors.notifyChapterTranslated}
          onChange={(v) => void save("notifyChapterTranslated", v)}
        />
      </ul>

      {saved && (
        <OwnSuwayomiSection
          settings={saved}
          onSaved={(s) => {
            setSaved(s);
            setDraft(s);
          }}
        />
      )}

      <button
        type="button"
        className="disclosure"
        aria-expanded={advancedOpen}
        aria-controls="advanced"
        onClick={() => setAdvancedOpen(!advancedOpen)}
      >
        Advanced <ChevronIcon />
      </button>
      <div id="advanced" hidden={!advancedOpen}>
        {advancedOpen && (
          <Advanced
            overview={overview}
            draft={draft}
            errors={errors}
            save={save}
            libraryMove={libraryMove}
            onDismissMove={onDismissMove}
            onStartImport={onStartImport}
            onRepair={onRepair}
            repairFinished={repairFinished}
          />
        )}
      </div>
    </div>
  );
}

function Advanced({
  overview,
  draft,
  errors,
  save,
  libraryMove,
  onDismissMove,
  onStartImport,
  onRepair,
  repairFinished,
}: {
  overview: Overview;
  draft: Settings;
  errors: Partial<Record<FieldKey, string>>;
  save: Save;
  libraryMove: ImportProgress | null;
  onDismissMove: () => void;
  onStartImport: (c: ImportCandidate) => Promise<void>;
  onRepair: () => Promise<void>;
  repairFinished: boolean;
}) {
  const api = useApi();
  const a = draft.advanced;
  const [busy, setBusy] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const now = overview.now.state;
  const paused = now === "paused";
  const imports = useImportList(onStartImport);

  const act = async (name: string, fn: () => Promise<unknown>, done?: string) => {
    setBusy(name);
    setError(null);
    setNote(null);
    try {
      await fn();
      if (done) setNote(done);
    } catch (e) {
      setError(toAppError(e).message);
    } finally {
      setBusy(null);
    }
  };

  // The user's own Suwayomi: Biboo's reader, its library and imports into it aren't in use.
  const own = a.readerMode === "external";

  const gpuSub =
    overview.gpu.mode === "gpu" && overview.gpu.name
      ? `${overview.gpu.name} detected`
      : (overview.gpu.reasonCpu ?? "Translating with the processor");

  return (
    <>
      <ul className="list settings">
        {!own && (
          <NumberRow
            label="Reader address"
            prefix="localhost :"
            value={a.readerPort}
            error={errors["advanced.readerPort"]}
            onCommit={(v) => void save("advanced.readerPort", v)}
          />
        )}
        <NumberRow
          label="Translator port"
          value={a.translatorPort}
          error={errors["advanced.translatorPort"]}
          onCommit={(v) => void save("advanced.translatorPort", v)}
        />
        {!own && (
          <LibraryFolderRow
            dir={a.libraryDir}
            error={errors["advanced.libraryDir"]}
            save={save}
            move={libraryMove}
            onDismissMove={onDismissMove}
          />
        )}
        <SelectRow
          label="Use graphics card"
          sub={gpuSub}
          value={a.gpu}
          options={GPU_CHOICES}
          error={errors["advanced.gpu"]}
          onChange={(v) => void save("advanced.gpu", v)}
        />
        {!own && (
          <SelectRow
            label="Reader"
            sub={readerLine(draft)}
            value={a.readerChannel}
            options={READER_CHANNELS}
            error={errors["advanced.readerChannel"]}
            onChange={(v) => void save("advanced.readerChannel", v)}
          />
        )}
        <SelectRow
          label="Translation engine"
          value={a.translator}
          options={[["sugoi", "Offline – Sugoi"]]}
          error={errors["advanced.translator"]}
          onChange={(v) => void save("advanced.translator", v)}
        />
        <RangeRow
          label="Text detection sensitivity"
          value={a.detectionSensitivity}
          error={errors["advanced.detectionSensitivity"]}
          onCommit={(v) => void save("advanced.detectionSensitivity", v)}
        />
        <li>
          <p className="grow title">Translation</p>
          <div className="ctl">
            {paused ? (
              <button
                type="button"
                className="btn"
                disabled={busy !== null}
                onClick={() => void act("resume", () => api.resumeTranslation())}
              >
                Resume translation
              </button>
            ) : (
              <button
                type="button"
                className="btn"
                disabled={busy !== null || now === "pausedRuntime"}
                onClick={() => void act("pause", () => api.pauseTranslation())}
              >
                Pause translation
              </button>
            )}
            <button
              type="button"
              className="btn"
              disabled={busy !== null || now !== "translating"}
              onClick={() => void act("skip", () => api.skipCurrent(), "Skipped. The next chapter is starting.")}
            >
              Skip current chapter
            </button>
          </div>
        </li>
      </ul>
      <div className="btn-row advanced-actions">
        <button type="button" className="btn" disabled={busy !== null} onClick={() => void act("repair", onRepair)}>
          {busy === "repair" ? "Repairing…" : "Repair setup"}
        </button>
        {!own && imports.button}
        <button
          type="button"
          className="btn"
          disabled={busy !== null}
          onClick={() => void act("log", () => api.openLogFolder())}
        >
          Open log folder
        </button>
        <SaveErrorReport />
      </div>
      <p className="note action-note">
        The report includes your settings, recent logs and the names of your series. Nothing is sent anywhere.
      </p>
      <InlineError message={error} />
      <p className="note action-note" role="status">
        {note ?? (repairFinished ? "Repair finished." : null)}
      </p>
      {!own && imports.section}
    </>
  );
}

/** Library folder with its move progress. The old path stays until the move is done. */
function LibraryFolderRow({
  dir,
  error,
  save,
  move,
  onDismissMove,
}: {
  dir: string;
  error?: string;
  save: Save;
  move: ImportProgress | null;
  onDismissMove: () => void;
}) {
  const api = useApi();
  const [choosing, setChoosing] = useState(false);
  const [starting, setStarting] = useState(false);
  const [pickError, setPickError] = useState<string | null>(null);
  const moving = starting || move?.state === "copying" || move?.state === "verifying";

  useEffect(() => {
    if (move) setStarting(false);
  }, [move]);

  const change = async () => {
    setChoosing(true);
    setPickError(null);
    try {
      const picked = await api.chooseFolder("library");
      if (!picked || picked === dir) return;
      onDismissMove();
      // The backend starts a move and returns the unchanged settings.
      const ok = await save("advanced.libraryDir", picked, { optimistic: false });
      if (ok) setStarting(true);
    } catch (e) {
      setPickError(toAppError(e).message);
    } finally {
      setChoosing(false);
    }
  };

  let progress: ReactNode = null;
  if (moving) {
    const text =
      move?.state === "verifying"
        ? "Moving your library — checking the copied files"
        : move
          ? `Moving your library — ${formatSizeOf(move.copiedBytes, move.totalBytes)}`
          : "Moving your library";
    progress = (
      <div className="move" role="status">
        <p className="sub move-line">{text}</p>
        {move?.state === "copying" && (
          <ProgressBar
            label="Moving your library"
            done={move.copiedBytes}
            total={move.totalBytes}
            text={formatSizeOf(move.copiedBytes, move.totalBytes)}
          />
        )}
      </div>
    );
  } else if (move?.state === "done") {
    progress = (
      <p className="sub move-line" role="status">
        Your library was moved.
      </p>
    );
  } else if (move?.state === "failed") {
    const details = [move.error?.message, move.error?.detail].filter(Boolean).join("\n");
    progress = (
      <div className="move">
        <p className="inline-error" role="alert">
          Your library couldn't be moved. Nothing was changed.
        </p>
        {details && <DetailsToggle>{details}</DetailsToggle>}
      </div>
    );
  }

  return (
    <li>
      <div className="grow">
        <p className="title" id="libdir-label">
          Library folder
        </p>
        <p className="path" title={dir}>
          {dir}
        </p>
        {progress}
        <InlineError message={error ?? pickError} />
      </div>
      <div className="ctl">
        <button
          type="button"
          className="btn"
          aria-describedby="libdir-label"
          disabled={choosing || moving}
          onClick={() => void change()}
        >
          Change…
        </button>
      </div>
    </li>
  );
}

/** "Import from an existing setup…": every setup found, with what happened to it, plus a folder picker. */
function useImportList(onStartImport: (c: ImportCandidate) => Promise<void>) {
  const api = useApi();
  const [list, setList] = useState<ImportCandidate[] | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [folderError, setFolderError] = useState<string | null>(null);

  const open = async () => {
    setBusy("scan");
    setError(null);
    try {
      setList(await api.scanImportCandidates(true));
    } catch (e) {
      setError(toAppError(e).message);
    } finally {
      setBusy(null);
    }
  };

  const chooseFolder = async () => {
    setBusy("folder");
    setFolderError(null);
    try {
      const path = await api.chooseFolder("import");
      if (!path) return;
      const c = await api.addImportFolder(path);
      setList((l) => (l && l.some((x) => x.id === c.id) ? l.map((x) => (x.id === c.id ? c : x)) : [...(l ?? []), c]));
    } catch (e) {
      setFolderError(toAppError(e).message);
    } finally {
      setBusy(null);
    }
  };

  const bring = async (c: ImportCandidate) => {
    setBusy(c.id);
    setError(null);
    try {
      await onStartImport(c);
    } catch (e) {
      setError(toAppError(e).message);
      setBusy(null);
    }
  };

  const button = (
    <button
      type="button"
      className="btn"
      aria-expanded={list !== null}
      aria-controls="import-list"
      disabled={busy === "scan"}
      onClick={() => (list ? setList(null) : void open())}
    >
      {busy === "scan" ? "Looking…" : "Import from an existing setup…"}
    </button>
  );
  const section = (
    <section id="import-list" className="import-list" aria-labelledby="import-list-h" hidden={list === null && !error}>
      <h2 className="section" id="import-list-h">
        Existing setups
      </h2>
      <InlineError message={error} />
      {list && list.length === 0 && <p className="note">No existing setup was found on this PC.</p>}
      {list && list.length > 0 && (
        <ul className="list">
          {list.map((c) => {
            const status = IMPORT_STATUS[c.status];
            const room = hasRoomFor(c);
            return (
              <li key={c.id}>
                <div className="grow">
                  <p className="title path-title" title={c.path}>
                    {c.path}
                  </p>
                  <p className="sub">
                    {plural(c.series, "series", "series")}, {formatCount(c.translatedPages)} translated{" "}
                    {c.translatedPages === 1 ? "page" : "pages"}, {formatSize(c.bytes)}
                    {status ? ` · ${status}` : ""}
                  </p>
                  {!room && <p className="sub">{sizeLine(c)}</p>}
                </div>
                <button type="button" className="btn" disabled={!room || busy !== null} onClick={() => void bring(c)}>
                  Bring it over <span className="sr">— {c.path}</span>
                </button>
              </li>
            );
          })}
        </ul>
      )}
      <div className="btn-row import-folder">
        <button type="button" className="btn" disabled={busy !== null} onClick={() => void chooseFolder()}>
          Choose a folder…
        </button>
      </div>
      <InlineError message={folderError} />
    </section>
  );
  return { button, section };
}

function Row({ children }: { children: ReactNode }) {
  return <li>{children}</li>;
}

function SelectRow<T extends string>(props: {
  label: string;
  sub?: string;
  value: T;
  options: [T, string][];
  error?: string;
  onChange: (v: T) => void;
}) {
  const id = useId();
  return (
    <Row>
      <div className="grow">
        <label className="title" htmlFor={id}>
          {props.label}
        </label>
        {props.sub && <p className="sub">{props.sub}</p>}
        <InlineError id={`${id}-err`} message={props.error} />
      </div>
      <div className="ctl">
        <select
          id={id}
          value={props.value}
          aria-describedby={props.error ? `${id}-err` : undefined}
          onChange={(e) => props.onChange(e.target.value as T)}
        >
          {props.options.map(([v, l]) => (
            <option key={v} value={v}>
              {l}
            </option>
          ))}
        </select>
      </div>
    </Row>
  );
}

function SwitchRow(props: { label: string; checked: boolean; error?: string; onChange: (v: boolean) => void }) {
  const id = useId();
  return (
    <Row>
      <div className="grow">
        <label htmlFor={id}>{props.label}</label>
        <InlineError id={`${id}-err`} message={props.error} />
      </div>
      <div className="ctl">
        <input
          type="checkbox"
          role="switch"
          id={id}
          checked={props.checked}
          aria-checked={props.checked}
          aria-describedby={props.error ? `${id}-err` : undefined}
          onChange={(e) => props.onChange(e.target.checked)}
        />
      </div>
    </Row>
  );
}

/** Number field that saves on Enter or when focus leaves, not on every keystroke. */
function NumberRow(props: {
  label: string;
  prefix?: string;
  value: number;
  error?: string;
  onCommit: (v: number) => void;
}) {
  const id = useId();
  const [text, setText] = useState(String(props.value));
  useEffect(() => setText(String(props.value)), [props.value, props.error]);
  const commit = () => {
    const n = Number(text);
    if (text.trim() === "" || !Number.isInteger(n)) {
      setText(String(props.value));
      return;
    }
    if (n !== props.value) props.onCommit(n);
  };
  return (
    <Row>
      <div className="grow">
        <label htmlFor={id}>{props.label}</label>
        <InlineError id={`${id}-err`} message={props.error} />
      </div>
      <div className="ctl">
        {props.prefix && (
          <span className="prefix" aria-hidden="true">
            {props.prefix}
          </span>
        )}
        <input
          type="number"
          id={id}
          inputMode="numeric"
          min={1024}
          max={65535}
          value={text}
          aria-invalid={props.error ? true : undefined}
          aria-describedby={props.error ? `${id}-err` : undefined}
          onChange={(e) => setText(e.target.value)}
          onBlur={commit}
          onKeyDown={(e) => {
            if (e.key === "Enter") commit();
            if (e.key === "Escape") setText(String(props.value));
          }}
        />
      </div>
    </Row>
  );
}

/** Slider that saves shortly after the last change. */
function RangeRow(props: { label: string; value: number; error?: string; onCommit: (v: number) => void }) {
  const id = useId();
  const [v, setV] = useState(props.value);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  useEffect(() => setV(props.value), [props.value, props.error]);
  useEffect(() => () => clearTimeout(timer.current), []);
  return (
    <Row>
      <div className="grow">
        <label htmlFor={id}>{props.label}</label>
        <InlineError id={`${id}-err`} message={props.error} />
      </div>
      <div className="ctl">
        <span className="range-labels" aria-hidden="true">
          Lower
        </span>
        <input
          type="range"
          id={id}
          min={0}
          max={100}
          value={v}
          aria-describedby={props.error ? `${id}-err` : undefined}
          onChange={(e) => {
            const n = Number(e.target.value);
            setV(n);
            clearTimeout(timer.current);
            timer.current = setTimeout(() => n !== props.value && props.onCommit(n), 400);
          }}
        />
        <span className="range-labels" aria-hidden="true">
          Higher
        </span>
      </div>
    </Row>
  );
}
