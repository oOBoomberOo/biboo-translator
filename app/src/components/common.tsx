import { useEffect, useId, useState, type ReactNode } from "react";
import { percent } from "../lib/format";
import { ChevronIcon } from "./Icons";

/** Series cover from the backend; a flat neutral block when missing or broken. */
export function Cover({ url, className }: { url?: string; className: string }) {
  const [failed, setFailed] = useState(false);
  useEffect(() => setFailed(false), [url]);
  if (!url || failed) return <span className={`${className} ph`} aria-hidden="true" />;
  return <img className={className} src={url} alt="" loading="lazy" decoding="async" onError={() => setFailed(true)} />;
}

export function ProgressBar({
  label,
  done,
  total,
  text,
}: {
  label: string;
  done: number;
  total: number;
  text: string;
}) {
  return (
    <div
      className="progress"
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={Math.round(percent(done, total))}
      aria-valuetext={text}
    >
      <span style={{ width: `${percent(done, total)}%` }} />
    </div>
  );
}

/** "Show details" link that reveals a small monospace box. */
export function DetailsToggle({ children }: { children: ReactNode }) {
  const [open, setOpen] = useState(false);
  const id = useId();
  return (
    <>
      <button type="button" className="btn link" aria-expanded={open} aria-controls={id} onClick={() => setOpen(!open)}>
        {open ? "Hide details" : "Show details"} <ChevronIcon className="chev" />
      </button>
      <div className="details" id={id} hidden={!open}>
        {children}
      </div>
    </>
  );
}

/** Plain-language error line under the control that caused it. */
export function InlineError({ id, message }: { id?: string; message?: string | null }) {
  if (!message) return null;
  return (
    <p className="inline-error" id={id} role="alert">
      {message}
    </p>
  );
}
