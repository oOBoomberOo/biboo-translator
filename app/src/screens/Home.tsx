import { useId, useState } from "react";
import { useApi } from "../api";
import { toAppError } from "../api/client";
import type { Overview, Problem, RecentGroup } from "../api/types";
import type { Page, SeriesQuery } from "../App";
import { Cover, InlineError, ProgressBar } from "../components/common";
import { useContextMenu, type MenuItem } from "../components/ContextMenu";
import { WarnMark } from "../components/Icons";
import { SaveErrorReport } from "../components/SaveErrorReport";
import { chapterRangeLabel, chapters, formatWhen, problemLabel } from "../lib/format";

interface Props {
  overview: Overview;
  goTo: (to: Page, patch?: Partial<SeriesQuery>) => void;
}

export function HomeScreen({ overview, goTo }: Props) {
  const api = useApi();
  const [error, setError] = useState<string | null>(null);
  const [pending, setPending] = useState<string | null>(null);
  const menu = useContextMenu();

  const run = async (name: string, fn: () => Promise<void>) => {
    setPending(name);
    setError(null);
    try {
      await fn();
    } catch (e) {
      setError(toAppError(e).message);
    } finally {
      setPending(null);
    }
  };

  const { now, upNext, problems, recent } = overview;

  return (
    <div className="pane">
      <h1 className="sr">Home</h1>
      <StatusBlock overview={overview} pending={pending} run={run} openSettings={() => goTo("settings")} />
      <InlineError message={error} />

      {upNext.chapters > 0 && (
        <section aria-labelledby="upnext-h">
          <div className="section-head">
            <h2 className="section" id="upnext-h">
              Up next
            </h2>
            <button
              type="button"
              className="btn link"
              onClick={() => goTo("series", { filter: "waiting", search: "" })}
            >
              See all <span className="sr">waiting series</span>
            </button>
          </div>
          <p className="summary">
            {now.state === "pausedRuntime"
              ? `${chapters(upNext.chapters)} waiting — paused until Docker is running`
              : now.state === "paused"
                ? `${chapters(upNext.chapters)} waiting — translation is paused`
                : `${chapters(upNext.chapters)} waiting in ${upNext.series} series`}
          </p>
          <ul className="list compact">
            {upNext.next.slice(0, 3).map((n) => (
              <li key={`${n.seriesId}-${n.chapter}`}>
                <Cover url={n.coverUrl} className="thumb" />
                <div className="grow">
                  <p className="title">
                    {n.series} — {n.chapter}
                  </p>
                  {n.moreInSeries > 0 && <p className="sub">and {n.moreInSeries} more</p>}
                </div>
              </li>
            ))}
          </ul>
        </section>
      )}

      {problems.length > 0 && (
        <section aria-labelledby="problems-h">
          <div className="section-head">
            <h2 className="section" id="problems-h">
              Problems
            </h2>
          </div>
          <ul className="list compact">
            {problems.map((p) => (
              <ProblemRow
                key={p.id}
                problem={p}
                onRetry={() => run(`retry-${p.id}`, () => api.retryProblem(p.id))}
                onOpenSettings={() => goTo("settings")}
                busy={pending === `retry-${p.id}`}
              />
            ))}
          </ul>
        </section>
      )}

      <section aria-labelledby="recent-h">
        <div className="section-head">
          <h2 className="section" id="recent-h">
            Recently translated
          </h2>
          {recent.length > 0 && (
            <button
              type="button"
              className="btn link"
              onClick={() => goTo("series", { filter: "all", sort: "recentlyUpdated", search: "" })}
            >
              See all <span className="sr">series</span>
            </button>
          )}
        </div>
        {recent.length === 0 ? (
          <p className="summary note">Chapters show up here after they're translated.</p>
        ) : (
          <ul className="list compact">
            {recent.slice(0, 5).map((r) => (
              <RecentRow
                key={`${r.seriesId}-${r.chapterIds.join(",")}`}
                group={r}
                onAgain={() => api.retranslate(r.seriesId, r.chapterIds)}
                onOpen={() => void api.openSeriesInReader(r.seriesId).catch(() => undefined)}
                menu={menu}
              />
            ))}
          </ul>
        )}
      </section>
      {menu.node}
    </div>
  );
}

