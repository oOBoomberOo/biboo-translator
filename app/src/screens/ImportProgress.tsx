import { useState, type ReactNode } from "react";
import { useApi } from "../api";
import { toAppError } from "../api/client";
import type { ImportProgress } from "../api/types";
import { DetailsToggle, InlineError, ProgressBar } from "../components/common";
import { CheckMark, DoingMark, TodoMark, WarnMark } from "../components/Icons";
import { chapters, formatSizeOf } from "../lib/format";

export function blankChaptersLine(p: ImportProgress): string {
  const found = p.blankChaptersFound;
  if (p.state === "copying" || p.state === "idle") return "Checking for blank pages";
  if (!found.length) return p.state === "done" ? "Checking for blank pages — none found" : "Checking for blank pages";
  const list = found.map((b) => `${b.series}, ${b.chapter}`).join("; ");
  return `Checking for blank pages — found ${chapters(found.length)} to translate again (${list})`;
}

/** What happened to the setup the library was copied from. */
export function oldSetupLine(p: ImportProgress, path?: string | null): string {
  if (!p.oldSetupStopped) return "Your existing setup was not changed.";
  // The backend's folder wins; the one the window remembered covers backends that don't send it.
  path = p.oldSetupPath || path;
  return `Your old setup was stopped. ${path ? `Its files are still in ${path}.` : "Its files were kept."}`;
}

export function ImportProgressScreen({
  progress: p,
  oldSetupPath,
  onDone,
}: {
  progress: ImportProgress;
  /** Folder of the setup being brought over, when known. */
  oldSetupPath?: string | null;
  onDone: () => void;
}) {
  const api = useApi();
  const [error, setError] = useState<string | null>(null);
  const copyText = formatSizeOf(p.copiedBytes, p.totalBytes);
  const copyDone =
    p.state === "verifying"
      ? "running"
      : p.state === "repairing" || p.state === "done"
        ? "done"
        : p.state === "failed"
          ? "failed"
          : "running";
  const checkState =
    p.state === "repairing" || p.state === "verifying" ? "running" : p.state === "done" ? "done" : "pending";

  if (p.state === "done") {
    return (
      <div className="solo">
        <section className="solo-body" aria-labelledby="imp-done">
          <h1 className="solo-title" id="imp-done">
            Your library is here
          </h1>
          <ol className="steps">
            <Step state="done" title={`Copied your library — ${formatSizeOf(p.totalBytes, p.totalBytes)}`} />
            <Step state="done" title={blankChaptersLine(p)} />
          </ol>
          <p className="note">{oldSetupLine(p, oldSetupPath)}</p>
          <button type="button" className="btn primary" onClick={onDone} autoFocus>
            Continue
          </button>
        </section>
      </div>
    );
  }

  if (p.state === "failed") {
    return (
      <div className="solo">
        <section className="solo-body" aria-labelledby="imp-failed">
          <h1 className="solo-title" id="imp-failed">
            Your library couldn't be brought over
          </h1>
          <p>{p.error?.message ?? "Copying stopped before it finished."} Your existing setup was not changed.</p>
          <div className="btn-row actions">
            <button type="button" className="btn primary" onClick={onDone}>
              Close
            </button>
            <button
              type="button"
              className="btn"
              onClick={() => api.openLogFolder().catch((e) => setError(toAppError(e).message))}
            >
              Open log folder
            </button>
          </div>
          <InlineError message={error} />
          {p.error?.detail && <DetailsToggle>{p.error.detail}</DetailsToggle>}
        </section>
      </div>
    );
  }

  return (
    <div className="solo">
      <section className="solo-body" aria-labelledby="imp-busy">
        <h1 className="solo-title" id="imp-busy">
          Bringing over your library
        </h1>
        <ol className="steps">
          <Step
            state={copyDone}
            title={`Copying your library — ${copyText}`}
            sub={p.state === "verifying" ? "Checking the copied files" : undefined}
          >
            {p.state === "copying" && (
              <ProgressBar label="Copying your library" done={p.copiedBytes} total={p.totalBytes} text={copyText} />
            )}
          </Step>
          <Step state={checkState} title={blankChaptersLine(p)} />
        </ol>
        <p className="note">You can close this window; copying continues in the background.</p>
      </section>
    </div>
  );
}

function Step(props: {
  state: "done" | "running" | "pending" | "failed";
  title: string;
  sub?: string;
  children?: ReactNode;
}) {
  const Mark =
    props.state === "done"
      ? CheckMark
      : props.state === "running"
        ? DoingMark
        : props.state === "failed"
          ? WarnMark
          : TodoMark;
  return (
    <li className={props.state === "pending" ? "pending" : undefined}>
      <Mark className={props.state === "failed" ? "mark warn" : "mark"} />
      <div>
        <p className="title label">{props.title}</p>
        {props.sub && <p className="sub">{props.sub}</p>}
        {props.children}
      </div>
    </li>
  );
}
