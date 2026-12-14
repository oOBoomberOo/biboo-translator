import type { FileBlob } from "bun";
import type { TranslatorApi } from "./api";
import { assertRealPage } from "./image";
import { XMLParser } from "fast-xml-parser";
import path from "path";
import fs from "fs/promises";

export interface ExtensionSource {
	path: string;

	comic_info: {
		title: string;
		series: string;
		author: string;
		artist: string;
		description: string;
		genre: string[];
		category: string[];
	};
}

export type ComicInfo = ExtensionSource["comic_info"];

export async function parseComicInfo(comic_info: FileBlob): Promise<ComicInfo> {
	// parseTagValue: false keeps every value as text, so a series called "86" stays a string.
	const parser = new XMLParser({ parseTagValue: false });
	const text = await comic_info.text();
	const { ComicInfo } = parser.parse(text);

	const genre: string = ComicInfo?.Genre ?? "";
	const category: string = ComicInfo?.["ty:Categories"] ?? "";

	return {
		title: ComicInfo?.Title ?? "N/A",
		series: ComicInfo?.Series ?? "N/A",
		author: ComicInfo?.Writer ?? "N/A",
		artist: ComicInfo?.Penciller ?? "N/A",
		description: ComicInfo?.Summary ?? "N/A",
		genre: genre.split(",").map((g) => g.trim()),
		category: category.split(",").map((c) => c.trim()),
	};
}

export async function getExtensionSource(path: string): Promise<ExtensionSource> {
	const comic_info = await parseComicInfo(Bun.file(`${path}/ComicInfo.xml`));
	return {
		path,
		comic_info,
	};
}

export interface LocalSource {
	output: string;

	comic_info: ComicInfo;
}

export interface ConvertOptions {
	/** Root of Suwayomi's local source (LOCAL_DIR). */
	localDir: string;
	/** Scratch space; pages are written here and only copied to localDir once every page passed. */
	tempDir: string;
	/** Called before each page; may wait (pause) or throw (skip). */
	beforePage?: (index: number, total: number) => Promise<void>;
	/** Called after each page has been accepted. */
	afterPage?: (index: number, total: number) => void;
	/** Called once after the last page, before anything is written to localDir; may throw (skip). */
	beforeCommit?: () => Promise<void>;
}

/** Series and chapter names come from the source website; each must be one plain folder name. */
export function isSafeFolderName(name: unknown): name is string {
	return typeof name === "string" && name.trim() !== "" && name !== "." && name !== ".." && !/[\\/\0]/.test(name);
}

export function getDestination(comic_info: ComicInfo, localDir: string): string {
	if (!isSafeFolderName(comic_info.series) || !isSafeFolderName(comic_info.title)) {
		throw new Error(
			`unusable series or chapter name: ${JSON.stringify(comic_info.series)} / ${JSON.stringify(comic_info.title)}`,
		);
	}
	return path.join(localDir, comic_info.series, comic_info.title);
}

export async function listImages(base_dir: string): Promise<string[]> {
	const images = await Array.fromAsync(getImages(base_dir));
	images.sort((a, b) => chapterNumber(a) - chapterNumber(b));
	return images;
}

export async function convertToLocalSource(
	api: TranslatorApi,
	source: ExtensionSource,
	options: ConvertOptions,
): Promise<LocalSource> {
	const { title, series } = source.comic_info;
	const destination = getDestination(source.comic_info, options.localDir);
	const temp = path.join(options.tempDir, path.relative(options.localDir, destination));

	console.log(`[${series}/${title}] starting translation process...`);
	const images = await listImages(source.path);

	console.log(`[${series}/${title}] found ${images.length} images to process.`);

	const processedImages: Blob[] = [];

	await fs.rm(temp, { recursive: true, force: true });
	try {
		for (const [index, image] of images.entries()) {
			await options.beforePage?.(index, images.length);
			try {
				const blob = Bun.file(path.join(source.path, image));
				console.log(`[${series}/${title}] translating ${image}...`);

				const result = await api.translate(blob);
				// Reject blank or unreadable output before it is written anywhere.
				const info = assertRealPage(new Uint8Array(await result.arrayBuffer()), result.type);
				const file_name = path.join(temp, `${image}.${info.format}`);
				await Bun.write(file_name, result);

				console.log(`[${series}/${title}] translated ${image} (${info.width}x${info.height}).`);
				processedImages.push(result);
				options.afterPage?.(index, images.length);
			} catch (error) {
				console.error(`[${series}/${title}] error while translating ${image}:`, error);
				throw error;
			}
		}

		await options.beforeCommit?.();

		await fs.rm(destination, { recursive: true, force: true });
		await fs.cp(temp, destination, { recursive: true });
	} finally {
		await fs.rm(temp, { recursive: true, force: true });
	}

	const manga_dir = path.join(options.localDir, series);

	const details = Bun.file(path.join(manga_dir, "details.json"));
	console.log(`[${series}/${title}] writing details to ${details.name}...`);

	const local_info = { ...source.comic_info, title: series };
	await details.write(JSON.stringify(local_info));

	const cover = Bun.file(path.join(manga_dir, "cover.jpg"));
	const hasCover = await cover.exists();
	const firstImage = processedImages[0] ?? null;

	if (!hasCover && firstImage !== null) {
		console.log(`[${series}/${title}] generating cover image to ${cover.name}...`);
		await cover.write(await firstImage.arrayBuffer());
	}

	await Bun.write(path.join(destination, "completed"), "");

	console.log(`[${series}/${title}] successfully processed ${processedImages.length} images.`);

	return {
		output: destination,
		comic_info: source.comic_info,
	};
}

function getImages(base_dir: string) {
	const glob = new Bun.Glob("*.{jpg,jpeg,png,gif,webp}");
	return glob.scan(base_dir);
}

function chapterNumber(file_name: string): number {
	const match = file_name.match(/(\d+)/);

	if (!match) {
		return 0;
	}

	const digit = match[1]!;
	return parseInt(digit, 10);
}
