import { useEffect, useId, useState } from "react";
import { useApi } from "../api";
import { toAppError } from "../api/client";
import type { DetectedReader, ExternalReader, ReaderLocation, Settings } from "../api/types";
import { InlineError } from "../components/common";

type Mode = Settings["advanced"]["readerMode"];

const MODES: [Mode, string][] = [
  ["managed", "Biboo's own (default)"],
  ["external", "My own Suwayomi"],
];

type FieldName = "url" | "username" | "password" | "downloads" | "local";
const FIELD_PREFIX = "advanced.externalReader.";

/** The form as typed; the password is only sent when the user typed one. */
interface Form {
  url: string;
  username: string;
  password: string;
  downloads: ReaderLocation;
  local: ReaderLocation;
}

function formOf(s: Settings): Form {
  const e = s.advanced.externalReader;
  return { url: e.url, username: e.username, password: "", downloads: e.downloads, local: e.local };
}

function patchOf(form: Form): Partial<ExternalReader> {
  const p: Partial<ExternalReader> = {
    url: form.url.trim(),
    username: form.username.trim(),
    downloads: form.downloads,
    local: form.local,
  };
  if (form.password !== "") p.password = form.password;
  return p;
}

/**
 * "Suwayomi" in Settings: Biboo's own reader, or the user's own Suwayomi given by its address,
 * an optional login and its two folders. Switching to the user's Suwayomi is saved as a whole
 * with "Use this Suwayomi"; switching back is saved at once.
 */
export function OwnSuwayomiSection({ settings, onSaved }: { settings: Settings; onSaved: (s: Settings) => void }) {
  const api = useApi();
  const savedMode = settings.advanced.readerMode;
  const [mode, setMode] = useState<Mode>(savedMode);
  const [form, setForm] = useState<Form>(() => formOf(settings));
  const [errors, setErrors] = useState<Partial<Record<FieldName, string>>>({});
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<"detect" | "save" | "mode" | null>(null);
  const [detected, setDetected] = useState<DetectedReader | null>(null);
  const [note, setNote] = useState<string | null>(null);

  useEffect(() => setMode(settings.advanced.readerMode), [settings.advanced.readerMode]);

  const fail = (e: unknown) => {
    const err = toAppError(e);
    const field = err.field?.startsWith(FIELD_PREFIX) ? (err.field.slice(FIELD_PREFIX.length) as FieldName) : null;
    if (field) setErrors({ [field]: err.message });
    else setError([err.message, err.detail].filter(Boolean).join(" "));
  };

  const reset = () => {
    setErrors({});
    setError(null);
    setNote(null);
  };

  const changeMode = async (next: Mode) => {
    reset();
    setMode(next);
    if (next === "managed" && savedMode === "external") {
      setBusy("mode");
      try {
        onSaved(await api.updateSettings({ advanced: { readerMode: "managed" } }));
        setNote("Biboo uses its own Suwayomi again.");
      } catch (e) {
        setMode(savedMode);
        fail(e);
      } finally {
        setBusy(null);
      }
    }
  };

  const detect = async () => {
    reset();
    setBusy("detect");
    try {
      const d = await api.detectExternalReader({ ...form, password: form.password });
      setDetected(d);
      setForm((f) => ({
        ...f,
        url: d.url,
        downloads: d.downloads ?? f.downloads,
        local: d.local ?? f.local,
      }));
    } catch (e) {
      setDetected(null);
      fail(e);
    } finally {
      setBusy(null);
    }
  };

  const use = async () => {
    reset();
    setBusy("save");
    try {
      const next = await api.updateSettings({
        advanced: { readerMode: "external", externalReader: patchOf(form) },
      });
      onSaved(next);
      setForm(formOf(next));
      setNote("Saved. Biboo is switching to your Suwayomi; problems, if any, show on Home.");
    } catch (e) {
      fail(e);
    } finally {
      setBusy(null);
    }
  };

  const id = useId();
  const passwordSet = settings.externalReaderPasswordSet;
  return (
    <section className="own-suwayomi" aria-labelledby={`${id}-h`}>
      <h2 className="section" id={`${id}-h`}>
        Suwayomi
      </h2>
      <ul className="list settings">
        <li>
          <div className="grow">
            <label className="title" htmlFor={`${id}-mode`}>
              Which Suwayomi Biboo uses
            </label>
            <p className="sub">
              {mode === "external"
                ? "Biboo works with your Suwayomi as it is. It never starts, stops or updates it."
                : "Biboo runs its own Suwayomi for you."}
            </p>
          </div>
          <div className="ctl">
            <select
              id={`${id}-mode`}
              value={mode}
              disabled={busy !== null}
              onChange={(e) => void changeMode(e.target.value as Mode)}
            >
              {MODES.map(([v, l]) => (
                <option key={v} value={v}>
                  {l}
                </option>
              ))}
            </select>
          </div>
        </li>
        {mode === "external" && (
          <>
            <TextRow
              label="Address"
              sub="The address you open Suwayomi with on this PC."
              value={form.url}
              placeholder="http://localhost:4567"
              error={errors.url}
              onChange={(url) => setForm({ ...form, url })}
            />
            <TextRow
              label="Username"
              sub="Leave empty when your Suwayomi has no login."
              value={form.username}
              autoComplete="off"
              error={errors.username}
              onChange={(username) => setForm({ ...form, username })}
            />
            <TextRow
              label="Password"
              type="password"
              value={form.password}
              placeholder={passwordSet ? "Saved — type to change" : ""}
              autoComplete="new-password"
              error={errors.password}
              onChange={(password) => setForm({ ...form, password })}
            />
            <li>
              <div className="grow">
                <p className="title">Folders</p>
                <p className="sub" role="status">
                  {detected
                    ? [
                        detected.foundBy,
                        detected.version ? `Suwayomi ${detected.version}.` : "",
                        detected.downloadsAsCbz
                          ? "It downloads chapters as CBZ files; Biboo translates those too."
                          : "",
                      ]
                        .filter(Boolean)
                        .join(" ")
                    : "Biboo can look them up from the address and login above."}
                </p>
              </div>
              <div className="ctl">
                <button
                  type="button"
                  className="btn"
                  disabled={busy !== null || form.url.trim() === ""}
                  onClick={() => void detect()}
                >
                  {busy === "detect" ? "Looking…" : "Find folders"}
                </button>
              </div>
            </li>
            <LocationRow
              label="Downloads folder"
              sub="Where Suwayomi saves downloaded chapters (the folder that holds “mangas”)."
              value={form.downloads}
              error={errors.downloads}
              onChange={(downloads) => setForm({ ...form, downloads })}
            />
            <LocationRow
              label="Local source folder"
              sub="Where Suwayomi reads local manga. Biboo saves translated chapters here."
              value={form.local}
              error={errors.local}
              onChange={(local) => setForm({ ...form, local })}
            />
          </>
        )}
      </ul>
      {mode === "external" && (
        <div className="btn-row">
          <button type="button" className="btn primary" disabled={busy !== null} onClick={() => void use()}>
            {busy === "save" ? "Saving…" : savedMode === "external" ? "Save changes" : "Use this Suwayomi"}
          </button>
        </div>
      )}
      <InlineError message={error} />
      <p className="note action-note" role="status">
        {note}
      </p>
    </section>
  );
}

