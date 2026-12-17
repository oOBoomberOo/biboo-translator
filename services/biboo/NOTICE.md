# Notice: origin of the Biboo watcher

This service is vendored from **biboo-translator** by oOBoomberOo:
<https://github.com/oOBoomberOo/biboo-translator>, folder `biboo/`, commit
`8df5d6bd9c5f785073ed8ffd67e356ff970d114a` (2025-11-16).

The upstream repository has no LICENSE file. Its author, oOBoomberOo, is the
user this project is built for, and approved vendoring and modifying the code
into Biboo Desktop on 2026-12-14. No other licence is granted by this notice. Adding a LICENSE file upstream is recommended so the terms are
written down.

Files taken from upstream: `src/index.ts`, `src/api.ts`, `src/suwayomi.ts`,
`src/tracker.ts`, `package.json`, `bun.lock`, `tsconfig.json`, `Dockerfile`,
`.dockerignore`. `tsconfig.json` is unchanged; `package.json` and `bun.lock`
differ only by the p-queue removal listed below.

## Changes made for Biboo Desktop (2026-12-14)

- **Blank-output guard** (`src/image.ts`, `src/suwayomi.ts`): every translated
  page is checked from its bytes (PNG, JPEG or WebP; anything else is
  rejected). A page smaller than 16x16 fails the chapter: nothing is copied
  into the local source, no `completed` marker, no cover. This stops the 1x1
  placeholder pages an upstream translator bug produced from being marked done.
- **Retries** (`src/watcher.ts`): a failed chapter is retried after 1 and then
  5 minutes; after 3 attempts it stays in the failures list until retried
  through the API. A failing chapter no longer affects the rest of the queue.
- **Queue de-duplication**: queued and running chapters are tracked in a set;
  previously every scan re-added chapters that were already waiting.
- **Series selection** (`src/settings.ts`): a settings file
  (`BIBOO_SETTINGS`, default `/config/biboo-settings.json`, re-read every scan)
  adds "translate new series by default" plus included/excluded series lists,
  alongside the existing `AUTO_TRANSLATE_TAG` category. First match wins:
  `includedSeries` translates; else `excludedSeries` skips (this beats the
  category, so switching a series off in the app always takes effect); else the
  category translates; else `translateNewSeriesByDefault` decides.
- **Dependency removed**: `p-queue` (and its transitive `eventemitter3`,
  `p-timeout`) is no longer used, since the watcher keeps its own queue. Removed
  with `bun remove p-queue` under bun 1.2.2; no other dependency changed.
- **Status and control API** (`src/server.ts`): `GET /status`, `GET /health`,
  `POST /pause`, `/resume`, `/retry/:id`, `/skip/:id` on `STATUS_PORT`
  (default 8090). Failures, recent chapters and skipped chapters persist in
  `BIBOO_STATE` (default `/data/biboo-state.json`), written atomically.
- **Smaller fixes**: `fs.rmdir(..., {recursive})` replaced by `fs.rm`; temp
  directory configurable (`BIBOO_TEMP`, default `/app/temp`) and cleaned up
  after a failure; ComicInfo values are read as text, so a numeric series name
  such as "86" stays a string; `details.json` no longer mutates the in-memory
  chapter title; `tracker.ts` reduced to the tick loop.
- **Dockerfile**: base image pinned by digest, `bun install --frozen-lockfile`,
  `EXPOSE`/`STATUS_PORT`, and a `HEALTHCHECK` against `/health`.
- **Tests** (`test/`, `bun test`).

The output layout is unchanged: `<LOCAL_DIR>/<Series>/<Title>/<page>.<ext>`,
`<LOCAL_DIR>/<Series>/details.json`, `cover.jpg`, and a `completed` marker per
chapter.

- **CBZ downloads** (`src/suwayomi.ts`, `src/watcher.ts`, 2026-12-17): chapters
  Suwayomi downloaded as `<chapter>.cbz` are found and translated like chapter
  folders; pages are read from the archive with `fflate` (MIT) in page-number
  order. The translation is published as a folder in the local source.
  `GET /translated` reports translated chapters and pages per series.
