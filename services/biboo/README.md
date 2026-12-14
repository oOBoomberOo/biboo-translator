# Biboo watcher

Watches Suwayomi's downloads folder, sends each page of a selected chapter to
the translator, and writes the translated chapter into Suwayomi's local source.
It exposes a small HTTP API for status and control. This file is for the
backend that calls that API. Origin and changes from upstream: `NOTICE.md`.

## Environment variables

| Variable                  | Default                       | Meaning                                                            |
| ------------------------- | ----------------------------- | ------------------------------------------------------------------ |
| `LOOKUP_DIR`              | `data/downloads/mangas`       | Suwayomi downloads root, laid out `<extension>/<manga>/<chapter>/` |
| `LOCAL_DIR`               | `data/local`                  | Suwayomi local-source root; translated chapters are written here   |
| `BIBOO_TEMP`              | `/app/temp`                   | Scratch folder for pages in progress                               |
| `BIBOO_SETTINGS`          | `/config/biboo-settings.json` | Series selection file (below), written by the app                  |
| `BIBOO_STATE`             | `/data/biboo-state.json`      | Persisted failures, recent and skipped chapters                    |
| `AUTO_TRANSLATE_TAG`      | `Auto Translate`              | Suwayomi category that selects a series                            |
| `TRANSLATOR_API_ENDPOINT` | `http://localhost:5003`       | Translator base URL                                                |
| `TRANSLATOR_API_CONFIG`   | `config.json`                 | Translator config file sent with each page                         |
| `STATUS_PORT`             | `8090`                        | HTTP API port (listens on `0.0.0.0`)                               |

A `.env` file in the working directory is also read. The downloads folder is
scanned every 60 seconds, and right away on `POST /scan`.

## Settings file

```json
{
	"translateNewSeriesByDefault": true,
	"includedSeries": ["Frieren"],
	"excludedSeries": ["86"]
}
```

All fields are optional; defaults are `true`, `[]`, `[]`. The file is re-read on
every scan, so edits apply within a minute without a restart (or at once after
`POST /scan`). If the file is
missing, not JSON, or a field has the wrong type, the bad part falls back to its
default and the problem is logged once. Write it atomically (temp file, then
rename) so a scan never reads half a file.

A series is identified by the exact `<Series>` text in the chapter's
`ComicInfo.xml` (case-sensitive). Rule, first match wins:

1. series is in `includedSeries`: translate;
2. series is in `excludedSeries`: do not translate, even with the category;
3. series has the `AUTO_TRANSLATE_TAG` category: translate;
4. otherwise: `translateNewSeriesByDefault`.

The app's per-series off switch should add the series to `excludedSeries` (and
remove it from `includedSeries`); the on switch does the opposite.

## Chapter ids

Every chapter has an id: the first 16 hex characters of the SHA-1 of the
absolute path of its downloads folder, e.g. `3f2a9c0d41b7e8a6`. It is stable
while the folder stays where it is, and is URL-safe. Take ids from `/status`
or `/chapters`; do not compute them in the backend, since the path is the one
inside the watcher's container.

## State file

`BIBOO_STATE`, rewritten atomically after every chapter and every API action:

```json
{
	"version": 1,
	"failures": [
		{
			"id": "…",
			"path": "…",
			"series": "…",
			"chapter": "…",
			"error": "…",
			"attempts": 1,
			"lastAttemptAt": "…",
			"nextRetryAt": "…"
		}
	],
	"recent": [{ "id": "…", "series": "…", "chapter": "…", "pages": 24, "finishedAt": "…", "secondsPerPage": 3.1 }],
	"skipped": [{ "id": "…", "path": "…", "series": "…", "chapter": "…" }]
}
```

The queue itself is not persisted; it is rebuilt by the next scan. `recent`
holds the last 20 chapters. Skipped chapters stay skipped across restarts until
retried.

On SIGTERM or SIGINT the watcher stops scanning and finishes the page in flight.
It then abandons the current chapter without publishing it or recording a failure
or skip. After every state write has finished, it exits. The abandoned chapter is
queued again by the first scan after the next start. This can take one page's
translation time (about 20 s on CPU), so the app's compose file sets
`stop_grace_period: 90s` for this service.

## Failures and retries

A chapter fails when the translator errors or returns a page smaller than
16x16 (or not PNG/JPEG/WebP). Nothing is written to the local source for a
failed chapter. It is retried automatically 1 minute after the first failure
and 5 minutes after the second. After the third failed attempt
`nextRetryAt` is `null` and it waits for `POST /retry/:id`, which starts a fresh
cycle of three attempts. A chapter that later appears as completed is dropped
from failures.

Automatic retries happen in the scan, so they follow the selection rules. A
chapter queued with `POST /translate` that fails is retried automatically only
while its series is selected and the chapter has no finished translation. A
failed re-translation of a translated chapter leaves the published pages as
they were, and the next scan of a selected series drops its failure record;
send `POST /translate` again to try once more.

## HTTP API

All responses are JSON. Errors are `{ "ok": false, "error": "<text>" }`.
Unknown paths return 404; a known path with the wrong method returns 405.

