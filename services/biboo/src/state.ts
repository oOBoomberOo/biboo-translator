import fs from "fs/promises";
import path from "path";

export interface FailureRecord {
	id: string;
	path: string;
	series: string;
	chapter: string;
	error: string;
	attempts: number;
	lastAttemptAt: string;
	/** When the next automatic attempt is due; null once automatic retries are used up. */
	nextRetryAt: string | null;
}

export interface RecentRecord {
	id: string;
	series: string;
	chapter: string;
	pages: number;
	finishedAt: string;
	secondsPerPage: number;
}

export interface SkippedRecord {
	id: string;
	path: string;
	series: string;
	chapter: string;
}

export interface PersistedState {
	version: 1;
	failures: FailureRecord[];
	recent: RecentRecord[];
	skipped: SkippedRecord[];
}

export const RECENT_LIMIT = 20;

export function emptyState(): PersistedState {
	return { version: 1, failures: [], recent: [], skipped: [] };
}

export async function loadState(filePath: string): Promise<PersistedState> {
	try {
		const raw = JSON.parse(await fs.readFile(filePath, "utf8"));
		return {
			version: 1,
			failures: Array.isArray(raw?.failures) ? raw.failures : [],
			recent: Array.isArray(raw?.recent) ? raw.recent.slice(0, RECENT_LIMIT) : [],
			skipped: Array.isArray(raw?.skipped) ? raw.skipped : [],
		};
	} catch (error) {
		if ((error as NodeJS.ErrnoException).code !== "ENOENT") {
			console.warn(`[state] cannot read ${filePath}, starting empty:`, error);
		}
		return emptyState();
	}
}

/** Writes to a temp file next to the target, then renames over it, so a crash never leaves a half-written file. */
export async function saveState(filePath: string, state: PersistedState): Promise<void> {
	await fs.mkdir(path.dirname(filePath), { recursive: true });
	const temp = `${filePath}.${process.pid}.${Date.now()}.tmp`;
	await fs.writeFile(temp, JSON.stringify(state, null, 2));
	await fs.rename(temp, filePath);
}
