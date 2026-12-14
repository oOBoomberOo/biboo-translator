import fs from "fs/promises";

/** Written by the desktop app; re-read on every tick so changes apply without a restart. */
export interface SeriesSettings {
	translateNewSeriesByDefault: boolean;
	includedSeries: string[];
	excludedSeries: string[];
}

export const DEFAULT_SETTINGS: Readonly<SeriesSettings> = Object.freeze({
	translateNewSeriesByDefault: true,
	includedSeries: [],
	excludedSeries: [],
});

function defaults(): SeriesSettings {
	return { translateNewSeriesByDefault: true, includedSeries: [], excludedSeries: [] };
}

function isStringArray(value: unknown): value is string[] {
	return Array.isArray(value) && value.every((v) => typeof v === "string");
}

/**
 * Loads the settings file, falling back to defaults when it is missing or
 * malformed. Each distinct problem is logged once, not on every tick.
 */
export class SettingsLoader {
	private lastProblem: string | null = null;

	constructor(
		private readonly filePath: string,
		private readonly log: (message: string) => void = console.warn,
	) {}

	async load(): Promise<SeriesSettings> {
		const { settings, problem } = await this.read();
		if (problem !== this.lastProblem) {
			if (problem) {
				this.log(`[settings] ${problem}; using defaults where needed`);
			} else if (this.lastProblem) {
				this.log(`[settings] ${this.filePath} is valid again`);
			}
			this.lastProblem = problem;
		}
		return settings;
	}

	private async read(): Promise<{ settings: SeriesSettings; problem: string | null }> {
		let text: string;
		try {
			text = await fs.readFile(this.filePath, "utf8");
		} catch (error) {
			const code = (error as NodeJS.ErrnoException).code;
			return {
				settings: defaults(),
				problem: code === "ENOENT" ? `${this.filePath} not found` : `cannot read ${this.filePath} (${code ?? error})`,
			};
		}

		let raw: unknown;
		try {
			raw = JSON.parse(text.replace(/^\uFEFF/, ""));
		} catch {
			return { settings: defaults(), problem: `${this.filePath} is not valid JSON` };
		}
		if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
			return { settings: defaults(), problem: `${this.filePath} is not a JSON object` };
		}

		const input = raw as Record<string, unknown>;
		const settings = defaults();
		const bad: string[] = [];

		if (input.translateNewSeriesByDefault !== undefined) {
			if (typeof input.translateNewSeriesByDefault === "boolean")
				settings.translateNewSeriesByDefault = input.translateNewSeriesByDefault;
			else bad.push("translateNewSeriesByDefault");
		}
		for (const key of ["includedSeries", "excludedSeries"] as const) {
			if (input[key] === undefined) continue;
			if (isStringArray(input[key])) settings[key] = input[key];
			else bad.push(key);
		}

		return { settings, problem: bad.length ? `${this.filePath} has invalid ${bad.join(", ")}` : null };
	}
}

/**
 * Series identity is the ComicInfo <Series> text.
 * Precedence, first match wins:
 *   1. includedSeries        -> translate
 *   2. excludedSeries        -> skip (overrides the category and the default,
 *                               so the app's per-series switch always works)
 *   3. auto-translate category -> translate
 *   4. translateNewSeriesByDefault
 */
export function shouldTranslate(
	series: string,
	categories: string[],
	settings: SeriesSettings,
	autoTranslateTag: string,
): boolean {
	if (settings.includedSeries.includes(series)) return true;
	if (settings.excludedSeries.includes(series)) return false;
	if (categories.includes(autoTranslateTag)) return true;
	return settings.translateNewSeriesByDefault;
}
