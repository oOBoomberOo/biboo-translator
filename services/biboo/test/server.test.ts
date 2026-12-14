import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import fs from "fs/promises";
import path from "path";

import { startServer } from "../src/server";
import { loadState } from "../src/state";
import { chapterId, type Status, type Watcher } from "../src/watcher";
import {
	addChapter,
	createFixture,
	createWatcher,
	drain,
	exists,
	gatedTranslator,
	until,
	type Fixture,
} from "./helpers";

const PORT = 8194;
const base = `http://127.0.0.1:${PORT}`;

let fixture: Fixture;
let watcher: Watcher;
let gate: ReturnType<typeof gatedTranslator>;
let server: ReturnType<typeof startServer>;

const status = async (): Promise<Status> => (await fetch(`${base}/status`)).json() as Promise<Status>;
const post = (p: string) => fetch(`${base}${p}`, { method: "POST" });
const translate = (ids: string[]) => fetch(`${base}/translate`, { method: "POST", body: JSON.stringify({ ids }) });

beforeEach(async () => {
	fixture = await createFixture();
	gate = gatedTranslator();
	watcher = createWatcher(fixture, gate.api, { maxAttempts: 1 });
	await watcher.init();
	server = startServer(watcher, PORT, "127.0.0.1");
});

afterEach(async () => {
	await server.stop(true);
	await drain(watcher, gate);
	await fixture.cleanup();
});