### `GET /status`

```json
{
	"state": "translating",
	"current": {
		"id": "3f2a9c0d41b7e8a6",
		"series": "Frieren",
		"chapter": "Chapter 12",
		"page": 7,
		"pages": 18,
		"startedAt": "2026-12-14T10:02:11.000Z"
	},
	"queue": [{ "id": "a01c…", "series": "Frieren", "chapter": "Chapter 13", "pages": 20 }],
	"failures": [
		{
			"id": "9be4…",
			"series": "86",
			"chapter": "Chapter 3",
			"error": "BlankPageError: translator returned a 1x1 image (minimum is 16x16)",
			"attempts": 3,
			"lastAttemptAt": "2026-12-14T09:40:00.000Z",
			"nextRetryAt": null
		}
	],
	"recent": [
		{
			"id": "77d0…",
			"series": "Frieren",
			"chapter": "Chapter 11",
			"pages": 19,
			"finishedAt": "2026-12-14T10:01:58.000Z",
			"secondsPerPage": 3.4
		}
	],
	"translatorReachable": true
}
```

`state`, checked in this order:

- `paused`: `POST /pause` is in effect (a running chapter holds before its next page);
- `translating`: a chapter is running;
- `error`: idle and the last translator check failed;
- `idle`: otherwise.

`page` is 1-based and is the page being translated now. `queue` is in
processing order and excludes `current`.

### `GET /health`

`200 {"ok":true}` while the scan loop has ticked in the last 3 minutes, else
`503 {"ok":false,"error":"watch loop stalled"}`. The Docker `HEALTHCHECK` uses it.

### `POST /pause`, `POST /resume`

Always `200 {"ok":true}`. Pause is not persisted; a restart resumes.

### `POST /scan`

Scans the downloads folder now instead of waiting for the next 60-second scan
(which still runs). Returns at once; the scan runs in the background.

- `202 {"ok":true}`
- `503 {"ok":false,"error":"shutting down"}`

Only one scan runs at a time. If a scan is already running, exactly one more
runs right after it, however many requests arrived meanwhile, so a change made
just before the request is always seen.

### `GET /chapters?series=<name>`

The downloaded chapters of one series, matched by the exact `<Series>` text
(case-sensitive, URL-encoded). Sorted by chapter name with numbers compared as
numbers (`Chapter 2` before `Chapter 10`). Folders without pages or without a
readable `ComicInfo.xml` are left out. An unknown series gives `[]`.

```json
[
	{ "id": "77d0…", "chapter": "Chapter 11", "pages": 19, "translated": true },
	{ "id": "3f2a…", "chapter": "Chapter 12", "pages": 18, "translated": false }
]
```

`translated` is true when the chapter's folder in the local source has the
`completed` marker. `400` when `series` is missing or empty.

### `POST /translate`

Body: `{ "ids": ["3f2a9c0d41b7e8a6", "…"] }`.

Adds those chapters to the end of the queue, in the order given, whatever the
selection rules say (an excluded series included). Their failure and skipped
records are cleared. A chapter that is already translated is translated again:
its published pages stay in place until every new page passed the checks, then
the folder is replaced (the same way as any other chapter is published).

- `202 {"ok":true}`: ids that are already waiting or running are ignored
- `400`: the body is not JSON or `ids` is not an array of strings
- `404 {"ok":false,"error":"unknown chapters: a, b","unknown":["a","b"]}`: at
  least one id has no downloaded chapter with pages; nothing is queued
- `503 {"ok":false,"error":"shutting down"}`

The request is not remembered across a restart: a chapter that was waiting or
running when the watcher stopped is queued again only if the scan would pick it
up (selected series, no finished translation).

### `POST /retry/:id`

Moves a failed or skipped chapter to the end of the queue.

- `200 {"ok":true}`
- `404 {"ok":false,"error":"not found"}`: id is not in failures or skipped
- `409 {"ok":false,"error":"already queued"}`: it is waiting or running

### `POST /skip/:id`

Removes a waiting chapter from the queue, or stops the running one after its
current page (nothing is written for it). Either way it is recorded as skipped
and not picked up again until retried.

- `200 {"ok":true}`
- `404 {"ok":false,"error":"not in queue"}`

```sh
curl -s localhost:8090/status
curl -s -X POST localhost:8090/skip/3f2a9c0d41b7e8a6
```

## Output layout

```
<LOCAL_DIR>/<Series>/details.json      ComicInfo fields, with title = series name
<LOCAL_DIR>/<Series>/cover.jpg         first translated page, written once
<LOCAL_DIR>/<Series>/<Title>/<page>.<ext>.<format>   e.g. 001.jpg.png
<LOCAL_DIR>/<Series>/<Title>/completed  empty marker, written last
```

`<format>` is the translator output's real format (`png`, `jpeg` or `webp`).
A chapter folder without `completed` is not finished. Pages are written to
`BIBOO_TEMP` first and copied over only after every page passed the size check.

## Development

Bun 1.2.2 (the version pinned in `Dockerfile`):

```sh
bun install --frozen-lockfile
bun test
bun x tsc --noEmit
```