function TextRow(props: {
  label: string;
  sub?: string;
  value: string;
  type?: "text" | "password";
  placeholder?: string;
  autoComplete?: string;
  error?: string;
  onChange: (v: string) => void;
}) {
  const id = useId();
  return (
    <li>
      <div className="grow">
        <label className="title" htmlFor={id}>
          {props.label}
        </label>
        {props.sub && <p className="sub">{props.sub}</p>}
        <InlineError id={`${id}-err`} message={props.error} />
      </div>
      <div className="ctl">
        <input
          id={id}
          className="text"
          type={props.type ?? "text"}
          value={props.value}
          placeholder={props.placeholder}
          autoComplete={props.autoComplete}
          spellCheck={false}
          aria-invalid={props.error ? true : undefined}
          aria-describedby={props.error ? `${id}-err` : undefined}
          onChange={(e) => props.onChange(e.target.value)}
        />
      </div>
    </li>
  );
}

/** A folder on this PC (typed or picked), or a folder inside a Docker volume. */
function LocationRow(props: {
  label: string;
  sub: string;
  value: ReaderLocation;
  error?: string;
  onChange: (v: ReaderLocation) => void;
}) {
  const api = useApi();
  const id = useId();
  const v = props.value;
  const [pickError, setPickError] = useState<string | null>(null);
  const pick = async () => {
    setPickError(null);
    try {
      const p = await api.chooseFolder("suwayomi");
      if (p) props.onChange({ ...v, kind: "folder", path: p });
    } catch (e) {
      setPickError(toAppError(e).message);
    }
  };
  return (
    <li className="location-row">
      <div className="grow">
        <p className="title" id={`${id}-l`}>
          {props.label}
        </p>
        <p className="sub">{props.sub}</p>
        <InlineError id={`${id}-err`} message={props.error ?? pickError} />
      </div>
      <div className="ctl location" role="group" aria-labelledby={`${id}-l`}>
        <select
          aria-label={`${props.label}: kind`}
          value={v.kind}
          onChange={(e) => props.onChange({ ...v, kind: e.target.value as ReaderLocation["kind"] })}
        >
          <option value="folder">Folder on this PC</option>
          <option value="volume">Docker volume</option>
        </select>
        {v.kind === "folder" ? (
          <>
            <input
              className="text"
              aria-label={`${props.label}: path`}
              value={v.path}
              spellCheck={false}
              aria-invalid={props.error ? true : undefined}
              onChange={(e) => props.onChange({ ...v, path: e.target.value })}
            />
            <button type="button" className="btn" onClick={() => void pick()}>
              Choose… <span className="sr">{props.label}</span>
            </button>
          </>
        ) : (
          <>
            <input
              className="text short"
              aria-label={`${props.label}: volume name`}
              placeholder="Volume"
              value={v.volume}
              spellCheck={false}
              aria-invalid={props.error ? true : undefined}
              onChange={(e) => props.onChange({ ...v, volume: e.target.value })}
            />
            <input
              className="text short"
              aria-label={`${props.label}: folder inside the volume`}
              placeholder="Folder inside"
              value={v.subpath}
              spellCheck={false}
              onChange={(e) => props.onChange({ ...v, subpath: e.target.value })}
            />
          </>
        )}
      </div>
    </li>
  );
}
