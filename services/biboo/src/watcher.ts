import fs from "fs/promises";
import path from "path";
import { createHash } from "crypto";

import type { TranslatorApi } from "./api";
import { SettingsLoader, shouldTranslate } from "./settings";
import { loadState, saveState, RECENT_LIMIT, type FailureRecord, type RecentRecord, type SkippedRecord } from "./state";
import {
	convertToLocalSource,
	getDestination,
	getExtensionSource,
	isCbz,
	listImages,
	type ExtensionSource,
} from "./suwayomi";

export interface WatcherConfig {
	translator: TranslatorApi;
	lookupDir: string;
	localDir: string;
	tempDir: string;
	settingsPath: string;
	statePath: string;
	autoTranslateTag: string;
	/** Seconds between scans; also used to judge whether the loop is alive. */
	tickSeconds: number;
	/** Delay before automatic attempt n+1, indexed by attempts already made. */
	retryDelaysSeconds?: number[];
	maxAttempts?: number;
	now?: () => number;
}

export type WatcherState = "idle" | "translating" | "paused" | "error";

export interface QueueItem {
	id: string;
	path: string;
	series: string;
	chapter: string;
	pages: number;
}

export interface CurrentItem {
	id: string;
	series: string;
	chapter: string;
	page: number;
	pages: number;
	startedAt: string;
}

export interface Status {
	state: WatcherState;
	current: CurrentItem | null;
	queue: { id: string; series: string; chapter: string; pages: number }[];
	failures: {
		id: string;
		series: string;
		chapter: string;
		error: string;
		attempts: number;
		lastAttemptAt: string;
		nextRetryAt: string | null;
	}[];
	recent: RecentRecord[];
	translatorReachable: boolean;
}

export type ActionResult = { ok: true } | { ok: false; status: number; error: string; unknown?: string[] };

export interface ChapterInfo {
	id: string;
	chapter: string;
	pages: number;
	/** The local source has a finished translation of this chapter. */
	translated: boolean;
}

const byChapterName = new Intl.Collator("en", { numeric: true, sensitivity: "base" });

/** Thrown inside a chapter when the user skips it. Not a failure. */
export class SkippedError extends Error {
	override name = "SkippedError";
}

/** Thrown between pages when the service is shutting down. Not a failure: the chapter is picked up again on the next start. */
export class StoppedError extends Error {
	override name = "StoppedError";
}

export const DEFAULT_RETRY_DELAYS_SECONDS = [60, 5 * 60, 30 * 60];
export const DEFAULT_MAX_ATTEMPTS = 3;

/** Stable, URL-safe id for a downloaded chapter folder. */
export function chapterId(chapterPath: string): string {
	return createHash("sha1").update(path.resolve(chapterPath)).digest("hex").slice(0, 16);
}

export class Watcher {
	private readonly settings: SettingsLoader;
	private readonly retryDelays: number[];
	private readonly maxAttempts: number;
	private readonly now: () => number;

	private readonly queue: QueueItem[] = [];
	/** Ids that are waiting or running. A chapter is never enqueued twice. */
	private readonly queuedIds = new Set<string>();
	private failures = new Map<string, FailureRecord>();
	private skipped = new Map<string, SkippedRecord>();
	private recent: RecentRecord[] = [];

	private current: (CurrentItem & { path: string }) | null = null;
	private skipCurrent = false;
	private paused = false;
	private resumeWaiters: (() => void)[] = [];

	private scan: Promise<void> | null = null;
	/** A scan was requested while one was running; run one more when it ends. */
	private scanAgain = false;
	private stopping = false;
	/** Retry and translate requests that are still reading the downloads folder. */
	private retries = new Set<Promise<ActionResult>>();
	private worker: Promise<void> | null = null;
	private lastTickAt: number | null = null;
	private readonly startedAt: number;
	private translatorReachable = false;
	private saving: Promise<void> = Promise.resolve();

	constructor(private readonly config: WatcherConfig) {
		this.settings = new SettingsLoader(config.settingsPath);
		this.retryDelays = config.retryDelaysSeconds ?? DEFAULT_RETRY_DELAYS_SECONDS;
		this.maxAttempts = config.maxAttempts ?? DEFAULT_MAX_ATTEMPTS;
		this.now = config.now ?? Date.now;
		this.startedAt = this.now();
	}

