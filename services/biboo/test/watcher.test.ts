import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import fs from "fs/promises";
import path from "path";

import { createApi } from "../src/api";
import { BlankPageError, UnsupportedImageError, inspectImage } from "../src/image";
import { loadState } from "../src/state";
import { getDestination } from "../src/suwayomi";
import {
	addCbzChapter,
	addChapter,
	createFixture,
	createWatcher,
	drain,
	exists,
	gatedTranslator,
	png,
	until,
	type Fixture,
} from "./helpers";

const MOCK_PORT = 8192;

let fixture: Fixture;
beforeEach(async () => {
	fixture = await createFixture();
});
afterEach(async () => {
	await fixture.cleanup();
});

describe("blank-output guard (real HTTP translator client against a mock translator)", () => {
	let size = { width: 1, height: 1 };
	let server: ReturnType<typeof Bun.serve>;

	beforeEach(() => {
		server = Bun.serve({
			port: MOCK_PORT,
			hostname: "127.0.0.1",
			fetch: async (request) => {
				if (new URL(request.url).pathname !== "/translate/image") return new Response("ok");
				const body = (await request.json()) as { image: string };
				expect(body.image.startsWith("data:image/png;base64,")).toBe(true);
				return new Response(png(size.width, size.height), { headers: { "content-type": "image/png" } });
			},
		});
	});
	afterEach(() => server.stop(true));

	test("1x1 output is rejected, nothing is written, chapter is retried; full-size output completes the chapter", async () => {
		const configPath = path.join(fixture.root, "translator-config.json");
		await Bun.write(configPath, JSON.stringify({ translator: { translator: "sugoi" } }));
		let clock = Date.parse("2026-12-14T10:00:00Z");
		const make = () =>
			createWatcher(fixture, createApi(`http://127.0.0.1:${MOCK_PORT}`, configPath), { now: () => clock });

		const series = "Biboo Repro";
		await addChapter(fixture, { series, title: "Chapter 1", pages: 2 });
		const destination = path.join(fixture.localDir, series, "Chapter 1");

		// 1x1 white placeholder: the upstream bug.
		size = { width: 1, height: 1 };
		let watcher = make();
		await watcher.init();
		const scanning = watcher.tick();
		await watcher.idle();
		expect((await loadState(fixture.statePath)).failures[0]?.attempts).toBe(1);
		await scanning;

		expect(await exists(path.join(destination, "completed"))).toBe(false);
		expect(await exists(destination)).toBe(false);
		expect(await exists(path.join(fixture.localDir, series, "cover.jpg"))).toBe(false);
		let status = watcher.status();
		expect(status.failures).toHaveLength(1);
		expect(status.failures[0]!.attempts).toBe(1);
		expect(status.failures[0]!.error).toContain("BlankPageError");
		expect(status.failures[0]!.nextRetryAt).toBe("2026-12-14T10:01:00.000Z");

		// Not retried before the backoff has passed, and the failure survives a restart.
		watcher = make();
		await watcher.init();
		await watcher.tick();
		expect(watcher.status().queue).toHaveLength(0);
		expect((await loadState(fixture.statePath)).failures).toHaveLength(1);

		// After the backoff, with the translator fixed, the chapter completes.
		clock += 61_000;
		size = { width: 764, height: 1200 };
		await watcher.tick();
		await watcher.idle();

		expect(await exists(path.join(destination, "completed"))).toBe(true);
		expect((await fs.readdir(destination)).sort()).toEqual(["001.png.png", "002.png.png", "completed"]);
		expect(inspectImage(new Uint8Array(await Bun.file(path.join(destination, "001.png.png")).arrayBuffer()))).toEqual({
			format: "png",
			width: 764,
			height: 1200,
		});
		expect(await exists(path.join(fixture.localDir, series, "cover.jpg"))).toBe(true);
		const details = await Bun.file(path.join(fixture.localDir, series, "details.json")).json();
		expect(details.title).toBe(series);
		expect(details.series).toBe(series);
		status = watcher.status();
		expect(status.failures).toHaveLength(0);
		expect(status.recent[0]).toMatchObject({ series, chapter: "Chapter 1", pages: 2 });
		expect(
			(await exists(fixture.tempDir))
				? (await fs.readdir(fixture.tempDir, { recursive: true })).filter((f) => f.endsWith(".png"))
				: [],
		).toEqual([]);
	});
});

