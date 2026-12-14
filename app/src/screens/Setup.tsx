import { useEffect, useState } from "react";
import { useApi } from "../api";
import { toAppError } from "../api/client";
import type { RuntimeStatus, SetupState, SetupStep } from "../api/types";
import { DetailsToggle, InlineError, ProgressBar } from "../components/common";
import { CheckMark, DoingMark, TodoMark, WarnMark } from "../components/Icons";
import { formatSizeOf, formatCount } from "../lib/format";

const NEEDS_DOCKER = new Set(["runtimeMissing", "runtimeUnusable"]);

export function SetupScreen({ setup: fromOverview, runtime }: { setup: SetupState; runtime: RuntimeStatus }) {
  const api = useApi();
  const [setup, setSetup] = useState(fromOverview);
  // Lives here so it survives the brief progress screen shown while a retry runs.
  const checked = useCheckedAgain();

  // The overview copy is kept current by events; also read it directly once so a
  // change between the first load and subscribing is not missed.
  useEffect(() => setSetup(fromOverview), [fromOverview]);
  useEffect(() => {
    let live = true;
    api.getSetupState().then(
      (s) => live && setSetup(s),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [api]);

  if (setup.phase === "failed" && setup.error && NEEDS_DOCKER.has(setup.error.code)) {
    return <NeedsDocker setup={setup} runtime={runtime} checked={checked} />;
  }
  if (setup.phase === "failed") {
    return <SetupFailed setup={setup} runtime={runtime} checked={checked} />;
  }
  return <SetupProgress setup={setup} />;
}

function stepSub(step: SetupStep): string | undefined {
  if (step.detail) return step.detail;
  if (step.progress?.unit === "bytes") return formatSizeOf(step.progress.done, step.progress.total);
  if (step.progress) return `${formatCount(step.progress.done)} of ${formatCount(step.progress.total)}`;
  return undefined;
}

function StepMark({ state }: { state: SetupStep["state"] }) {
  if (state === "done") return <CheckMark className="mark" />;
  if (state === "running") return <DoingMark className="mark" />;
  if (state === "failed") return <WarnMark className="mark warn" />;
  return <TodoMark className="mark" />;
}

const STATE_TEXT: Record<SetupStep["state"], string> = {
  done: "Done",
  running: "In progress",
  pending: "Not started",
  failed: "Didn't finish",
};

export function StepList({ steps }: { steps: SetupStep[] }) {
  return (
    <ol className="steps">
      {steps.map((step) => {
        const sub = stepSub(step);
        return (
          <li key={step.id} className={step.state === "pending" ? "pending" : undefined}>
            <StepMark state={step.state} />
            <div>
              <p className="title label">{step.label}</p>
              {sub && <p className="sub">{sub}</p>}
              {step.state === "running" && step.progress && (
                <ProgressBar
                  label={step.label}
                  done={step.progress.done}
                  total={step.progress.total}
                  text={sub ?? ""}
                />
              )}
              <span className="sr">{STATE_TEXT[step.state]}</span>
            </div>
          </li>
        );
      })}
    </ol>
  );
}

function SetupProgress({ setup }: { setup: SetupState }) {
  return (
    <div className="solo">
      <section className="solo-body" aria-labelledby="setup-title">
        <h1 className="solo-title" id="setup-title">
          Setting up Biboo
        </h1>
        <StepList steps={setup.steps} />
        <p className="note">This only happens once. You can close this window; setup continues in the background.</p>
      </section>
    </div>
  );
}

function useAction() {
  const [pending, setPending] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const run = async (name: string, fn: () => Promise<unknown>) => {
    setPending(name);
    setError(null);
    try {
      await fn();
      return true;
    } catch (e) {
      setError(toAppError(e).message);
      return false;
    } finally {
      setPending(null);
    }
  };
  return { pending, error, run };
}

function RuntimeDetails({ runtime, extra }: { runtime: RuntimeStatus; extra?: string }) {
  const lines = runtime.checks.map((c, i) => `${i === 0 ? "Checked: " : ""}${c.name} — ${c.result}.`);
  if (extra) lines.push(extra);
  lines.push(`Log: ${runtime.logPath}`);
  return <DetailsToggle>{lines.join("\n")}</DetailsToggle>;
}

/** After "Try again" lands back on the same error, say that it did check. */
type Checked = ReturnType<typeof useCheckedAgain>;

function useCheckedAgain() {
  const [checkedAt, setCheckedAt] = useState<Date | null>(null);
  return {
    note: checkedAt
      ? `Checked again at ${checkedAt.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })}.`
      : null,
    mark: () => setCheckedAt(new Date()),
  };
}

function NeedsDocker({ setup, runtime, checked }: { setup: SetupState; runtime: RuntimeStatus; checked: Checked }) {
  const api = useApi();
  const { pending, error, run } = useAction();
  const missing = setup.error?.code === "runtimeMissing";

  return (
    <div className="solo">
      <section className="solo-body" aria-labelledby="docker-title">
        <h1 className="solo-title" id="docker-title">
          Biboo needs Docker to run
        </h1>
        {missing ? (
          <p>
            Biboo uses Docker to run its translator, and it isn't installed on this PC. Install Docker Desktop, then
            click Try again.
          </p>
        ) : (
          <p>{setup.error?.message} Fix that, then click Try again.</p>
        )}
        <div className="btn-row actions">
          <button
            type="button"
            className="btn primary"
            disabled={pending !== null}
            onClick={() => void run("download", () => api.openDockerDownload())}
          >
            Get Docker Desktop
          </button>
          <button
            type="button"
            className="btn"
            disabled={pending !== null}
            onClick={() => void run("retry", () => api.retrySetup()).then((ok) => ok && checked.mark())}
          >
            {pending === "retry" ? "Checking…" : "Try again"}
          </button>
        </div>
        <InlineError message={error} />
        <p className="note" role="status">
          {pending === null ? checked.note : null}
        </p>
        <RuntimeDetails runtime={runtime} extra={setup.error?.detail} />
      </section>
    </div>
  );
}

function SetupFailed({ setup, runtime, checked }: { setup: SetupState; runtime: RuntimeStatus; checked: Checked }) {
  const api = useApi();
  const { pending, error, run } = useAction();
  const stopped = setup.error?.code === "runtimeStopped";

  return (
    <div className="solo">
      <section className="solo-body" aria-labelledby="failed-title">
        <h1 className="solo-title" id="failed-title">
          Setup couldn't finish
        </h1>
        <p>{setup.error?.message ?? "Something went wrong during setup."}</p>
        <StepList steps={setup.steps} />
        <div className="btn-row actions">
          {stopped && (
            <button
              type="button"
              className="btn primary"
              disabled={pending !== null}
              onClick={() => void run("start", () => api.startRuntime())}
            >
              {pending === "start" ? "Starting Docker…" : "Start Docker"}
            </button>
          )}
          <button
            type="button"
            className={stopped ? "btn" : "btn primary"}
            disabled={pending !== null}
            onClick={() => void run("retry", () => api.retrySetup()).then((ok) => ok && checked.mark())}
          >
            {pending === "retry" ? "Trying again…" : "Try again"}
          </button>
        </div>
        <InlineError message={error} />
        <p className="note" role="status">
          {pending === null ? checked.note : null}
        </p>
        <RuntimeDetails runtime={runtime} extra={setup.error?.detail} />
      </section>
    </div>
  );
}
