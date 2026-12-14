import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { useApi } from "../api";
import { toAppError } from "../api/client";
import type { SeriesFilter, SeriesRow, SeriesSort } from "../api/types";
import type { Page, SeriesQuery } from "../App";
import { Cover, InlineError } from "../components/common";
import { useContextMenu, type MenuItem } from "../components/ContextMenu";
import { chapters, formatCount, lowerFirst, plural } from "../lib/format";
import { RetranslateDialog } from "./RetranslateDialog";

export const ROW_HEIGHT = 56;
export const PAGE_SIZE = 50;
const OVERSCAN = 6;
/** Grey rows shown before the first page arrives. */
const PLACEHOLDER_ROWS = 8;
const SEARCH_DEBOUNCE_MS = 250;
/** Used until the list has been measured (and in environments without layout). */
const FALLBACK_VIEW_HEIGHT = 600;

const FILTERS: [SeriesFilter, string][] = [
  ["all", "All"],
  ["translating", "Translating"],
  ["waiting", "Waiting"],
  ["off", "Off"],
  ["problems", "Problems"],
];

const EMPTY_FILTER: Record<SeriesFilter, string> = {
  all: "No series yet. Manga you add to your library in the reader shows up here.",
  translating: "Nothing is being translated.",
  waiting: "No chapters are waiting.",
  off: "Every series is translated automatically.",
  problems: "No problems.",
};

const SORTS: [SeriesSort, string][] = [
  ["recentlyUpdated", "Recently updated"],
  ["name", "Name"],
  ["mostWaiting", "Most chapters waiting"],
];

interface Props {
  query: SeriesQuery;
  setQuery: (fn: (q: SeriesQuery) => SeriesQuery) => void;
  goTo: (to: Page, patch?: Partial<SeriesQuery>) => void;
}

type Col = "pick" | "retry" | "switch";