	async init(): Promise<void> {
		const state = await loadState(this.config.statePath);
		this.failures = new Map(state.failures.map((f) => [f.id, f]));
		this.skipped = new Map(state.skipped.map((s) => [s.id, s]));
		this.recent = state.recent;
	}

	/** Scans the downloads folder once and enqueues chapters that need translating. */
	tick(): Promise<void> {
		if (this.stopping) return Promise.resolve();
		return (this.scan ??= this.scanOnce().finally(() => {
			this.scan = null;
			if (this.scanAgain) {
				this.scanAgain = false;
				this.scanInBackground();
			}
		}));
	}

	/** Scans now. A request that arrives during a scan runs exactly one more scan after it. */
	requestScan(): ActionResult {
		if (this.stopping) return stoppingResult;
		if (this.scan) this.scanAgain = true;
		else this.scanInBackground();
		return { ok: true };
	}

	private scanInBackground(): void {
		this.tick().catch((error) => console.error("[watcher] scan failed:", error));
	}

	private async scanOnce(): Promise<void> {
		try {
			const settings = await this.settings.load();
			if (this.config.translator.ping) {
				this.translatorReachable = await this.config.translator.ping();
			}

			for (const chapterPath of await this.listChapterDirs()) {
				if (this.stopping) break;
				try {
					const source = await getExtensionSource(chapterPath);
					await this.consider(source, settings);
				} catch (error) {
					console.error(`[watcher] cannot read ${chapterPath}:`, error);
				}
			}
		} finally {
			// The loop is alive even when a scan fails (e.g. the downloads folder is missing).
			this.lastTickAt = this.now();
		}
		this.startWorker();
	}

	/** Downloaded chapters: `<source>/<series>/<chapter>/` folders and `<chapter>.cbz` files. */
	private async listChapterDirs(): Promise<string[]> {
		const result: string[] = [];
		const lookup = this.config.lookupDir;
		for (const extension of await readDirs(lookup)) {
			for (const manga of await readDirs(path.join(lookup, extension))) {
				for (const chapter of await readChapterEntries(path.join(lookup, extension, manga))) {
					result.push(path.join(lookup, extension, manga, chapter));
				}
			}
		}
		return result;
	}

	/**
	 * Translated chapters per series folder of the local source: `[chapters, pages]`,
	 * counting only chapters with a `completed` marker. The app asks for this when it
	 * cannot read the local source itself (a Docker volume).
	 */
	async translatedCounts(): Promise<Record<string, [number, number]>> {
		const result: Record<string, [number, number]> = {};
		const local = this.config.localDir;
		for (const series of await readDirs(local).catch(() => [])) {
			let chapters = 0;
			let pages = 0;
			for (const chapter of await readDirs(path.join(local, series)).catch(() => [])) {
				const dir = path.join(local, series, chapter);
				if (!(await fs.exists(path.join(dir, "completed")))) continue;
				chapters++;
				const files = await fs.readdir(dir).catch(() => []);
				pages += files.filter((f) => /\.(jpe?g|png|gif|webp)$/i.test(f)).length;
			}
			result[series] = [chapters, pages];
		}
		return result;
	}

	private async consider(
		source: ExtensionSource,
		settings: Awaited<ReturnType<SettingsLoader["load"]>>,
	): Promise<void> {
		const id = chapterId(source.path);
		const { series, title } = source.comic_info;

		if (this.queuedIds.has(id) || this.skipped.has(id)) return;
		if (!shouldTranslate(series, source.comic_info.category, settings, this.config.autoTranslateTag)) return;

		if (await fs.exists(path.join(getDestination(source.comic_info, this.config.localDir), "completed"))) {
			if (this.failures.delete(id)) this.persist();
			return;
		}

		const failure = this.failures.get(id);
		if (failure) {
			if (failure.nextRetryAt === null || this.now() < Date.parse(failure.nextRetryAt)) return;
		}

		const pages = (await listImages(source.path)).length;
		if (pages === 0) return;

		// Re-check after the awaits above: another caller may have enqueued it meanwhile.
		if (this.queuedIds.has(id)) return;
		this.enqueue({ id, path: source.path, series, chapter: title, pages });
	}

