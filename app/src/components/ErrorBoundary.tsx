import { Component, type ErrorInfo, type ReactNode } from "react";
import { renderErrorReport, type LogError } from "../lib/errorCapture";
import { SaveErrorReport } from "./SaveErrorReport";

interface Props {
  log: LogError;
  /** Reloads the window. Replaceable in tests. */
  onReload?: () => void;
  children: ReactNode;
}

/** Catches an error thrown while a screen renders, logs it, and offers a report and a reload. */
export class ErrorBoundary extends Component<Props, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    this.props.log(renderErrorReport(error, info.componentStack));
  }

  render() {
    if (!this.state.failed) return this.props.children;
    const reload = this.props.onReload ?? (() => window.location.reload());
    return (
      <div className="solo">
        <section className="solo-body" aria-labelledby="crash-title">
          <h1 className="solo-title" id="crash-title">
            Something went wrong
          </h1>
          <p>Biboo ran into a problem showing this screen.</p>
          <div className="btn-row actions">
            <SaveErrorReport primary />
            <button type="button" className="btn" onClick={reload}>
              Reload
            </button>
          </div>
        </section>
      </div>
    );
  }
}
