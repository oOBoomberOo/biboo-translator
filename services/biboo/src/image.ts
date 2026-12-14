/**
 * Image inspection for translator output.
 *
 * The translator once returned 1x1 white PNGs (69 bytes) for every page, and
 * Biboo wrote them and marked the chapter completed. Every translated page is
 * now checked here before it is written.
 */

export const MIN_PAGE_SIZE = 16;

export type ImageFormat = "png" | "jpeg" | "webp";

export interface ImageInfo {
	format: ImageFormat;
	width: number;
	height: number;
}

/** The translator returned something that is not a PNG, JPEG or WebP image. */
export class UnsupportedImageError extends Error {
	override name = "UnsupportedImageError";
}

/** The translator returned an image too small to be a real page (e.g. 1x1). */
export class BlankPageError extends Error {
	override name = "BlankPageError";
	constructor(
		readonly width: number,
		readonly height: number,
	) {
		super(`translator returned a ${width}x${height} image (minimum is ${MIN_PAGE_SIZE}x${MIN_PAGE_SIZE})`);
	}
}

const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

function ascii(bytes: Uint8Array, start: number, length: number): string {
	return String.fromCharCode(...bytes.subarray(start, start + length));
}

function pngInfo(bytes: Uint8Array): ImageInfo {
	// signature (8) + IHDR length (4) + "IHDR" (4) + width (4) + height (4)
	if (bytes.length < 24 || ascii(bytes, 12, 4) !== "IHDR") {
		throw new UnsupportedImageError("PNG without a valid IHDR chunk");
	}
	const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
	return { format: "png", width: view.getUint32(16), height: view.getUint32(20) };
}

function jpegInfo(bytes: Uint8Array): ImageInfo {
	const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
	let offset = 2;
	while (offset + 4 <= bytes.length) {
		if (bytes[offset] !== 0xff) {
			throw new UnsupportedImageError("JPEG with a malformed marker");
		}
		const marker = bytes[offset + 1]!;
		if (marker === 0xff) {
			// fill byte
			offset += 1;
			continue;
		}
		if (marker === 0xd8 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
			// markers without a length
			offset += 2;
			continue;
		}
		const length = view.getUint16(offset + 2);
		const isStartOfFrame = marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc;
		if (isStartOfFrame) {
			if (offset + 9 > bytes.length) break;
			return { format: "jpeg", height: view.getUint16(offset + 5), width: view.getUint16(offset + 7) };
		}
		if (marker === 0xd9 || marker === 0xda) break; // end of image / start of scan before any frame header
		offset += 2 + length;
	}
	throw new UnsupportedImageError("JPEG without a frame header");
}

function webpInfo(bytes: Uint8Array): ImageInfo {
	const chunk = ascii(bytes, 12, 4);
	if (chunk === "VP8 " && bytes.length >= 30) {
		const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
		return { format: "webp", width: view.getUint16(26, true) & 0x3fff, height: view.getUint16(28, true) & 0x3fff };
	}
	if (chunk === "VP8L" && bytes.length >= 25) {
		const b0 = bytes[21]!,
			b1 = bytes[22]!,
			b2 = bytes[23]!,
			b3 = bytes[24]!;
		const width = 1 + (((b1 & 0x3f) << 8) | b0);
		const height = 1 + (((b3 & 0x0f) << 10) | (b2 << 2) | ((b1 & 0xc0) >> 6));
		return { format: "webp", width, height };
	}
	if (chunk === "VP8X" && bytes.length >= 30) {
		const width = 1 + (bytes[24]! | (bytes[25]! << 8) | (bytes[26]! << 16));
		const height = 1 + (bytes[27]! | (bytes[28]! << 8) | (bytes[29]! << 16));
		return { format: "webp", width, height };
	}
	throw new UnsupportedImageError("WebP with an unknown chunk layout");
}

/** Reads format and size from the image bytes. The bytes decide; a content type is only cross-checked. */
export function inspectImage(bytes: Uint8Array, contentType?: string): ImageInfo {
	let info: ImageInfo;
	if (bytes.length >= 8 && PNG_SIGNATURE.every((b, i) => bytes[i] === b)) {
		info = pngInfo(bytes);
	} else if (bytes.length >= 3 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff) {
		info = jpegInfo(bytes);
	} else if (bytes.length >= 16 && ascii(bytes, 0, 4) === "RIFF" && ascii(bytes, 8, 4) === "WEBP") {
		info = webpInfo(bytes);
	} else {
		throw new UnsupportedImageError(
			`unrecognised image data (content type ${contentType || "missing"}, ${bytes.length} bytes)`,
		);
	}

	const type = (contentType ?? "").split(";")[0]!.trim().toLowerCase();
	if (type && type !== "application/octet-stream") {
		const expected = info.format === "jpeg" ? ["image/jpeg", "image/jpg"] : [`image/${info.format}`];
		if (!expected.includes(type)) {
			throw new UnsupportedImageError(`content type ${type} does not match ${info.format} data`);
		}
	}
	return info;
}

/** Throws unless the bytes are a supported image of at least MIN_PAGE_SIZE in both directions. */
export function assertRealPage(bytes: Uint8Array, contentType?: string): ImageInfo {
	const info = inspectImage(bytes, contentType);
	if (info.width < MIN_PAGE_SIZE || info.height < MIN_PAGE_SIZE) {
		throw new BlankPageError(info.width, info.height);
	}
	return info;
}
