import { useEffect, useState } from "react";
import { useApi } from "../api";
import { toAppError } from "../api/client";
import type { RuntimeStatus, SetupState, SetupStep } from "../api/types";
import { DetailsToggle, InlineError, ProgressBar } from "../components/common";
import { CheckMark, DoingMark, TodoMark, WarnMark } from "../components/Icons";
import { SaveErrorReport } from "../components/SaveErrorReport";
import { formatSizeOf, formatCount } from "../lib/format";

/**
 * Shown whenever Biboo is not ready. The installer does all setup, so this is either a repair
 * in progress or the reason Biboo can't run.
 */
export function SetupScreen({ setup: fromOverview, runtime }: { setup: SetupState; runtime: RuntimeStatus }) {
  const api = useApi();
  const [setup, setSetup] = useState(fromOverview);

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

  if (setup.phase === "failed") return <NotReady setup={setup} runtime={runtime} />;
  return <RepairProgress setup={setup} />;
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

function StepList({ steps }: { steps: SetupStep[] }) {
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

function RepairProgress({ setup }: { setup: SetupState }) {
  return (
    <div className="solo">
      <section className="solo-body" aria-labelledby="repair-title">
        <h1 className="solo-title" id="repair-title">
          Repairing Biboo
        </h1>
        <StepList steps={setup.steps} />
      </section>
    </div>
  );
}

/** Biboo can't run: never set up on this PC (the installer fixes that), or a repair that didn't finish. */
function NotReady({ setup, runtime }: { setup: SetupState; runtime: RuntimeStatus }) {
  const api = useApi();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Only the installer can set Biboo up, so there is nothing to offer here in that case.
  const notSetUp = setup.error?.code === "notSetUp";

  const repair = async () => {
    setPending(true);
    setError(null);
    try {
      await api.repairSetup();
    } catch (e) {
      setError(toAppError(e).message);
    } finally {
      setPending(false);
    }
  };

  const details = runtime.checks.map((c, i) => `${i === 0 ? "Checked: " : ""}${c.name} — ${c.result}.`);
  if (setup.error?.detail) details.push(setup.error.detail);
  details.push(`Log: ${runtime.logPath}`);

  return (
    <div className="solo">
      <section className="solo-body" aria-labelledby="not-ready-title">
        <h1 className="solo-title" id="not-ready-title">
          {notSetUp ? "Biboo can't start" : "Repair didn't finish"}
        </h1>
        <p>{setup.error?.message}</p>
        {!notSetUp && (
          <>
            <StepList steps={setup.steps} />
            <div className="btn-row actions">
              <button type="button" className="btn primary" disabled={pending} onClick={() => void repair()}>
                {pending ? "Repairing…" : "Repair setup"}
              </button>
            </div>
            <InlineError message={error} />
          </>
        )}
        <div className="btn-row">
          <DetailsToggle>{details.join("\n")}</DetailsToggle>
          <SaveErrorReport />
        </div>
      </section>
    </div>
  );
}