describe("status API", () => {
	test("GET /status and /health respond with JSON", async () => {
		const health = await fetch(`${base}/health`);
		expect(health.status).toBe(200);
		expect(await health.json()).toEqual({ ok: true });

		const s = await status();
		expect(s).toMatchObject({ state: "idle", current: null, queue: [], failures: [], recent: [] });
		expect((await fetch(`${base}/nope`)).status).toBe(404);
		expect((await fetch(`${base}/pause`)).status).toBe(405);
	});

	test("pause finishes the current page and holds; resume continues", async () => {
		await addChapter(fixture, { series: "Spy", title: "Chapter 12", pages: 3 });
		await watcher.tick();
		await until(() => gate.waiting === 1);
		expect(await status()).toMatchObject({
			state: "translating",
			current: { series: "Spy", chapter: "Chapter 12", page: 1, pages: 3 },
		});

		expect((await post("/pause")).status).toBe(200);
		expect((await status()).state).toBe("paused");
		gate.release(); // page 1 finishes
		await Bun.sleep(50);
		expect(gate.calls).toBe(1); // page 2 has not started
		expect((await status()).current).toMatchObject({ page: 2 });

		expect((await post("/resume")).status).toBe(200);
		await until(() => gate.waiting === 1 && gate.calls === 2);
		gate.release();
		await until(() => gate.waiting === 1);
		gate.release();
		await watcher.idle();

		const s = await status();
		expect(s.state).toBe("idle");
		expect(s.recent[0]).toMatchObject({ series: "Spy", chapter: "Chapter 12", pages: 3 });
		expect(await exists(path.join(fixture.localDir, "Spy", "Chapter 12", "completed"))).toBe(true);
	});

	test("skip drops a queued chapter and it is not re-added on the next tick", async () => {
		await addChapter(fixture, { series: "A", title: "Chapter 1", pages: 1 });
		await addChapter(fixture, { series: "B", title: "Chapter 1", pages: 1 });
		await post("/pause");
		await watcher.tick();
		const queued = (await status()).queue;
		expect(queued).toHaveLength(2);

		const target = queued.find((q) => q.series === "B")!;
		expect((await post(`/skip/${target.id}`)).status).toBe(200);
		expect((await status()).queue.map((q) => q.series)).toEqual(["A"]);
		await watcher.tick();
		expect((await status()).queue.map((q) => q.series)).toEqual(["A"]);
		expect((await post(`/skip/${target.id}`)).status).toBe(404);
	});

	test("skip on the running chapter stops it after the current page without completing it", async () => {
		await addChapter(fixture, { series: "Spy", title: "Chapter 12", pages: 3 });
		await watcher.tick();
		await until(() => gate.waiting === 1);
		const { current } = await status();

		expect((await post(`/skip/${current!.id}`)).status).toBe(200);
		gate.release();
		await watcher.idle();

		expect(gate.calls).toBe(1);
		const s = await status();
		expect(s).toMatchObject({ state: "idle", current: null, queue: [], failures: [] });
		expect(await exists(path.join(fixture.localDir, "Spy", "Chapter 12"))).toBe(false);
	});

	test("retry moves a failure back into the queue and it can complete", async () => {
		await addChapter(fixture, { series: "Spy", title: "Chapter 12", pages: 1 });
		gate.failNext(new Error("translator down"));
		await watcher.tick();
		await watcher.idle();

		let s = await status();
		expect(s.failures).toHaveLength(1);
		expect(s.failures[0]).toMatchObject({
			series: "Spy",
			chapter: "Chapter 12",
			attempts: 1,
			error: "Error: translator down",
		});
		await watcher.tick();
		expect((await status()).queue).toHaveLength(0); // maxAttempts reached: waits for a manual retry

		gate.failNext(null);
		await post("/pause");
		expect((await post(`/retry/${s.failures[0]!.id}`)).status).toBe(200);
		s = await status();
		expect(s.failures).toHaveLength(0);
		expect(s.queue).toMatchObject([{ series: "Spy", chapter: "Chapter 12", pages: 1 }]);
		expect((await post(`/retry/${s.queue[0]!.id}`)).status).toBe(409);

		await post("/resume");
		await until(() => gate.waiting === 1);
		gate.release();
		await watcher.idle();
		expect((await status()).recent).toHaveLength(1);
		expect((await post("/retry/unknown")).status).toBe(404);
	});

	test("POST /scan scans now; requests during a scan run exactly one more scan after it", async () => {
		let pings = 0;
		const held: (() => void)[] = [];
		gate.api.ping = async () => {
			pings++;
			await new Promise<void>((resolve) => held.push(resolve));
			return true;
		};
		await post("/pause");

		expect((await post("/scan")).status).toBe(202);
		await until(() => held.length === 1);
		expect((await post("/scan")).status).toBe(202);
		expect((await post("/scan")).status).toBe(202);
		expect(pings).toBe(1);

		// A chapter that arrives after the first scan listed the folder is found by the follow-up scan.
		held.shift()!();
		await until(() => held.length === 1);
		expect(pings).toBe(2);
		await addChapter(fixture, { series: "Spy", title: "Chapter 12", pages: 1 });
		held.shift()!();
		await until(() => watcher.status().queue.length === 1);
		await Bun.sleep(30);
		expect(pings).toBe(2);
		expect(held).toHaveLength(0);
		expect((await fetch(`${base}/scan`)).status).toBe(405);
	});

	test("GET /chapters lists the downloaded chapters of one series in chapter order", async () => {
		const ten = await addChapter(fixture, { series: "Spy", title: "Chapter 10", pages: 3 });
		const two = await addChapter(fixture, { series: "Spy", title: "Chapter 2", pages: 2 });
		const one = await addChapter(fixture, { series: "Spy", title: "Chapter 1", pages: 1 });
		await addChapter(fixture, { series: "Spy x Family", title: "Chapter 1", pages: 1 });
		await addChapter(fixture, { series: "Spy", title: "Chapter 3", pages: 0 });
		await fs.mkdir(path.join(fixture.localDir, "Spy", "Chapter 1"), { recursive: true });
		await fs.writeFile(path.join(fixture.localDir, "Spy", "Chapter 1", "completed"), "");
		await Bun.write(path.join(fixture.localDir, "Spy", "Chapter 2", "001.png.png"), "unfinished");

		const response = await fetch(`${base}/chapters?series=${encodeURIComponent("Spy")}`);
		expect(response.status).toBe(200);
		expect(await response.json()).toEqual([
			{ id: chapterId(one), chapter: "Chapter 1", pages: 1, translated: true },
			{ id: chapterId(two), chapter: "Chapter 2", pages: 2, translated: false },
			{ id: chapterId(ten), chapter: "Chapter 10", pages: 3, translated: false },
		]);
		expect(await (await fetch(`${base}/chapters?series=Nope`)).json()).toEqual([]);
		expect((await fetch(`${base}/chapters`)).status).toBe(400);
	});

	test("POST /translate queues chapters whatever the rules say and clears their skipped record", async () => {
		await Bun.write(fixture.settingsPath, JSON.stringify({ excludedSeries: ["Off"] }));
		const first = chapterId(await addChapter(fixture, { series: "Off", title: "Chapter 1", pages: 1 }));
		const second = chapterId(await addChapter(fixture, { series: "Off", title: "Chapter 2", pages: 1 }));
		await post("/pause");
		await watcher.tick();
		expect((await status()).queue).toHaveLength(0);

		const unknown = await translate([first, "nope", "also-nope"]);
		expect(unknown.status).toBe(404);
		expect(await unknown.json()).toEqual({
			ok: false,
			error: "unknown chapters: nope, also-nope",
			unknown: ["nope", "also-nope"],
		});
		expect((await status()).queue).toHaveLength(0);

		expect((await translate([first])).status).toBe(202);
		expect((await status()).queue.map((q) => q.id)).toEqual([first]);
		// Already queued ids are ignored; the rest is still queued.
		expect((await translate([second, first, second])).status).toBe(202);
		expect((await status()).queue.map((q) => q.id)).toEqual([first, second]);

		expect((await post(`/skip/${second}`)).status).toBe(200);
		await watcher.flush();
		expect((await loadState(fixture.statePath)).skipped.map((s) => s.id)).toEqual([second]);
		expect((await translate([second])).status).toBe(202);
		expect((await status()).queue.map((q) => q.id)).toEqual([first, second]);
		await watcher.flush();
		expect((await loadState(fixture.statePath)).skipped).toEqual([]);

		for (const body of ["not json", JSON.stringify({ ids: "x" }), JSON.stringify({ ids: [1] })]) {
			expect((await fetch(`${base}/translate`, { method: "POST", body })).status).toBe(400);
		}
	});

	test("POST /translate on a translated chapter keeps the old pages until the new translation is complete", async () => {
		const id = chapterId(await addChapter(fixture, { series: "Spy", title: "Chapter 12", pages: 2 }));
		const destination = path.join(fixture.localDir, "Spy", "Chapter 12");
		await Bun.write(path.join(destination, "old-page.png"), "old");
		await Bun.write(path.join(destination, "completed"), "");
		await watcher.tick();
		await watcher.idle();
		expect(gate.calls).toBe(0); // translated chapters are left alone by the scan

		expect((await translate([id])).status).toBe(202);
		await until(() => gate.waiting === 1);
		gate.release();
		await until(() => gate.waiting === 1 && gate.calls === 2);
		expect((await fs.readdir(destination)).sort()).toEqual(["completed", "old-page.png"]);

		gate.release();
		await watcher.idle();
		expect((await fs.readdir(destination)).sort()).toEqual(["001.png.png", "002.png.png", "completed"]);
		expect((await status()).recent[0]).toMatchObject({ id, pages: 2 });
	});

	test("a failed forced translation of a translated chapter leaves the published pages in place", async () => {
		const id = chapterId(await addChapter(fixture, { series: "Spy", title: "Chapter 12", pages: 1 }));
		const destination = path.join(fixture.localDir, "Spy", "Chapter 12");
		await Bun.write(path.join(destination, "old-page.png"), "old");
		await Bun.write(path.join(destination, "completed"), "");

		gate.failNext(new Error("translator down"));
		expect((await translate([id])).status).toBe(202);
		await watcher.idle();
		expect((await status()).failures).toMatchObject([{ id, attempts: 1 }]);
		expect((await fs.readdir(destination)).sort()).toEqual(["completed", "old-page.png"]);
		gate.failNext(null);

		// Asking again clears the failure record and queues the chapter.
		await post("/pause");
		expect((await translate([id])).status).toBe(202);
		expect(await status()).toMatchObject({ failures: [], queue: [{ id }] });
	});
});
