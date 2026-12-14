import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import fs from "fs/promises";
import path from "path";

import { DEFAULT_SETTINGS, SettingsLoader, shouldTranslate, type SeriesSettings } from "../src/settings";
import { addChapter, createFixture, createWatcher, drain, gatedTranslator, type Fixture } from "./helpers";

const TAG = "Auto Translate";

describe("which series are translated", () => {
	const s = (
		translateNewSeriesByDefault: boolean,
		includedSeries: string[] = [],
		excludedSeries: string[] = [],
	): SeriesSettings => ({ translateNewSeriesByDefault, includedSeries, excludedSeries });

	const cases: [string, SeriesSettings, string[], boolean][] = [
		["default on, untouched series", s(true), [], true],
		["default on, excluded series", s(true, [], ["X"]), [], false],
		["default off, untouched series", s(false), [], false],
		["default off, included series", s(false, ["X"]), [], true],
		["default off, auto-translate category", s(false), [TAG], true],
		["default off, other category only", s(false), ["Reading"], false],
		["included wins over excluded", s(true, ["X"], ["X"]), [], true],
		["included wins over excluded with default off", s(false, ["X"], ["X"]), [], true],
		["excluded wins over category", s(true, [], ["X"]), [TAG], false],
		["excluded wins over category with default off", s(false, [], ["X"]), [TAG], false],
		["included wins over excluded and category", s(false, ["X"], ["X"]), [TAG], true],
		["exclusion is by exact series name", s(true, [], ["x"]), [], true],
	];

	test.each(cases)("%s", (_name, settings, categories, expected) => {
		expect(shouldTranslate("X", categories, settings, TAG)).toBe(expected);
	});
});

describe("settings file", () => {
	let fixture: Fixture;
	beforeEach(async () => {
		fixture = await createFixture();
	});
	afterEach(async () => {
		await fixture.cleanup();
	});

	test("missing or malformed file falls back to defaults and logs each problem once", async () => {
		const logs: string[] = [];
		const loader = new SettingsLoader(fixture.settingsPath, (m) => logs.push(m));

		expect(await loader.load()).toEqual({ ...DEFAULT_SETTINGS });
		expect(await loader.load()).toEqual({ ...DEFAULT_SETTINGS });
		expect(logs).toHaveLength(1);
		expect(logs[0]).toContain("not found");

		await fs.mkdir(path.dirname(fixture.settingsPath), { recursive: true });
		await Bun.write(fixture.settingsPath, "{ translateNewSeriesByDefault: false,");
		expect(await loader.load()).toEqual({ ...DEFAULT_SETTINGS });
		expect(await loader.load()).toEqual({ ...DEFAULT_SETTINGS });
		expect(logs).toHaveLength(2);
		expect(logs[1]).toContain("not valid JSON");

		await Bun.write(
			fixture.settingsPath,
			JSON.stringify({ translateNewSeriesByDefault: "no", includedSeries: ["A"], excludedSeries: [1] }),
		);
		expect(await loader.load()).toEqual({
			translateNewSeriesByDefault: true,
			includedSeries: ["A"],
			excludedSeries: [],
		});
		expect(logs).toHaveLength(3);

		await Bun.write(
			fixture.settingsPath,
			"\uFEFF" + JSON.stringify({ translateNewSeriesByDefault: false, includedSeries: [], excludedSeries: ["B"] }),
		);
		expect(await loader.load()).toEqual({
			translateNewSeriesByDefault: false,
			includedSeries: [],
			excludedSeries: ["B"],
		});
	});

	test("changes to the file apply on the next tick", async () => {
		const gate = gatedTranslator();
		const watcher = createWatcher(fixture, gate.api);
		await watcher.init();
		watcher.pause();
		await addChapter(fixture, { series: "Kept", title: "Chapter 1" });
		await addChapter(fixture, { series: "Dropped", title: "Chapter 1" });
		await fs.mkdir(path.dirname(fixture.settingsPath), { recursive: true });

		await Bun.write(
			fixture.settingsPath,
			JSON.stringify({ translateNewSeriesByDefault: false, includedSeries: ["Kept"], excludedSeries: [] }),
		);
		await watcher.tick();
		expect(watcher.status().queue.map((q) => q.series)).toEqual(["Kept"]);

		await Bun.write(
			fixture.settingsPath,
			JSON.stringify({ translateNewSeriesByDefault: true, includedSeries: [], excludedSeries: [] }),
		);
		await watcher.tick();
		expect(
			watcher
				.status()
				.queue.map((q) => q.series)
				.sort(),
		).toEqual(["Dropped", "Kept"]);
		await drain(watcher, gate);
	});
});
