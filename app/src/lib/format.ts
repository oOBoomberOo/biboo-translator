const GB = 1024 ** 3;
const MB = 1024 ** 2;
const LOCALE = "en-US"; // UI copy is English; keep number formatting consistent with it.

/** Bytes as the size Windows Explorer would show: "18.4 GB", or "512 MB" below 1 GB. */
export function formatSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) bytes = 0;
  if (bytes < GB) {
    return Math.max(bytes > 0 ? 1 : 0, Math.round(bytes / MB)).toLocaleString(LOCALE) + " MB";
  }
  return (bytes / GB).toLocaleString(LOCALE, { minimumFractionDigits: 1, maximumFractionDigits: 1 }) + " GB";
}

/** "3.1 of 4.9 GB". Uses the larger value's unit for both numbers. */
export function formatSizeOf(done: number, total: number): string {
  if (total >= GB) {
    const f = (n: number) => (n / GB).toLocaleString(LOCALE, { minimumFractionDigits: 1, maximumFractionDigits: 1 });
    return `${f(Math.min(done, total))} of ${f(total)} GB`;
  }
  const f = (n: number) => Math.round(n / MB).toLocaleString(LOCALE);
  return `${f(Math.min(done, total))} of ${f(total)} MB`;
}

export function formatCount(n: number): string {
  return n.toLocaleString(LOCALE);
}

export function plural(n: number, one: string, many: string): string {
  return `${formatCount(n)} ${n === 1 ? one : many}`;
}

export const chapters = (n: number) => plural(n, "chapter", "chapters");

/**
 * A group label for one chapter reads "Chapter 1", never "Chapters 1–1": a range whose two ends
 * are the same, or a group that holds a single chapter, is shown as that chapter.
 */
/** Home problem row label. Problems that are not about a series (a repair, a reader update) have no series. */
export function problemLabel(series: string, message: string): string {
  return series.trim() ? `${series} — ${message}` : message;
}

export function chapterRangeLabel(label: string, count: number): string {
  const range = /^Chapters\s+(.+?)\s*[–—]\s*(.+)$/.exec(label.trim());
  if (!range) return label;
  const [, start, end] = range;
  return start === end || count === 1 ? `Chapter ${start}` : label;
}

/** "Chapter 12" -> "chapter 12" for use mid-sentence. */
export function lowerFirst(s: string): string {
  return s ? s.charAt(0).toLowerCase() + s.slice(1) : s;
}

/** "Today, 14:31", "Yesterday, 22:15", "12 Dec, 21:05", "12 Dec 2025, 21:05". */
export function formatWhen(isoTime: string, now: Date = new Date()): string {
  const d = new Date(isoTime);
  if (Number.isNaN(d.getTime())) return "";
  const time = d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  const startOfDay = (x: Date) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
  const days = Math.round((startOfDay(now) - startOfDay(d)) / 86_400_000);
  if (days === 0) return `Today, ${time}`;
  if (days === 1) return `Yesterday, ${time}`;
  const sameYear = d.getFullYear() === now.getFullYear();
  const day = d.toLocaleDateString(
    "en-GB",
    sameYear ? { day: "numeric", month: "short" } : { day: "numeric", month: "short", year: "numeric" },
  );
  return `${day}, ${time}`;
}

export function percent(done: number, total: number): number {
  if (!total || total <= 0) return 0;
  return Math.max(0, Math.min(100, (done / total) * 100));
}
