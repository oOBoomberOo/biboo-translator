import { useEffect, useMemo } from "react";
import { ApiContext } from "./api";
import type { BibooApi } from "./api/types";
import { App } from "./App";
import { ErrorBoundary } from "./components/ErrorBoundary";
import { createErrorLogger, installErrorCapture } from "./lib/errorCapture";

/** The app with its backend and error capture: uncaught errors, unhandled rejections and render errors are logged. */
export function Root({ api }: { api: BibooApi }) {
  const log = useMemo(() => createErrorLogger(api), [api]);
  useEffect(() => installErrorCapture(log), [log]);
  return (
    <ApiContext.Provider value={api}>
      <ErrorBoundary log={log}>
        <App />
      </ErrorBoundary>
    </ApiContext.Provider>
  );
}
