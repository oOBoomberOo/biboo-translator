import { useState } from "react";
import { useApi } from "../api";
import { toAppError } from "../api/client";
import { InlineError } from "./common";

const fileName = (path: string) => path.split(/[\\/]/).pop() || path;

/**
 * "Save error report": saves a zip to the Desktop for the user to send to the developer.
 * Renders the button followed by its result line, so it can sit in a row of buttons.
 */
export function SaveErrorReport({ primary = false }: { primary?: boolean }) {
  const api = useApi();
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const save = async () => {
    setSaving(true);
    setSaved(null);
    setError(null);
    try {
      setSaved(fileName((await api.saveErrorReport()).path));
    } catch (e) {
      setError(toAppError(e).message);
    } finally {
      setSaving(false);
    }
  };

  return (
    <>
      <button type="button" className={primary ? "btn primary" : "btn"} disabled={saving} onClick={() => void save()}>
        {saving ? "Saving…" : "Save error report"}
      </button>
      <p className="note report-line" role="status">
        {saved && `Saved to your Desktop: ${saved}. Send this file to the developer.`}
      </p>
      <InlineError message={error} />
    </>
  );
}