	private enqueue(item: QueueItem): void {
		this.queuedIds.add(item.id);
		this.queue.push(item);
		console.log(`[watcher] queued ${item.series}/${item.chapter} (${item.pages} pages)`);
	}

	private startWorker(): void {
		if (this.worker || this.stopping) return;
		this.worker = this.runWorker().finally(() => {
			this.worker = null;
		});
	}

	/** Wait for active producers, their worker, and the last serialized state write. */
	async idle(): Promise<void> {
		for (;;) {
			const saving = this.saving;
			await Promise.allSettled([this.scan, this.worker, ...this.retries, saving]);
			if (!this.scan && !this.worker && !this.retries.size && saving === this.saving) return;
		}
	}

	shutdown(): Promise<void> {
		this.stopping = true;
		this.paused = false;
		this.wake();
		return this.idle();
	}

	private async runWorker(): Promise<void> {
		while (true) {
			await this.waitWhilePaused();
			if (this.stopping) return;
			const item = this.queue.shift();
			if (!item) return;
			await this.process(item);
		}
	}

	private async process(item: QueueItem): Promise<void> {
		const startedAt = this.now();
		this.current = {
			id: item.id,
			path: item.path,
			series: item.series,
			chapter: item.chapter,
			page: 0,
			pages: item.pages,
			startedAt: new Date(startedAt).toISOString(),
		};
		this.skipCurrent = false;
		let pagesDone = 0;

		try {
			const source = await getExtensionSource(item.path);
			await convertToLocalSource(this.config.translator, source, {
				localDir: this.config.localDir,
				tempDir: this.config.tempDir,
				beforePage: async (index, total) => {
					if (this.current) {
						this.current.page = index + 1;
						this.current.pages = total;
					}
					await this.checkpoint();
				},
				afterPage: (index) => {
					pagesDone = index + 1;
				},
				beforeCommit: async () => {
					if (this.skipCurrent) throw new SkippedError("skipped");
					if (this.stopping) throw new StoppedError("shutting down");
				},
			});

			this.translatorReachable = true;
			const finished = this.now();
			this.failures.delete(item.id);
			this.recent.unshift({
				id: item.id,
				series: item.series,
				chapter: item.chapter,
				pages: pagesDone,
				finishedAt: new Date(finished).toISOString(),
				secondsPerPage: pagesDone ? Math.round(((finished - startedAt) / 1000 / pagesDone) * 10) / 10 : 0,
			});
			this.recent.length = Math.min(this.recent.length, RECENT_LIMIT);
			console.log(`[watcher] translated ${item.series}/${item.chapter}`);
		} catch (error) {
			if (error instanceof SkippedError) {
				this.skipped.set(item.id, { id: item.id, path: item.path, series: item.series, chapter: item.chapter });
				console.log(`[watcher] skipped ${item.series}/${item.chapter}`);
			} else if (error instanceof StoppedError) {
				console.log(
					`[watcher] stopped during ${item.series}/${item.chapter}; it will be translated again on the next start`,
				);
			} else {
				this.recordFailure(item, error);
			}
		} finally {
			this.queuedIds.delete(item.id);
			this.current = null;
			this.skipCurrent = false;
			this.persist();
		}
	}

	private recordFailure(item: QueueItem, error: unknown): void {
		if (error instanceof TypeError || (error as { code?: string })?.code === "ConnectionRefused") {
			this.translatorReachable = false;
		}
		const previous = this.failures.get(item.id);
		const attempts = (previous?.attempts ?? 0) + 1;
		const nowMs = this.now();
		const delay =
			attempts < this.maxAttempts ? this.retryDelays[Math.min(attempts - 1, this.retryDelays.length - 1)] : undefined;
		const record: FailureRecord = {
			id: item.id,
			path: item.path,
			series: item.series,
			chapter: item.chapter,
			error: error instanceof Error ? `${error.name}: ${error.message}` : String(error),
			attempts,
			lastAttemptAt: new Date(nowMs).toISOString(),
			nextRetryAt: delay === undefined ? null : new Date(nowMs + delay * 1000).toISOString(),
		};
		this.failures.set(item.id, record);
		console.error(
			`[watcher] ${item.series}/${item.chapter} failed (attempt ${attempts}): ${record.error}` +
				(record.nextRetryAt ? `; retrying at ${record.nextRetryAt}` : "; no more automatic retries"),
		);
	}

