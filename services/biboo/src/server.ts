import type { ActionResult, Watcher } from "./watcher";

function json(body: unknown, status = 200): Response {
	return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

function fromAction(result: ActionResult, okStatus = 200): Response {
	if (result.ok) return json({ ok: true }, okStatus);
	const { status, ...body } = result;
	return json(body, status);
}

const badRequest = (error: string) => json({ ok: false, error }, 400);

async function readIds(request: Request): Promise<string[] | null> {
	const body = (await request.json().catch(() => null)) as { ids?: unknown } | null;
	const ids = body?.ids;
	return Array.isArray(ids) && ids.every((id) => typeof id === "string") ? ids : null;
}

/** Routes for the status/control API. Exported separately so tests can call it without a socket. */
export async function handle(watcher: Watcher, request: Request): Promise<Response> {
	const url = new URL(request.url);
	const method = request.method;
	const parts = url.pathname.split("/").filter(Boolean);

	if (method === "GET" && url.pathname === "/health") {
		return watcher.isAlive() ? json({ ok: true }) : json({ ok: false, error: "watch loop stalled" }, 503);
	}
	if (method === "GET" && url.pathname === "/status") {
		return json(watcher.status());
	}
	if (method === "GET" && url.pathname === "/chapters") {
		const series = url.searchParams.get("series");
		if (!series) return badRequest("series is required");
		return json(await watcher.chapters(series));
	}
	if (method === "GET" && url.pathname === "/translated") {
		return json(await watcher.translatedCounts());
	}
	if (method === "POST" && url.pathname === "/pause") {
		return fromAction(watcher.pause());
	}
	if (method === "POST" && url.pathname === "/resume") {
		return fromAction(watcher.resume());
	}
	if (method === "POST" && url.pathname === "/scan") {
		return fromAction(watcher.requestScan(), 202);
	}
	if (method === "POST" && url.pathname === "/translate") {
		const ids = await readIds(request);
		if (!ids) return badRequest('body must be { "ids": string[] }');
		return fromAction(await watcher.translate(ids), 202);
	}
	if (method === "POST" && parts.length === 2 && (parts[0] === "retry" || parts[0] === "skip")) {
		const id = decodeURIComponent(parts[1]!);
		return fromAction(parts[0] === "retry" ? await watcher.retry(id) : watcher.skip(id));
	}

	const knownPath =
		["/health", "/status", "/chapters", "/translated", "/pause", "/resume", "/scan", "/translate"].includes(
			url.pathname,
		) ||
		parts[0] === "retry" ||
		parts[0] === "skip";
	return knownPath
		? json({ ok: false, error: "method not allowed" }, 405)
		: json({ ok: false, error: "not found" }, 404);
}

export function startServer(watcher: Watcher, port: number, hostname = "0.0.0.0"): ReturnType<typeof Bun.serve> {
	return Bun.serve({
		port,
		hostname,
		fetch: (request) => handle(watcher, request),
		error: (error) => {
			console.error("[status] request failed:", error);
			return json({ ok: false, error: "internal error" }, 500);
		},
	});
}