describe("retries", () => {
	test("after 3 failed attempts a chapter stays in failures, and other chapters still run", async () => {
		let clock = 0;
		const translator = {
			async translate(image: Blob & { name?: string }) {
				if (image.name?.includes("Broken")) return new Blob([png(1, 1)], { type: "image/png" });
				return new Blob([png(800, 1200)], { type: "image/png" });
			},
		};
		const watcher = createWatcher(fixture, translator as never, { now: () => clock });
		await watcher.init();
		await addChapter(fixture, { series: "Broken", title: "Chapter 1", pages: 1 });
		await addChapter(fixture, { series: "Fine", title: "Chapter 1", pages: 1 });

		const delays = [60_000, 300_000];
		for (let attempt = 1; attempt <= 3; attempt++) {
			await watcher.tick();
			await watcher.idle();
			clock += delays[attempt - 1] ?? 3_600_000;
		}
		await watcher.tick();
		const status = watcher.status();
		expect(status.queue).toHaveLength(0);
		expect(status.failures).toHaveLength(1);
		expect(status.failures[0]).toMatchObject({ series: "Broken", attempts: 3, nextRetryAt: null });
		expect(status.recent.map((r) => r.series)).toEqual(["Fine"]);
	});
});

describe("queue de-duplication", () => {
	test("two ticks over the same pending chapter enqueue it once", async () => {
		const gate = gatedTranslator();
		const watcher = createWatcher(fixture, gate.api);
		await watcher.init();
		await addChapter(fixture, { series: "Spy", title: "Chapter 12", pages: 3 });
		await addChapter(fixture, { series: "Spy", title: "Chapter 13", pages: 3 });

		watcher.pause(); // keep both chapters waiting in the queue
		await watcher.tick();
		await watcher.tick();
		await Promise.all([watcher.tick(), watcher.tick()]);
		expect(
			watcher
				.status()
				.queue.map((q) => q.chapter)
				.sort(),
		).toEqual(["Chapter 12", "Chapter 13"]);

		// Running chapters are not re-added either.
		watcher.resume();
		await Bun.sleep(20);
		await watcher.tick();
		const status = watcher.status();
		expect(status.current).not.toBeNull();
		expect(status.queue).toHaveLength(1);
		expect(status.queue[0]!.id).not.toBe(status.current!.id);
		await drain(watcher, gate);
	});
});

describe("shutdown", () => {
	test("stops after the page in flight, records no failure, saves state, and requeues the chapter on the next start", async () => {
		const gate = gatedTranslator();
		const watcher = createWatcher(fixture, gate.api);
		await watcher.init();
		await addChapter(fixture, { series: "Spy", title: "Chapter 12", pages: 3 });
		await addChapter(fixture, { series: "Spy", title: "Chapter 13", pages: 3 });

		await watcher.tick();
		await until(() => gate.waiting === 1);
		const stopped = watcher.shutdown();
		gate.release(); // the page in flight finishes; no further page starts
		await stopped;

		expect(gate.calls).toBe(1);
		const status = watcher.status();
		expect(status.current).toBeNull();
		expect(status.failures).toHaveLength(0);
		expect(await exists(path.join(fixture.localDir, "Spy", "Chapter 12", "completed"))).toBe(false);
		const saved = await loadState(fixture.statePath);
		expect(saved.failures).toHaveLength(0);
		expect(saved.skipped).toHaveLength(0);
		expect(watcher.resume()).toMatchObject({ ok: false, status: 503 });
		await watcher.tick();
		expect(gate.calls).toBe(1);

		const next = createWatcher(fixture, gate.api);
		await next.init();
		next.pause();
		await next.tick();
		expect(
			next
				.status()
				.queue.map((q) => q.chapter)
				.sort(),
		).toEqual(["Chapter 12", "Chapter 13"]);
		await next.shutdown();
	});
});

