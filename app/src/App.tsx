import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { useApi } from "./api";
import { toAppError } from "./api/client";
import type { ImportCandidate, ImportProgress, Overview, SeriesFilter, SeriesSort, Unlisten } from "./api/types";
import { blockDefaultContextMenu } from "./components/ContextMenu";
import { HomeIcon, SeriesIcon, SettingsIcon } from "./components/Icons";
import { HomeScreen } from "./screens/Home";
import { ImportDialog } from "./screens/ImportDialog";
import { ImportProgressScreen } from "./screens/ImportProgress";
import { SeriesScreen } from "./screens/Series";
import { SettingsScreen } from "./screens/Settings";
import { SetupScreen } from "./screens/Setup";

export type Page = "home" | "series" | "settings";

export interface SeriesQuery {
  search: string;
  filter: SeriesFilter;
  sort: SeriesSort;
}

/** Fallback refresh in case an event is missed. Events are the main path. */
const FALLBACK_REFRESH_MS = 10_000;

const ACTIVE_IMPORT: ImportProgress["state"][] = ["copying", "verifying", "repairing"];

export function App() {
  const api = useApi();
  const [overview, setOverview] = useState<Overview | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [page, setPage] = useState<Page>("home");
  const [query, setQuery] = useState<SeriesQuery>({ search: "", filter: "all", sort: "recentlyUpdated" });
  const [candidate, setCandidate] = useState<ImportCandidate | null>(null);
  const [importProgress, setImportProgress] = useState<ImportProgress | null>(null);
  const [showImport, setShowImport] = useState(false);
  /** Folder of the setup being brought over; unknown when the window opened mid-import. */
  const [importPath, setImportPath] = useState<string | null>(null);
  const [libraryMove, setLibraryMove] = useState<ImportProgress | null>(null);
  const moveEvents = useRef(0);

  /**
   * Reads the current library move, so a window opened mid-move shows it at once. An event that
   * arrives while the read is in flight is newer, so the read result is dropped then.
   */
  const readLibraryMove = useCallback(async () => {
    const seen = moveEvents.current;
    try {
      const p = await api.getLibraryMoveProgress();
      if (seen !== moveEvents.current) return;
      setLibraryMove((current) => {
        if (p.state !== "idle") return p;
        // Nothing running: drop a stale "in progress", keep a finished or failed result on screen.
        return current && (current.state === "copying" || current.state === "verifying") ? null : current;
      });
    } catch {
      // Progress events still arrive; nothing to show the user here.
    }
  }, [api]);

  const refresh = useCallback(async () => {
    try {
      setOverview(await api.getOverview());
      setLoadError(null);
    } catch (e) {
      setLoadError(toAppError(e).message);
    }
  }, [api]);

  const rescanImports = useCallback(async () => {
    try {
      // Automatic offer: only setups that were neither brought over nor declined and that
      // hold something to bring over. Empty ones stay listed under Advanced.
      const list = (await api.scanImportCandidates(false)).filter(
        (c) => c.status === "new" && (c.series > 0 || c.translatedPages > 0),
      );
      setCandidate(list[0] ?? null);
    } catch {
      setCandidate(null);
    }
  }, [api]);

  // Subscribe first, then load, so nothing that changes in between is lost.
  useEffect(() => {
    let disposed = false;
    const offs: Unlisten[] = [];
    const add = (p: Promise<Unlisten>) => p.then((off) => (disposed ? off() : offs.push(off))).catch(() => undefined);

    add(api.listen("overview-changed", (o) => setOverview(o)));
    add(api.listen("setup-progress", (s) => setOverview((o) => (o ? { ...o, setup: s } : o))));
    add(
      api.listen("import-progress", (p) => {
        setImportProgress(p);
        if (ACTIVE_IMPORT.includes(p.state)) setShowImport(true);
      }),
    );
    add(
      api.listen("library-move-progress", (p) => {
        moveEvents.current++;
        setLibraryMove(p);
      }),
    );
    add(
      api.listen("navigate", (n) => {
        setPage(n.to);
        if (n.to === "series" && n.filter) setQuery((q) => ({ ...q, search: "", filter: n.filter! }));
      }),
    );

    void refresh();
    void readLibraryMove();
    api.getImportProgress().then(
      (p) => {
        if (disposed) return;
        setImportProgress(p);
        if (ACTIVE_IMPORT.includes(p.state)) setShowImport(true);
      },
      () => undefined,
    );

    const timer = setInterval(() => void refresh(), FALLBACK_REFRESH_MS);
    return () => {
      disposed = true;
      clearInterval(timer);
      offs.forEach((off) => off());
    };
  }, [api, refresh, rescanImports, readLibraryMove]);

  // The WebView's own right-click menu (Back, Reload, Inspect) has no place in the app.
  useEffect(() => blockDefaultContextMenu(document), []);

  const goTo = useCallback((to: Page, patch?: Partial<SeriesQuery>) => {
    if (patch) setQuery((q) => ({ ...q, ...patch }));
    setPage(to);
  }, []);

  const startImport = useCallback(
    async (c: ImportCandidate) => {
      await api.startImport(c.id);
      setImportProgress({
        state: "copying",
        copiedBytes: 0,
        totalBytes: c.bytes,
        blankChaptersFound: [],
        oldSetupStopped: false,
      });
      setImportPath(c.path);
      setShowImport(true);
      setCandidate(null);
    },
    [api],
  );

  const declineImport = useCallback(
    async (c: ImportCandidate) => {
      await api.declineImport(c.id);
      setCandidate(null);
    },
    [api],
  );

  const finishImport = useCallback(() => {
    setShowImport(false);
    setImportProgress(null);
    setImportPath(null);
    void refresh();
    void rescanImports();
  }, [refresh, rescanImports]);

  // Existing setups are offered only while Biboo is ready: a scan during a repair, or on a
  // PC that isn't set up, can fail or race the stack, and the offer would be lost.
  const phase = overview?.setup.phase;
  useEffect(() => {
    if (phase === "ready") void rescanImports();
  }, [phase, rescanImports]);

  // A repair started from Settings: the setup screen shows it while it runs. "running" becomes
  // "finished" when the phase comes back to ready, and is dropped when the repair fails.
  const [repair, setRepair] = useState<"running" | "finished" | null>(null);
  const repairLeftReady = useRef(false);
  const startRepair = useCallback(async () => {
    repairLeftReady.current = false;
    setRepair("running");
    try {
      await api.repairSetup();
    } catch (e) {
      setRepair(null);
      throw e;
    }
  }, [api]);
  useEffect(() => {
    if (repair !== "running" || !phase) return;
    if (phase === "failed") setRepair(null);
    else if (phase !== "ready") repairLeftReady.current = true;
    else if (repairLeftReady.current) setRepair("finished");
  }, [repair, phase]);
  // The result belongs to the Settings page the repair was started from.
  useEffect(() => {
    if (page !== "settings") setRepair((r) => (r === "finished" ? null : r));
  }, [page]);
  // A repair that didn't work (rolled back, or never started) also ends at ready; the backend
  // reports it as the problem with this id, whatever its message says.
  const repairRolledBack = overview?.problems.some((p) => p.id === "repair") ?? false;
  useEffect(() => {
    if (repairRolledBack) setRepair((r) => (r === "finished" ? null : r));
  }, [repairRolledBack]);

  if (!overview) {
    return (
      <div className="solo" aria-busy={!loadError}>
        {loadError ? (
          <div className="solo-body">
            <h1 className="solo-title">Biboo couldn't start</h1>
            <p>{loadError}</p>
            <button type="button" className="btn primary" onClick={() => void refresh()}>
              Try again
            </button>
          </div>
        ) : (
          <p className="sr" role="status">
            Loading
          </p>
        )}
      </div>
    );
  }

  if (showImport && importProgress) {
    return <ImportProgressScreen progress={importProgress} oldSetupPath={importPath} onDone={finishImport} />;
  }

  const ready = overview.setup.phase === "ready";
  const dialogOpen = ready && candidate !== null;

  return (
    <>
      <div className="app" inert={dialogOpen}>
        {ready ? (
          <>
            <nav className="nav" aria-label="Biboo">
              <NavItem page="home" current={page} onSelect={setPage} icon={<HomeIcon />} label="Home" />
              <NavItem page="series" current={page} onSelect={setPage} icon={<SeriesIcon />} label="Series" />
              <NavItem page="settings" current={page} onSelect={setPage} icon={<SettingsIcon />} label="Settings" />
            </nav>
            <main className="content">
              {page === "home" && <HomeScreen overview={overview} goTo={goTo} />}
              {page === "series" && <SeriesScreen query={query} setQuery={setQuery} goTo={goTo} />}
              {page === "settings" && (
                <SettingsScreen
                  overview={overview}
                  libraryMove={libraryMove}
                  onDismissMove={() => setLibraryMove(null)}
                  onReadMove={readLibraryMove}
                  onStartImport={startImport}
                  onRepair={startRepair}
                  repairFinished={repair === "finished" && !repairRolledBack}
                />
              )}
            </main>
          </>
        ) : (
          <SetupScreen setup={overview.setup} runtime={overview.runtime} />
        )}
      </div>
      {dialogOpen && candidate && (
        <ImportDialog
          candidate={candidate}
          onAccept={startImport}
          onDecline={declineImport}
          onRecheck={rescanImports}
        />
      )}
    </>
  );
}

function NavItem(props: { page: Page; current: Page; onSelect: (p: Page) => void; icon: ReactNode; label: string }) {
  const active = props.page === props.current;
  return (
    <button
      type="button"
      className="nav-item"
      aria-current={active ? "page" : undefined}
      onClick={() => props.onSelect(props.page)}
    >
      {props.icon}
      {props.label}
    </button>
  );
}
