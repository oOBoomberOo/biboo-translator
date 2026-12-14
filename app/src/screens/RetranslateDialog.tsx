import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { useApi } from "../api";
import { toAppError } from "../api/client";
import type { ChapterInfo } from "../api/types";
import { InlineError } from "../components/common";
import { chapters } from "../lib/format";

interface Props {
  seriesId: number;
  title: string;
  /** Called with how many chapters were queued, or null when cancelled. */
  onClose: (queued: number | null) => void;
}

/** "Translate <series> again": pick a range of downloaded chapters to translate once more. */
export function RetranslateDialog({ seriesId, title, onClose }: Props) {
  const api = useApi();
  const id = useId();
  const ref = useRef<HTMLDivElement>(null);
  const [list, setList] = useState<ChapterInfo[] | null>(null);
  const [range, setRange] = useState({ from: 0, to: 0 });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Focus goes back to where it was (the row) when the dialog closes.
  useEffect(() => {
    const before = document.activeElement;
    ref.current?.querySelector<HTMLElement>(".footer .btn:not([disabled])")?.focus();
    return () => {
      if (before instanceof HTMLElement) before.focus({ preventScroll: true });
    };
  }, []);

  useEffect(() => {
    let stale = false;
    api.listChapters(seriesId).then(
      (chapters) => {
        if (stale) return;
        setList(chapters);
        setRange({ from: 0, to: Math.max(0, chapters.length - 1) });
      },
      (e) => {
        if (!stale) setError(toAppError(e).message);
      },
    );
    return () => {
      stale = true;
    };
  }, [api, seriesId]);

  // The first select takes focus once there is something to choose.
  const ready = list !== null && list.length > 0;
  useEffect(() => {
    if (ready) ref.current?.querySelector("select")?.focus();
  }, [ready]);

  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") onClose(null);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [onClose]);

  // Whichever end was moved past the other, the two trade places.
  const pick = (end: "from" | "to", index: number) =>
    setRange((r) => {
      const next = { ...r, [end]: index };
      return next.from > next.to ? { from: next.to, to: next.from } : next;
    });

  const count = ready ? range.to - range.from + 1 : 0;

  const submit = async () => {
    if (!list || !count) return;
    setBusy(true);
    setError(null);
    try {
      await api.retranslate(
        seriesId,
        list.slice(range.from, range.to + 1).map((c) => c.id),
      );
      onClose(count);
    } catch (e) {
      setError(toAppError(e).message);
      setBusy(false);
    }
  };

  const trap = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== "Tab" || !ref.current) return;
    const items = [...ref.current.querySelectorAll<HTMLElement>("select, button:not([disabled])")];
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

  const select = (end: "from" | "to", label: string) => (
    <div className="field">
      <label htmlFor={`${id}-${end}`}>{label}</label>
      <select
        id={`${id}-${end}`}
        value={range[end]}
        disabled={busy}
        onChange={(e) => pick(end, Number(e.target.value))}
      >
        {list?.map((c, i) => (
          <option key={c.id} value={i}>
            {c.name}
          </option>
        ))}
      </select>
    </div>
  );

  return (
    <div className="backdrop">
      <div
        className="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby={`${id}-title`}
        ref={ref}
        onKeyDown={trap}
      >
        <div className="body">
          <h1 id={`${id}-title`}>Translate {title} again</h1>
          {list === null && !error && (
            <p className="note" role="status">
              Loading chapters…
            </p>
          )}
          {list?.length === 0 && <p className="note">No chapters of this series are downloaded.</p>}
          {ready && (
            <>
              <div className="range-fields">
                {select("from", "From chapter")}
                {select("to", "To chapter")}
              </div>
              <p className="note" role="status">
                {chapters(count)} will be translated again
              </p>
            </>
          )}
          <InlineError message={error} />
        </div>
        <div className="footer">
          <button type="button" className="btn primary" disabled={!count || busy} onClick={() => void submit()}>
            Translate again
          </button>
          <button type="button" className="btn" onClick={() => onClose(null)}>
            Cancel
          </button>
        </div>
      </div>
    </div>
  );
}
