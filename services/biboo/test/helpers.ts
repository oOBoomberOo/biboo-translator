import fs from "fs/promises";
import os from "os";
import path from "path";

import { zipSync } from "fflate";

import type { TranslatorApi } from "../src/api";
import { Watcher, type WatcherConfig } from "../src/watcher";

/** Minimal PNG: signature, IHDR with the given size, IEND. Enough for the size check. */
export function png(width: number, height: number): Uint8Array<ArrayBuffer> {
	const chunk = (type: string, data: Uint8Array) => {
		const out = new Uint8Array(12 + data.length);
		const view = new DataView(out.buffer);
		view.setUint32(0, data.length);
		out.set(new TextEncoder().encode(type), 4);
		out.set(data, 8);
		view.setUint32(8 + data.length, Bun.hash.crc32(out.subarray(4, 8 + data.length)));
		return out;
	};
	const ihdr = new Uint8Array(13);
	const view = new DataView(ihdr.buffer);
	view.setUint32(0, width);
	view.setUint32(4, height);
	ihdr.set([8, 6, 0, 0, 0], 8); // 8-bit RGBA
	const parts = [
		new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
		chunk("IHDR", ihdr),
		chunk("IEND", new Uint8Array()),
	];
	const total = parts.reduce((n, p) => n + p.length, 0);
	const result = new Uint8Array(total);
	let offset = 0;
	for (const p of parts) {
		result.set(p, offset);
		offset += p.length;
	}
	return result;
}

export interface Fixture {
	root: string;
	lookupDir: string;
	localDir: string;
	tempDir: string;
	settingsPath: string;
	statePath: string;
	cleanup(): Promise<void>;
}

export async function createFixture(): Promise<Fixture> {
	const root = await fs.mkdtemp(path.join(os.tmpdir(), "biboo-test-"));
	const fixture = {
		root,
		lookupDir: path.join(root, "downloads", "mangas"),
		localDir: path.join(root, "local"),
		tempDir: path.join(root, "temp"),
		settingsPath: path.join(root, "config", "biboo-settings.json"),
		statePath: path.join(root, "data", "biboo-state.json"),
		cleanup: () => fs.rm(root, { recursive: true, force: true }),
	};
	await fs.mkdir(fixture.lookupDir, { recursive: true });
	return fixture;
}

/** Writes a downloaded chapter the way Suwayomi lays it out: <lookup>/<extension>/<manga>/<chapter>/ */
export async function addChapter(
	fixture: Fixture,
	options: { series: string; title: string; categories?: string[]; pages?: number; extension?: string },
): Promise<string> {
	const dir = path.join(fixture.lookupDir, options.extension ?? "Test Source (JA)", options.series, options.title);
	await fs.mkdir(dir, { recursive: true });
	const categories = options.categories?.length
		? `<ty:Categories>${options.categories.join(", ")}</ty:Categories>`
		: "";
	await Bun.write(
		path.join(dir, "ComicInfo.xml"),
		`<?xml version="1.0" encoding="utf-8"?>\n<ComicInfo xmlns:ty="http://www.w3.org/2001/XMLSchema"><Title>${options.title}</Title><Series>${options.series}</Series><Writer>A</Writer><Penciller>B</Penciller><Summary>S</Summary><Genre>Action, Comedy</Genre>${categories}</ComicInfo>`,
	);
	for (let i = 1; i <= (options.pages ?? 2); i++) {
		await Bun.write(path.join(dir, `${String(i).padStart(3, "0")}.png`), png(40, 60));
	}
	return dir;
}

/** The same chapter as `addChapter`, downloaded as `<chapter>.cbz` (Suwayomi's "download as CBZ"). */
export async function addCbzChapter(
	fixture: Fixture,
	options: { series: string; title: string; pages?: number; extension?: string; pageDir?: string },
): Promise<string> {
	const dir = path.join(fixture.lookupDir, options.extension ?? "Test Source (JA)", options.series);
	await fs.mkdir(dir, { recursive: true });
	const files: Record<string, Uint8Array> = {
		"ComicInfo.xml": new TextEncoder().encode(
			`<?xml version="1.0" encoding="utf-8"?>\n<ComicInfo><Title>${options.title}</Title><Series>${options.series}</Series></ComicInfo>`,
		),
	};
	// Written out of order: pages are read in page-number order, not archive order.
	for (let i = options.pages ?? 2; i >= 1; i--) {
		files[`${options.pageDir ?? ""}${String(i).padStart(3, "0")}.png`] = png(40 + i, 60);
	}
	const file = path.join(dir, `${options.title}.cbz`);
	await Bun.write(file, zipSync(files));
	return file;
}

export function createWatcher(
	fixture: Fixture,
	translator: TranslatorApi,
	overrides: Partial<WatcherConfig> = {},
): Watcher {
	return new Watcher({
		translator,
		lookupDir: fixture.lookupDir,
		localDir: fixture.localDir,
		tempDir: fixture.tempDir,
		settingsPath: fixture.settingsPath,
		statePath: fixture.statePath,
		autoTranslateTag: "Auto Translate",
		tickSeconds: 60,
		...overrides,
	});
}

/** A translator whose pages finish only when the test says so. */
export function gatedTranslator(output: () => Uint8Array<ArrayBuffer> = () => png(764, 1200)) {
	const pending: (() => void)[] = [];
	let calls = 0;
	let failWith: Error | null = null;
	const api: TranslatorApi = {
		async translate() {
			calls++;
			if (failWith) throw failWith;
			await new Promise<void>((resolve) => pending.push(resolve));
			return new Blob([output()], { type: "image/png" });
		},
	};
	return {
		api,
		get calls() {
			return calls;
		},
		get waiting() {
			return pending.length;
		},
		release() {
			pending.shift()?.();
		},
		failNext(error: Error | null) {
			failWith = error;
		},
	};
}

/** Lets every waiting page finish so the worker exits before the fixture is deleted. */
export async function drain(watcher: Watcher, gate: ReturnType<typeof gatedTranslator>): Promise<void> {
	watcher.resume();
	let done = false;
	const idle = watcher.idle().then(() => {
		done = true;
	});
	while (!done) {
		gate.release();
		await Bun.sleep(5);
	}
	await idle;
}

export async function until(condition: () => boolean, timeoutMs = 3000): Promise<void> {
	const deadline = Date.now() + timeoutMs;
	while (!condition()) {
		if (Date.now() > deadline) throw new Error("timed out waiting for condition");
		await Bun.sleep(5);
	}
}

export async function exists(p: string): Promise<boolean> {
	return fs.exists(p);
}
