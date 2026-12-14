import { createApi } from "./api";
import { createEventLoop } from "./tracker";
import { startServer } from "./server";
import { Watcher } from "./watcher";
import { configDotenv } from "dotenv";

configDotenv();

const TICK_SECONDS = 60;

const watcher = new Watcher({
	translator: createApi(),
	autoTranslateTag: Bun.env.AUTO_TRANSLATE_TAG ?? "Auto Translate",
	lookupDir: Bun.env.LOOKUP_DIR ?? "data/downloads/mangas",
	localDir: Bun.env.LOCAL_DIR ?? "data/local",
	tempDir: Bun.env.BIBOO_TEMP ?? "/app/temp",
	settingsPath: Bun.env.BIBOO_SETTINGS ?? "/config/biboo-settings.json",
	statePath: Bun.env.BIBOO_STATE ?? "/data/biboo-state.json",
	tickSeconds: TICK_SECONDS,
});

const port = Number(Bun.env.STATUS_PORT ?? 8090);

await watcher.init();
const server = startServer(watcher, port);
console.log(`Starting Biboo tracker... (status API on port ${server.port})`);

const tracker = createEventLoop(TICK_SECONDS);

tracker.on("tick", async () => {
	try {
		await watcher.tick();
	} catch (error) {
		tracker.emit("error", error as Error);
	}
});

tracker.on("error", (error) => {
	console.error("Tracker error:", error);
});

let stopping = false;
async function shutdown() {
	if (stopping) return;
	stopping = true;
	console.log("\nShutting down Biboo tracker...");
	tracker.stop();
	await Promise.all([server.stop(true), watcher.shutdown()]);
	process.exit(0);
}

process.on("SIGINT", shutdown);
process.on("SIGTERM", shutdown);

tracker.emit("tick");
