import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { toAppError } from "../api/client";
import type { ImportCandidate } from "../api/types";
import { InlineError } from "../components/common";
import { formatCount, formatSize, plural } from "../lib/format";

export function hasRoomFor(c: ImportCandidate): boolean {
  return c.freeBytes >= c.bytes;
}

export function sizeLine(c: ImportCandidate): string {
  if (hasRoomFor(c)) return `This will use ${formatSize(c.bytes)}. You have ${formatSize(c.freeBytes)} free.`;
  return `This needs ${formatSize(c.bytes)}, but you only have ${formatSize(c.freeBytes)} free. Free up ${formatSize(c.bytes - c.freeBytes)}, then click Check again.`;
}

/** End of the "It will be copied" sentence. Only setups found through Docker are stopped. */
function copyNote(c: ImportCandidate): string {
  return c.source === "composeLabels"
    ? ". Your old setup will be stopped after copying; its files are kept."
    : "; your existing setup is not changed.";
}

interface Props {
  candidate: ImportCandidate;
  onAccept: (c: ImportCandidate) => Promise<void>;
  onDecline: (c: ImportCandidate) => Promise<void>;
  onRecheck: () => Promise<unknown>;
}

export function ImportDialog({ candidate, onAccept, onDecline, onRecheck }: Props) {
  const [pending, setPending] = useState<"accept" | "decline" | "recheck" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const ref = useRef<HTMLDivElement>(null);
  const room = hasRoomFor(candidate);

  useEffect(() => {
    ref.current?.querySelector<HTMLButtonElement>(".footer .btn")?.focus();
  }, []);

  const act = async (name: "accept" | "decline" | "recheck", fn: () => Promise<unknown>) => {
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

  // Keep Tab inside the dialog. Escape does nothing: "Not now" is remembered, so it must be a deliberate click.
  const trap = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== "Tab" || !ref.current) return;
    const items = [...ref.current.querySelectorAll<HTMLElement>("button:not([disabled])")];
    if (!items.length) return;
    const first = items[0];
    const last = items[items.length - 1];
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault();
      first.focus();
    }
  };

  return (
    <div className="backdrop">
      <div
        className="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="imp-title"
        aria-describedby="imp-desc imp-size"
        ref={ref}
        onKeyDown={trap}
      >
        <div className="body">
          <h1 id="imp-title">Bring over your library from your existing setup?</h1>
          <p id="imp-desc">
            We found a manga library in {candidate.path}: {plural(candidate.series, "series", "series")},{" "}
            {formatCount(candidate.translatedPages)} translated {candidate.translatedPages === 1 ? "page" : "pages"}. It
            will be copied{copyNote(candidate)}
          </p>
          <p id="imp-size" className={room ? "note" : "note attention-text"}>
            {sizeLine(candidate)}
          </p>
          <InlineError message={error} />
        </div>
        <div className="footer">
          {room ? (
            <button
              type="button"
              className="btn primary"
              disabled={pending !== null}
              onClick={() => void act("accept", () => onAccept(candidate))}
            >
              {pending === "accept" ? "Starting…" : "Bring it over"}
            </button>
          ) : (
            <button
              type="button"
              className="btn primary"
              disabled={pending !== null}
              onClick={() => void act("recheck", onRecheck)}
            >
              {pending === "recheck" ? "Checking…" : "Check again"}
            </button>
          )}
          <button
            type="button"
            className="btn"
            disabled={pending !== null}
            onClick={() => void act("decline", () => onDecline(candidate))}
          >
            Not now
          </button>
        </div>
      </div>
    </div>
  );
}