describe("output folder names", () => {
	test("names that would escape or collapse the chapter folder are refused", () => {
		const info = (series: string, title: string) => ({ series, title }) as never;
		expect(getDestination(info("Spy x Family", "Chapter 1"), "/data/local")).toBe(
			path.join("/data/local", "Spy x Family", "Chapter 1"),
		);
		for (const [series, title] of [
			["Spy", ""],
			["Spy", " "],
			["..", "local"],
			["Spy", ".."],
			["Spy", "."],
			["a/b", "c"],
			["a", "b\\c"],
			["", "c"],
		]) {
			expect(() => getDestination(info(series!, title!), "/data/local")).toThrow("unusable series or chapter name");
		}
	});
});

describe("image inspection", () => {
	test("reads PNG, JPEG and WebP sizes and rejects unknown or mismatched data", () => {
		const jpeg = new Uint8Array([
			0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x04, 0xb0, 0x02, 0xfc, 0x03,
		]);
		expect(inspectImage(jpeg, "image/jpeg")).toEqual({ format: "jpeg", width: 764, height: 1200 });

		const vp8x = new Uint8Array(30);
		vp8x.set(new TextEncoder().encode("RIFF"), 0);
		vp8x.set(new TextEncoder().encode("WEBPVP8X"), 8);
		vp8x.set([763 & 0xff, 763 >> 8, 0, 1199 & 0xff, 1199 >> 8, 0], 24);
		expect(inspectImage(vp8x, "image/webp")).toEqual({ format: "webp", width: 764, height: 1200 });

		expect(() => inspectImage(new TextEncoder().encode("<html>error</html>"), "text/html")).toThrow(
			UnsupportedImageError,
		);
		expect(() => inspectImage(png(800, 1200), "image/jpeg")).toThrow(UnsupportedImageError);
		expect(() => inspectImage(png(800, 1200), "image/png")).not.toThrow();
		expect(new BlankPageError(1, 1).message).toContain("1x1");
	});
});

describe("CBZ downloads", () => {
	test("a chapter downloaded as CBZ is found, translated page by page in order, and published as a folder", async () => {
		const seen: number[] = [];
		const translator = {
			async translate(image: Blob) {
				// The fixture's page n is 40+n pixels wide; remember the order pages arrive in.
				const bytes = new Uint8Array(await image.arrayBuffer());
				seen.push(inspectImage(bytes, image.type).width - 40);
				return new Blob([png(800, 1200)], { type: "image/png" });
			},
		};
		const watcher = createWatcher(fixture, translator as never);
		await watcher.init();
		await addCbzChapter(fixture, { series: "Zipped", title: "Chapter 4", pages: 3, pageDir: "pages/" });
		await addChapter(fixture, { series: "Zipped", title: "Chapter 5", pages: 1 });

		await watcher.tick();
		await watcher.idle();

		// The folder chapter's page is 40 wide (0 here); the CBZ's pages arrive as 1, 2, 3.
		expect(seen.filter((n) => n > 0)).toEqual([1, 2, 3]);
		const out = path.join(fixture.localDir, "Zipped", "Chapter 4");
		expect(await exists(path.join(out, "completed"))).toBe(true);
		expect((await fs.readdir(out)).sort()).toEqual(["001.png.png", "002.png.png", "003.png.png", "completed"]);
		expect(
			watcher
				.status()
				.recent.map((r) => r.chapter)
				.sort(),
		).toEqual(["Chapter 4", "Chapter 5"]);
		expect(watcher.status().failures).toHaveLength(0);

		// Listed like any other chapter, and counted once translated.
		const chapters = await watcher.chapters("Zipped");
		expect(chapters.map((c) => [c.chapter, c.pages, c.translated])).toEqual([
			["Chapter 4", 3, true],
			["Chapter 5", 1, true],
		]);
		expect(await watcher.translatedCounts()).toEqual({ Zipped: [2, 4] });
	});

	test("a CBZ without ComicInfo.xml is reported and skipped, not queued", async () => {
		const watcher = createWatcher(fixture, gatedTranslator().api);
		await watcher.init();
		const dir = path.join(fixture.lookupDir, "Test Source (JA)", "Odd");
		await fs.mkdir(dir, { recursive: true });
		const { zipSync } = await import("fflate");
		await Bun.write(path.join(dir, "Chapter 1.cbz"), zipSync({ "001.png": png(40, 60) }));
		await watcher.tick();
		expect(watcher.status().queue).toHaveLength(0);
	});
});