	/** Between pages: hold while paused, abort if the current chapter was skipped. */
	private async checkpoint(): Promise<void> {
		await this.waitWhilePaused();
		if (this.skipCurrent) throw new SkippedError("skipped");
		if (this.stopping) throw new StoppedError("shutting down");
	}

	private async waitWhilePaused(): Promise<void> {
		while (this.paused && !this.skipCurrent) {
			await new Promise<void>((resolve) => this.resumeWaiters.push(resolve));
		}
	}

	private wake(): void {
		const waiters = this.resumeWaiters;
		this.resumeWaiters = [];
		for (const resolve of waiters) resolve();
	}

	private persist(): void {
		const snapshot = {
			version: 1 as const,
			failures: [...this.failures.values()],
			recent: this.recent.slice(0, RECENT_LIMIT),
			skipped: [...this.skipped.values()],
		};
		this.saving = this.saving
			.then(() => saveState(this.config.statePath, snapshot))
			.catch((error) => console.error("[watcher] cannot save state:", error));
	}

	/** Resolves once every pending state write has finished. */
	async flush(): Promise<void> {
		await this.saving;
	}

	// ---- control API ----

	pause(): ActionResult {
		if (this.stopping) return stoppingResult;
		this.paused = true;
		return { ok: true };
	}

	resume(): ActionResult {
		if (this.stopping) return stoppingResult;
		this.paused = false;
		this.wake();
		this.startWorker();
		return { ok: true };
	}

	/** Moves a failed (or skipped) chapter out of the failures list and back into the queue. */
	retry(id: string): Promise<ActionResult> {
		if (this.stopping) return Promise.resolve(stoppingResult);
		const pending = this.retryChapter(id).finally(() => this.retries.delete(pending));
		this.retries.add(pending);
		return pending;
	}

	private async retryChapter(id: string): Promise<ActionResult> {
		if (this.queuedIds.has(id)) return { ok: false, status: 409, error: "already queued" };
		const failure = this.failures.get(id);
		const skipped = this.skipped.get(id);
		const entry = failure ?? skipped;
		if (!entry) return { ok: false, status: 404, error: "not found" };

		const pages = (await listImages(entry.path).catch(() => [])).length;
		if (this.stopping) return stoppingResult;
		if (this.queuedIds.has(id)) return { ok: false, status: 409, error: "already queued" };
		// A manual retry starts a fresh cycle of automatic attempts.
		this.failures.delete(id);
		this.skipped.delete(id);
		this.enqueue({ id, path: entry.path, series: entry.series, chapter: entry.chapter, pages });
		this.persist();
		this.startWorker();
		return { ok: true };
	}

	/** Downloaded chapters of one series (exact name), in chapter order. Chapters without pages are left out. */
	async chapters(series: string): Promise<ChapterInfo[]> {
		const result: ChapterInfo[] = [];
		for (const chapterPath of await this.listChapterDirs()) {
			const found = await this.readChapter(chapterPath);
			if (!found || found.item.series !== series) continue;
			const { id, chapter, pages } = found.item;
			result.push({ id, chapter, pages, translated: found.translated });
		}
		return result.sort((a, b) => byChapterName.compare(a.chapter, b.chapter));
	}

	private async readChapter(chapterPath: string): Promise<{ item: QueueItem; translated: boolean } | null> {
		try {
			const source = await getExtensionSource(chapterPath);
			const pages = (await listImages(chapterPath)).length;
			if (pages === 0) return null;
			const { series, title } = source.comic_info;
			return {
				item: { id: chapterId(chapterPath), path: chapterPath, series, chapter: title, pages },
				translated: await fs.exists(path.join(getDestination(source.comic_info, this.config.localDir), "completed")),
			};
		} catch (error) {
			console.error(`[watcher] cannot read ${chapterPath}:`, error);
			return null;
		}
	}

