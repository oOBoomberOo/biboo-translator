import { fetch, type BunFile, type FileBlob } from "bun";

export interface TranslatorApi {
	translate(image: FileBlob): Promise<Blob>;
	/** True when the translator answers HTTP at all (any status). */
	ping?(): Promise<boolean>;
}

export function createApi(
	endpoint: string = Bun.env.TRANSLATOR_API_ENDPOINT ?? "http://localhost:5003",
	config: string = Bun.env.TRANSLATOR_API_CONFIG ?? "config.json",
): TranslatorApi {
	return new TranslatorApiImpl(endpoint, config);
}

class TranslatorApiImpl implements TranslatorApi {
	private config: BunFile;

	constructor(
		private readonly endpoint: string,
		private config_path: string,
	) {
		this.config = Bun.file(this.config_path);
	}

	async getConfig() {
		return await this.config.json();
	}

	async ping(): Promise<boolean> {
		try {
			const response = await fetch(this.endpoint, { signal: AbortSignal.timeout(5000) });
			await response.arrayBuffer().catch(() => undefined);
			return true;
		} catch {
			return false;
		}
	}

	async translate(image: FileBlob): Promise<Blob> {
		const config = await this.getConfig();
		const bytes = await image.bytes();
		const base64 = `data:${image.type};base64,` + bytes.toBase64();

		const abort_controller = new AbortController();

		const response = await fetch(`${this.endpoint}/translate/image`, {
			method: `POST`,
			// Without it Bun sends text/plain and the translator answers 422.
			headers: { "content-type": "application/json" },
			body: JSON.stringify({
				image: base64,
				config: config,
			}),
			signal: abort_controller.signal,
		});

		if (response.status !== 200) {
			throw new Error(`Translation API error: ${response.status} - ${response.statusText}`);
		}

		const translated = await response.blob();
		return translated;
	}
}
