import type { BibooApi, WindowErrorReport } from "../api/types";

export type LogError = (report: WindowErrorReport) => void;

/**
 * Sends window errors to the log. The same message twice in a row is sent once, so an error
 * that repeats on every frame does not fill the log.
 */
export function createErrorLogger(api: BibooApi): LogError {
  let last: string | null = null;
  return (report) => {
    if (report.message === last) return;
    last = report.message;
    try {
      api.logWindowError(report).catch(() => undefined);
    } catch {
      // Logging is best effort: it must never raise a new error.
    }
  };
}

function describe(reason: unknown): { message: string; stack?: string } {
  if (reason instanceof Error) return { message: reason.message || reason.name, stack: reason.stack };
  if (typeof reason === "string") return { message: reason };
  try {
    return { message: JSON.stringify(reason) ?? String(reason) };
  } catch {
    return { message: String(reason) };
  }
}

/** Listens for uncaught errors and unhandled promise rejections in the window. Returns the undo function. */
export function installErrorCapture(log: LogError, target: Window = window): () => void {
  const onError = (e: ErrorEvent) => {
    const fromError = e.error === undefined || e.error === null ? null : describe(e.error);
    log({ message: e.message || fromError?.message || "Unknown error", stack: fromError?.stack, source: "error" });
  };
  const onRejection = (e: PromiseRejectionEvent) => log({ ...describe(e.reason), source: "unhandledrejection" });
  target.addEventListener("error", onError);
  target.addEventListener("unhandledrejection", onRejection);
  return () => {
    target.removeEventListener("error", onError);
    target.removeEventListener("unhandledrejection", onRejection);
  };
}

/** What a render error is logged as. */
export function renderErrorReport(error: unknown, componentStack?: string | null): WindowErrorReport {
  const { message, stack } = describe(error);
  return { message, stack: [stack, componentStack].filter(Boolean).join("\n") || undefined, source: "render" };
}