export function SeriesScreen({ query, setQuery }: Props) {
  const api = useApi();
  const [input, setInput] = useState(query.search);
  const [search, setSearch] = useState(query.search.trim());
  const { filter, sort } = query;

  // Debounce typing into the query used for fetching.
  useEffect(() => setInput(query.search), [query.search]);
  useEffect(() => {
    const t = setTimeout(() => {
      setSearch(input.trim());
      if (input !== query.search) setQuery((q) => ({ ...q, search: input }));
    }, SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(t);
  }, [input, query.search, setQuery]);

  // ---- data -----------------------------------------------------------------
  // Pages are tagged with the query they belong to, so the previous results stay on screen
  // while a new search, filter or sort is loading, and are replaced when its first page arrives.
  const [data, setData] = useState<{ key: string; pages: Map<number, SeriesRow[]> }>(() => ({
    key: "",
    pages: new Map(),
  }));
  const pages = data.pages;
  const [total, setTotal] = useState<number | null>(null);
  const [counts, setCounts] = useState<Record<SeriesFilter, number> | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const generation = useRef(0);
  const inflight = useRef(new Set<string>());

  const listRef = useRef<HTMLDivElement>(null);
  const [scrollTop, setScrollTop] = useState(0);
  const [viewHeight, setViewHeight] = useState(FALLBACK_VIEW_HEIGHT);
  const [focusIndex, setFocusIndex] = useState<number | null>(null);
  const pendingFocus = useRef<{ index: number; col: Col } | null>(null);

  const args = useMemo(() => ({ search: search || undefined, filter, sort }), [search, filter, sort]);
  const queryKey = useMemo(() => JSON.stringify(args), [args]);
  const fresh = data.key === queryKey;

  const fetchPage = useCallback(
    async (page: number, gen: number) => {
      const key = `${gen}:${page}`;
      if (inflight.current.has(key)) return;
      inflight.current.add(key);
      try {
        const res = await api.listSeries({ ...args, offset: page * PAGE_SIZE, limit: PAGE_SIZE });
        if (gen !== generation.current) return;
        setTotal(res.total);
        setCounts(res.counts);
        setData((prev) =>
          prev.key === queryKey
            ? { key: queryKey, pages: new Map(prev.pages).set(page, res.items) }
            : { key: queryKey, pages: new Map([[page, res.items]]) },
        );
        setLoadError(null);
      } catch (e) {
        if (gen === generation.current) setLoadError(toAppError(e).message);
      } finally {
        inflight.current.delete(key);
      }
    },
    [api, args, queryKey],
  );

  // New query: start over at the top. The old rows stay until the new ones arrive.
  useEffect(() => {
    const gen = ++generation.current;
    setFocusIndex(null);
    if (listRef.current) listRef.current.scrollTop = 0;
    setScrollTop(0);
    void fetchPage(0, gen);
  }, [fetchPage]);

  // Visible window.
  const count = total ?? 0;
  const first = Math.max(0, Math.floor(scrollTop / ROW_HEIGHT) - OVERSCAN);
  const last = Math.min(count, Math.ceil((scrollTop + viewHeight) / ROW_HEIGHT) + OVERSCAN);

  const neededPages = useMemo(() => {
    const set = new Set<number>();
    if (last > first)
      for (let p = Math.floor(first / PAGE_SIZE); p <= Math.floor((last - 1) / PAGE_SIZE); p++) set.add(p);
    return set;
  }, [first, last]);

  useEffect(() => {
    if (total === null) return;
    for (const p of neededPages) if (!fresh || !pages.has(p)) void fetchPage(p, generation.current);
  }, [neededPages, pages, fresh, total, fetchPage]);

  // Backend says rows changed: refetch what is on screen, drop the rest of the cache.
  const neededRef = useRef(neededPages);
  neededRef.current = neededPages;
  const refreshVisible = useCallback(() => {
    const gen = ++generation.current;
    const keep = new Set(neededRef.current.size ? neededRef.current : [0]);
    setData((prev) => ({ key: prev.key, pages: new Map([...prev.pages].filter(([p]) => keep.has(p))) }));
    for (const p of keep) void fetchPage(p, gen);
  }, [fetchPage]);

  useEffect(() => {
    let off: (() => void) | undefined;
    let disposed = false;
    api
      .listen("series-changed", () => refreshVisible())
      .then(
        (u) => (disposed ? u() : (off = u)),
        () => undefined,
      );
    return () => {
      disposed = true;
      off?.();
    };
  }, [api, refreshVisible]);

  // Measure the list.
  useLayoutEffect(() => {
    const el = listRef.current;
    if (!el) return;
    const measure = () => setViewHeight(el.clientHeight || FALLBACK_VIEW_HEIGHT);
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [total === 0]);

  const rowAt = (i: number): SeriesRow | undefined => pages.get(Math.floor(i / PAGE_SIZE))?.[i % PAGE_SIZE];

  // ---- switches (optimistic) -------------------------------------------------
  const [overrides, setOverrides] = useState<Map<number, boolean>>(() => new Map());
  const [actionError, setActionError] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState("");

  const patchCached = (ids: Set<number>, enabled: boolean) =>
    setData((prev) => {
      const next = new Map<number, SeriesRow[]>();
      for (const [p, rows] of prev.pages)
        next.set(
          p,
          rows.map((r) => (ids.has(r.id) ? { ...r, enabled } : r)),
        );
      return { key: prev.key, pages: next };
    });

  const setEnabled = async (ids: number[], enabled: boolean) => {
    const set = new Set(ids);
    setActionError(null);
    setOverrides((prev) => {
      const next = new Map(prev);
      for (const id of ids) next.set(id, enabled);
      return next;
    });
    try {
      await api.setSeriesEnabled(ids, enabled);
      patchCached(set, enabled);
      return true;
    } catch (e) {
      const err = toAppError(e);
      setActionError(`${err.message} The change was undone.`);
      return false;
    } finally {
      setOverrides((prev) => {
        const next = new Map(prev);
        for (const id of ids) if (next.get(id) === enabled) next.delete(id);
        return next;
      });
    }
  };

  // ---- selection ---------------------------------------------------------------
  const [picked, setPicked] = useState<Set<number>>(() => new Set());
  const [allMatching, setAllMatching] = useState(false);
  const [bulkBusy, setBulkBusy] = useState(false);
  const narrowed = filter !== "all" || search !== "";

  // "Select all N results" belongs to one query.
  useEffect(() => setAllMatching(false), [args]);

  const selectedCount = allMatching ? count : picked.size;
  const clearSelection = () => {
    setPicked(new Set());
    setAllMatching(false);
  };

  const togglePick = (id: number, on: boolean) => {
    if (allMatching) {
      // Leaving "all results": keep the loaded rows of this query as the explicit selection.
      const next = new Set<number>();
      for (const rows of pages.values()) for (const r of rows) if (r.id !== id) next.add(r.id);
      setAllMatching(false);
      setPicked(next);
      return;
    }
    setPicked((prev) => {
      const next = new Set(prev);
      if (on) next.add(id);
      else next.delete(id);
      return next;
    });
  };

  const bulk = async (enabled: boolean) => {
    setBulkBusy(true);
    setActionError(null);
    try {
      if (allMatching) {
        const res = await api.setSeriesEnabledMatching({ search: args.search, filter: args.filter, enabled });
        setAnnouncement(`Translation turned ${enabled ? "on" : "off"} for ${plural(res.changed, "series", "series")}.`);
        clearSelection();
        refreshVisible();
      } else {
        const ids = [...picked];
        const ok = await setEnabled(ids, enabled);
        if (ok)
          setAnnouncement(
            `Translation turned ${enabled ? "on" : "off"} for ${plural(ids.length, "series", "series")}.`,
          );
      }
    } catch (e) {
      setActionError(toAppError(e).message);
    } finally {
      setBulkBusy(false);
    }
  };

  // ---- problems ---------------------------------------------------------------
  const [retrying, setRetrying] = useState<Set<string>>(() => new Set());
  const retry = async (problemId: string) => {
    setRetrying((s) => new Set(s).add(problemId));
    setActionError(null);
    try {
      await api.retryProblem(problemId);
    } catch (e) {
      setActionError(toAppError(e).message);
    } finally {
      setRetrying((s) => {
        const n = new Set(s);
        n.delete(problemId);
        return n;
      });
    }
  };

  // ---- row menu and "Translate again" ------------------------------------------
  const menu = useContextMenu();
  const [again, setAgain] = useState<{ id: number; title: string } | null>(null);
  const openInReader = (id: number) => void api.openSeriesInReader(id).catch(() => undefined);

  const menuFor = (row: SeriesRow, enabled: boolean, isPicked: boolean): MenuItem[] => {
    if (isPicked && selectedCount > 1) {
      const n = formatCount(selectedCount);
      return [
        { label: `Turn on for ${n} series`, onSelect: () => void bulk(true) },
        { label: `Turn off for ${n} series`, onSelect: () => void bulk(false) },
        { label: "Clear selection", onSelect: clearSelection },
      ];
    }
    return [
      { label: "Open in reader", onSelect: () => openInReader(row.id) },
      { label: "Translate again…", onSelect: () => setAgain({ id: row.id, title: row.title }) },
      {
        label: `Turn automatic translation ${enabled ? "off" : "on"}`,
        onSelect: () => void setEnabled([row.id], !enabled),
      },
      { label: isPicked ? "Deselect" : "Select", onSelect: () => togglePick(row.id, !isPicked) },
    ];
  };

  const closeAgain = useCallback(
    (queued: number | null) => {
      if (queued !== null && again) {
        setAnnouncement(`${chapters(queued)} of ${again.title} will be translated again.`);
      }
      setAgain(null);
    },
    [again],
  );

  // ---- keyboard ---------------------------------------------------------------
  const scrollIntoView = (index: number) => {
    const el = listRef.current;
    const top = index * ROW_HEIGHT;
    let next = scrollTop;
    if (top < scrollTop) next = top;
    else if (top + ROW_HEIGHT > scrollTop + viewHeight) next = top + ROW_HEIGHT - viewHeight;
    if (next !== scrollTop) {
      if (el) el.scrollTop = next;
      setScrollTop(next);
    }
  };

  const onListKey = (e: KeyboardEvent<HTMLUListElement>) => {
    const target = e.target as HTMLElement;
    const li = target.closest<HTMLLIElement>("li[data-index]");
    if (!li || !count) return;
    const index = Number(li.dataset.index);
    const per = Math.max(1, Math.floor(viewHeight / ROW_HEIGHT) - 1);
    const moves: Record<string, number> = {
      ArrowDown: index + 1,
      ArrowUp: index - 1,
      PageDown: index + per,
      PageUp: index - per,
      Home: 0,
      End: count - 1,
    };
    if (!(e.key in moves)) return;
    e.preventDefault();
    const to = Math.max(0, Math.min(count - 1, moves[e.key]));
    const col = (target.dataset.col as Col | undefined) ?? "switch";
    pendingFocus.current = { index: to, col };
    setFocusIndex(to);
    scrollIntoView(to);
  };

  useEffect(() => {
    const want = pendingFocus.current;
    if (!want || !listRef.current) return;
    const li = listRef.current.querySelector<HTMLElement>(`li[data-index="${want.index}"]`);
    if (!li) return;
    const el =
      li.querySelector<HTMLElement>(`[data-col="${want.col}"]`) ??
      li.querySelector<HTMLElement>('[data-col="switch"]') ??
      li;
    el.focus();
    if (el !== li) pendingFocus.current = null;
  });

  // ---- render -----------------------------------------------------------------
  const indices: number[] = [];
  for (let i = first; i < last; i++) indices.push(i);
  if (focusIndex !== null && focusIndex < count && (focusIndex < first || focusIndex >= last)) indices.push(focusIndex);

  const empty = total === 0;
  const initialLoading = total === null && !loadError;
  const firstLoadFailed = total === null && loadError !== null;
  const retryFirstLoad = () => {
    setLoadError(null);
    refreshVisible();
  };

  return (
    <div className="pane series-pane">
      <div className="series-head">
        <h1 className="page-title">Series</h1>
        <input
          type="search"
          placeholder="Search series"
          aria-label="Search series"
          value={input}
          onChange={(e) => setInput(e.target.value)}
        />
        <label className="sr" htmlFor="series-sort">
          Sort
        </label>
        <select
          id="series-sort"
          value={sort}
          onChange={(e) => setQuery((q) => ({ ...q, sort: e.target.value as SeriesSort }))}
        >
          {SORTS.map(([v, l]) => (
            <option key={v} value={v}>
              {l}
            </option>
          ))}
        </select>
      </div>

      <div className="chips" role="group" aria-label="Filter series">
        {FILTERS.map(([f, label]) => (
          <button
            type="button"
            key={f}
            className="chip"
            aria-pressed={filter === f}
            onClick={() => setQuery((q) => ({ ...q, filter: f }))}
          >
            {label} <span className="n">{counts ? formatCount(counts[f]) : ""}</span>
          </button>
        ))}
      </div>

      {selectedCount > 0 ? (
        <div className="list-top bulk" role="toolbar" aria-label="Selected series">
          <span className="count">{formatCount(selectedCount)} selected</span>
          <button type="button" className="btn" disabled={bulkBusy} onClick={() => void bulk(true)}>
            Turn translation on
          </button>
          <button type="button" className="btn" disabled={bulkBusy} onClick={() => void bulk(false)}>
            Turn translation off
          </button>
          {narrowed && !allMatching && count > 0 && picked.size < count && (
            <button type="button" className="btn link" onClick={() => setAllMatching(true)}>
              Select all {formatCount(count)} results
            </button>
          )}
          <button type="button" className="btn subtle end" onClick={clearSelection}>
            Clear
          </button>
        </div>
      ) : (
        !empty &&
        !firstLoadFailed && (
          <div className="list-top">
            <span className="colhead" aria-hidden="true">
              Translate automatically
            </span>
          </div>
        )
      )}

      <InlineError message={actionError ?? (firstLoadFailed ? null : loadError)} />
      <p className="sr" role="status">
        {initialLoading ? "Loading series" : announcement}
      </p>

      {firstLoadFailed ? (
        <div className="empty load-failed">
          <p>{loadError}</p>
          <button type="button" className="btn" onClick={retryFirstLoad}>
            Try again
          </button>
        </div>
      ) : empty ? (
        <div className="empty">
          {search ? (
            <>
              <p>No series match “{search}”</p>
              <button
                type="button"
                className="btn"
                onClick={() => {
                  setInput("");
                  setSearch("");
                  setQuery((q) => ({ ...q, search: "" }));
                  document.querySelector<HTMLInputElement>('input[type="search"]')?.focus();
                }}
              >
                Clear search
              </button>
            </>
          ) : (
            <p>{EMPTY_FILTER[filter]}</p>
          )}
        </div>
      ) : (
        <div
          className="vlist"
          ref={listRef}
          data-testid="series-list"
          onScroll={(e) => setScrollTop(e.currentTarget.scrollTop)}
        >
          <ul
            className="vrows"
            aria-label="Series"
            aria-busy={initialLoading || !fresh}
            style={{ height: (initialLoading ? PLACEHOLDER_ROWS : count) * ROW_HEIGHT }}
            onKeyDown={onListKey}
            onFocus={(e) => {
              const li = (e.target as HTMLElement).closest<HTMLLIElement>("li[data-index]");
              if (li) setFocusIndex(Number(li.dataset.index));
            }}
          >
            {initialLoading &&
              Array.from({ length: PLACEHOLDER_ROWS }, (_, i) => (
                <li key={`first-${i}`} className="loading" aria-hidden="true" style={{ top: i * ROW_HEIGHT }}>
                  <span className="cover ph" />
                  <span className="line ph" />
                </li>
              ))}
            {indices.map((i) => {
              const row = rowAt(i);
              if (!row) {
                return (
                  <li
                    key={`ph-${i}`}
                    data-index={i}
                    className="loading"
                    tabIndex={-1}
                    style={{ top: i * ROW_HEIGHT }}
                    aria-posinset={i + 1}
                    aria-setsize={count}
                  >
                    <span className="cover ph" aria-hidden="true" />
                    <span className="line ph" aria-hidden="true" />
                    <span className="sr">Loading</span>
                  </li>
                );
              }
              const enabled = overrides.get(row.id) ?? row.enabled;
              const isPicked = allMatching || picked.has(row.id);
              return (
                <SeriesItem
                  key={row.id}
                  index={i}
                  setSize={count}
                  row={row}
                  enabled={enabled}
                  picked={isPicked}
                  retrying={row.status.kind === "problem" && retrying.has(row.status.problemId)}
                  onPick={(on) => togglePick(row.id, on)}
                  onToggle={(on) => void setEnabled([row.id], on)}
                  onRetry={(pid) => void retry(pid)}
                  onOpen={() => openInReader(row.id)}
                  menu={menu.bind(() => menuFor(row, enabled, isPicked))}
                />
              );
            })}
          </ul>
        </div>
      )}
      {menu.node}
      {again && <RetranslateDialog seriesId={again.id} title={again.title} onClose={closeAgain} />}
    </div>
  );
}

function StatusCell({
  row,
  enabled,
  retrying,
  onRetry,
}: {
  row: SeriesRow;
  enabled: boolean;
  retrying: boolean;
  onRetry: (id: string) => void;
}) {
  if (!enabled) return null;
  const s = row.status;
  switch (s.kind) {
    case "translating":
      return <>Translating {lowerFirst(s.chapter)}</>;
    case "paused":
      return <>Paused at {lowerFirst(s.chapter)}</>;
    case "waiting":
      return <span className="badge">{chapters(s.chapters)} waiting</span>;
    case "problem":
      return (
        <>
          <span className="badge">Couldn't translate {chapters(s.failedChapters)}</span>
          <button
            type="button"
            className="btn subtle"
            data-col="retry"
            disabled={retrying}
            onClick={() => onRetry(s.problemId)}
          >
            Try again <span className="sr">— {row.title}</span>
          </button>
        </>
      );
    default:
      return null;
  }
}

function SeriesItem(props: {
  index: number;
  setSize: number;
  row: SeriesRow;
  enabled: boolean;
  picked: boolean;
  retrying: boolean;
  onPick: (on: boolean) => void;
  onToggle: (on: boolean) => void;
  onRetry: (problemId: string) => void;
  onOpen: () => void;
  /** Handlers that open the row's menu (right-click, Menu key, Shift+F10). */
  menu: ReturnType<ReturnType<typeof useContextMenu>["bind"]>;
}) {
  const { row, index } = props;
  const switchId = `series-on-${row.id}`;
  return (
    <li
      data-index={index}
      {...props.menu}
      className={props.picked ? "picked" : undefined}
      style={{ top: index * ROW_HEIGHT }}
      aria-posinset={index + 1}
      aria-setsize={props.setSize}
      onClick={(e) => {
        // The rest of the row opens the reader too; its own controls keep their behaviour.
        if (!(e.target as HTMLElement).closest("input, label, button")) props.onOpen();
      }}
    >
      <input
        type="checkbox"
        className="pick"
        data-col="pick"
        aria-label={`Select ${row.title}`}
        checked={props.picked}
        onChange={(e) => props.onPick(e.target.checked)}
      />
      <button
        type="button"
        className="row-open"
        data-col="open"
        aria-label={`Open ${row.title} in the reader`}
        onClick={props.onOpen}
      >
        <Cover url={row.coverUrl} className="cover" />
        <span className="grow">
          <span className="title">{row.title}</span>
          <span className="sub">
            {formatCount(row.chaptersTranslated)} of {chapters(row.chaptersDownloaded)} translated
          </span>
        </span>
      </button>
      <div className="scell">
        <StatusCell row={row} enabled={props.enabled} retrying={props.retrying} onRetry={props.onRetry} />
      </div>
      <div className="tcell">
        <label className="sr" htmlFor={switchId}>
          Translate automatically — {row.title}
        </label>
        <input
          type="checkbox"
          role="switch"
          id={switchId}
          data-col="switch"
          checked={props.enabled}
          aria-checked={props.enabled}
          onChange={(e) => props.onToggle(e.target.checked)}
        />
      </div>
    </li>
  );
}