function StatusBlock({
  overview,
  pending,
  run,
  openSettings,
}: {
  overview: Overview;
  pending: string | null;
  run: (name: string, fn: () => Promise<void>) => Promise<void>;
  openSettings: () => void;
}) {
  const api = useApi();
  const { now, runtime } = overview;
  const openReader = (
    <button
      type="button"
      className="btn primary"
      disabled={pending === "reader"}
      onClick={() => void run("reader", () => api.openReader())}
    >
      Open reader
    </button>
  );

  if (now.state === "pausedRuntime") {
    const starting = runtime.state === "starting" || pending === "runtime";
    return (
      <section className="status attention" aria-label="Now">
        <span className="icon">
          <WarnMark />
        </span>
        <div className="text">
          <p className="status-line">
            {starting ? "Starting Docker…" : "Docker isn't running, so translation is paused"}
          </p>
        </div>
        <button
          type="button"
          className="btn primary"
          disabled={starting}
          onClick={() => void run("runtime", () => api.startRuntime())}
        >
          Start Docker
        </button>
      </section>
    );
  }

  if (now.state === "error" && now.fixInSettings) {
    // A setting is wrong (the user's own Suwayomi folders): Repair setup wouldn't change it.
    return (
      <section className="status attention" aria-label="Now">
        <span className="icon">
          <WarnMark />
        </span>
        <div className="text">
          <p className="status-line">{now.message}</p>
        </div>
        <button
          type="button"
          className="btn"
          disabled={pending === "check"}
          onClick={() => void run("check", () => api.retryProblem("reader:folders"))}
        >
          {pending === "check" ? "Checking…" : "Check again"}
        </button>
        <button type="button" className="btn primary" onClick={openSettings}>
          Open Settings
        </button>
      </section>
    );
  }

  if (now.state === "error") {
    return (
      <section className="status attention" aria-label="Now">
        <span className="icon">
          <WarnMark />
        </span>
        <div className="text">
          <p className="status-line">{now.message || "Translation stopped because something went wrong"}</p>
        </div>
        <button
          type="button"
          className="btn primary"
          disabled={pending === "repair"}
          onClick={() => void run("repair", () => api.repairSetup())}
        >
          {pending === "repair" ? "Repairing…" : "Repair setup"}
        </button>
      </section>
    );
  }

  if (now.state === "paused") {
    const c = now.current;
    return (
      <section className="status" aria-label="Now">
        <div className="text">
          <p className="status-line">Translation is paused</p>
          {c && (
            <p className="sub status-sub">
              Stopped at {c.series} — {c.chapter}, page {c.page} of {c.pages}
            </p>
          )}
        </div>
        <button
          type="button"
          className="btn"
          disabled={pending === "resume"}
          onClick={() => void run("resume", () => api.resumeTranslation())}
        >
          Resume translation
        </button>
        {openReader}
      </section>
    );
  }

  if (now.state === "translating" && now.current) {
    const c = now.current;
    return (
      <section className="status" aria-label="Now">
        <div className="text">
          <p className="status-line">
            Translating {c.series} — {c.chapter}, page {c.page} of {c.pages}
          </p>
          <ProgressBar label="Chapter progress" done={c.page} total={c.pages} text={`Page ${c.page} of ${c.pages}`} />
        </div>
        {openReader}
      </section>
    );
  }

  return (
    <section className="status" aria-label="Now">
      <div className="text">
        <p className="status-line">
          {now.state === "translating"
            ? "Translating"
            : overview.problems.length > 0
              ? `Nothing is translating right now. ${overview.problems.length === 1 ? "1 chapter needs" : `${overview.problems.length} chapters need`} attention.`
              : "Up to date. New chapters will be translated automatically."}
        </p>
      </div>
      {openReader}
    </section>
  );
}

function ProblemRow({
  problem: p,
  onRetry,
  onOpenSettings,
  busy,
}: {
  problem: Problem;
  onRetry: () => void;
  onOpenSettings: () => void;
  busy: boolean;
}) {
  const [open, setOpen] = useState(false);
  const id = useId();
  const label = problemLabel(p.series, p.message);
  return (
    <li>
      <Cover url={p.coverUrl} className="thumb" />
      <div className="grow">
        <p className="title">{label}</p>
        <div className="problem-details" id={id} hidden={!open}>
          <p>{p.detail}</p>
          {open && <SaveErrorReport />}
        </div>
      </div>
      {p.fixInSettings && (
        <button type="button" className="btn" onClick={onOpenSettings}>
          Open Settings <span className="sr">— {label}</span>
        </button>
      )}
      <button type="button" className="btn" disabled={busy} onClick={onRetry}>
        {p.fixInSettings ? "Check again" : "Try again"} <span className="sr">— {label}</span>
      </button>
      <button
        type="button"
        className="btn subtle"
        aria-expanded={open}
        aria-controls={id}
        onClick={() => setOpen(!open)}
      >
        Details <span className="sr">— {label}</span>
      </button>
    </li>
  );
}

function RecentRow({
  group: r,
  onAgain,
  onOpen,
  menu,
}: {
  group: RecentGroup;
  onAgain: () => Promise<void>;
  onOpen: () => void;
  menu: ReturnType<typeof useContextMenu>;
}) {
  const [state, setState] = useState<"idle" | "busy" | "queued">("idle");
  const [error, setError] = useState<string | null>(null);
  const label = `${r.series} — ${chapterRangeLabel(r.chapters, r.chapterIds.length)}`;
  const again = async () => {
    if (state !== "idle") return;
    setState("busy");
    setError(null);
    try {
      await onAgain();
      setState("queued");
    } catch (e) {
      setError(toAppError(e).message);
      setState("idle");
    }
  };
  const items = (): MenuItem[] => [
    { label: "Open in reader", onSelect: onOpen },
    ...(state === "idle" ? [{ label: "Translate again", onSelect: () => void again() }] : []),
  ];
  return (
    <li {...menu.bind(items)}>
      <div className="grow">
        <p className="title">{label}</p>
        <InlineError message={error} />
      </div>
      <span className="sub when">{formatWhen(r.finishedAt)}</span>
      {state === "queued" ? (
        <span className="sub queued" role="status">
          Added to Up next
        </span>
      ) : (
        <button type="button" className="btn subtle" disabled={state === "busy"} onClick={() => void again()}>
          Translate again <span className="sr">— {label}</span>
        </button>
      )}
    </li>
  );
}