	/**
	 * Queues the given chapters whatever the selection rules say, including ones that are already
	 * translated. A translated chapter keeps its published pages until the new translation is complete.
	 */
	translate(ids: string[]): Promise<ActionResult> {
		if (this.stopping) return Promise.resolve(stoppingResult);
		const pending = this.translateChapters([...new Set(ids)]).finally(() => this.retries.delete(pending));
		this.retries.add(pending);
		return pending;
	}

	private async translateChapters(ids: string[]): Promise<ActionResult> {
		const paths = new Map<string, string>();
		for (const chapterPath of await this.listChapterDirs()) paths.set(chapterId(chapterPath), chapterPath);

		const items: QueueItem[] = [];
		const unknown: string[] = [];
		for (const id of ids) {
			const chapterPath = paths.get(id);
			const found = chapterPath ? await this.readChapter(chapterPath) : null;
			if (found) items.push(found.item);
			else unknown.push(id);
		}
		if (this.stopping) return stoppingResult;
		if (unknown.length) {
			return { ok: false, status: 404, error: `unknown chapters: ${unknown.join(", ")}`, unknown };
		}

		// No awaits from here on, so a scan cannot queue the same chapter in between.
		let queued = 0;
		for (const item of items) {
			if (this.queuedIds.has(item.id)) continue;
			this.failures.delete(item.id);
			this.skipped.delete(item.id);
			this.enqueue(item);
			queued++;
		}
		if (queued) {
			this.persist();
			this.startWorker();
		}
		return { ok: true };
	}

	/** Drops a waiting chapter, or stops the running one after its current page. */
	skip(id: string): ActionResult {
		if (this.stopping) return stoppingResult;
		if (this.current?.id === id) {
			this.skipCurrent = true;
			this.wake();
			return { ok: true };
		}
		const index = this.queue.findIndex((item) => item.id === id);
		if (index === -1) return { ok: false, status: 404, error: "not in queue" };
		const [item] = this.queue.splice(index, 1);
		this.queuedIds.delete(id);
		this.skipped.set(id, { id, path: item!.path, series: item!.series, chapter: item!.chapter });
		this.persist();
		return { ok: true };
	}

	isAlive(): boolean {
		const reference = this.lastTickAt ?? this.startedAt;
		return this.now() - reference < this.config.tickSeconds * 3 * 1000;
	}

	status(): Status {
		const state: WatcherState = this.paused
			? "paused"
			: this.current
				? "translating"
				: this.translatorReachable || !this.config.translator.ping
					? "idle"
					: "error";

		const current = this.current
			? {
					id: this.current.id,
					series: this.current.series,
					chapter: this.current.chapter,
					page: this.current.page,
					pages: this.current.pages,
					startedAt: this.current.startedAt,
				}
			: null;

		return {
			state,
			current,
			queue: this.queue.map(({ id, series, chapter, pages }) => ({ id, series, chapter, pages })),
			failures: [...this.failures.values()].map(
				({ id, series, chapter, error, attempts, lastAttemptAt, nextRetryAt }) => ({
					id,
					series,
					chapter,
					error,
					attempts,
					lastAttemptAt,
					nextRetryAt,
				}),
			),
			recent: this.recent.slice(0, RECENT_LIMIT),
			translatorReachable: this.translatorReachable,
		};
	}
}

const stoppingResult = { ok: false, status: 503, error: "shutting down" } as const;

async function readDirs(dir: string): Promise<string[]> {
	const entries = await fs.readdir(dir, { withFileTypes: true });
	return entries.filter((entry) => entry.isDirectory()).map((entry) => entry.name);
}

/** Chapter folders and CBZ files of one series. */
async function readChapterEntries(dir: string): Promise<string[]> {
	const entries = await fs.readdir(dir, { withFileTypes: true });
	return entries
		.filter((entry) => entry.isDirectory() || (entry.isFile() && isCbz(entry.name)))
		.map((entry) => entry.name);
}
