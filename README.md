# Biboo Desktop

Biboo is a Windows app that automatically translates the manga you download in
Suwayomi. The installer sets up Suwayomi, a translator and a watcher as Docker
containers. The app runs them, starts with Windows, and works in the background
from the system tray. Translated chapters appear in your Suwayomi library next
to the originals.

## Requirements

- Windows 10 or 11, 64-bit.
- Docker Desktop, or Docker Engine with the Compose plugin, installed and
  running.
- 25 GB of free disk space for a first install, 12 GB for an update. Most of it
  is the translator image and its models.
- An internet connection while installing. The installer builds the translator
  image on your PC, which downloads several gigabytes.
- Optional: an NVIDIA GPU. Translation uses it when Docker can see it and runs
  on the CPU otherwise, which is much slower.

## Install

1. Download `Biboo_<version>_x64-setup.exe` from the Releases page of this
   repository.
2. Run it. It installs for the current user and does not need administrator
   rights.

The installer does all the setup: it builds the translator image and starts the
containers. Its window stays open and shows progress for that time. If Docker
isn't installed and running, the installer stops with an error and changes
nothing.

You can click Cancel while the setup runs. A first install removes what it had
created, except Docker's build cache. An update leaves the version you had
running. Once the new containers are being started, Cancel no longer applies and
the installation finishes.

The installer is not code-signed, so Windows SmartScreen may warn about it.
Each release lists the installer's SHA-256 so you can check the download:

```powershell
Get-FileHash .\Biboo_<version>_x64-setup.exe -Algorithm SHA256
```

## Upgrade

Download another installer and run it over the existing install. Your library
and settings are kept. There is no automatic updater and no version check: any
version can be installed over any other.

## Uninstall

Uninstalling also needs Docker running. If it isn't, the uninstaller removes
nothing.

## Reporting a problem

Click "Save error report". The button is in Settings under Advanced, in the
details of each problem on the Home page, and on the screen Biboo shows when it
can't start or something went wrong. It saves a zip file to your Desktop and
opens the folder. Send that file to the developer.

The file contains your settings, recent logs and the names of your series.
Nothing is uploaded; the file leaves your PC only if you send it.

If the installer fails, it saves the same report to your Desktop and names the
file in its error message.

## Repository layout

| Path | Contents |
|---|---|
| `app/` | The desktop app: React and TypeScript frontend built with Vite |
| `app/src-tauri/` | Tauri 2 Rust backend, installer hooks and icons |
| `services/biboo/` | The watcher: a Bun service that sends downloaded pages to the translator |
| `images/translator/` | Dockerfile and patches for the translator image |
| `.github/` | CI and release workflows, and the build steps they share |

`app/src-tauri/build.rs` copies `images/translator` and `services/biboo` into
`app/src-tauri/resources/stack/` on every build so they ship inside the
installer. That folder is generated; do not edit or commit it.

## Development

You need Node 26, Rust 1.99 with the MSVC toolchain, and the
[Tauri prerequisites for Windows](https://v2.tauri.app/start/prerequisites/).
Bun is only needed to run the watcher or its tests outside Docker.

From `app/`:

```powershell
npm ci
npm run tauri -- dev                    # run the app with hot reload
npm test                                # frontend tests (Vitest)
npx tsc --noEmit                        # type-check
npm run format:check                    # Prettier; npm run format to fix
npm run tauri -- build --bundles nsis   # build the installer
```

The installer is written to `app/src-tauri/target/release/bundle/nsis/`.

From `app/src-tauri/`:

```powershell
cargo test --lib
cargo fmt --all -- --check
```

From `services/biboo/`:

```powershell
bun install
bun test
bun run format:check
```

What the translator image contains, and what its build pins, is in
`images/translator/NOTICE.md`.

## Releasing

1. Set the new version, the same `X.Y.Z` everywhere, in:
   - `app/package.json`
   - `app/package-lock.json` (`npm install --package-lock-only` in `app/`
     updates it from `package.json`)
   - `app/src-tauri/Cargo.toml`
   - `app/src-tauri/Cargo.lock` (`cargo update -p biboo-desktop --offline` in
     `app/src-tauri/`, or any `cargo build`, updates it from `Cargo.toml`)
   - `app/src-tauri/tauri.conf.json`
2. Commit the change.
3. Tag it and push the tag:

   ```powershell
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```

Pushing the tag starts `.github/workflows/release.yml`. It checks formatting,
runs the tests, fails if the tag does not match the version in the files above,
builds the NSIS installer on a Windows runner, and creates the GitHub release
with the installer attached and its SHA-256 in the notes. The same workflow can
be started by hand for an existing tag from the Actions tab.

Every push to `main` runs `.github/workflows/ci.yml`, which does the same checks
and build without publishing, and saves the Rust build cache. Release builds
restore that cache, so push to `main` and let CI finish before pushing a tag;
otherwise the release compiles every dependency from scratch. Both workflows
share their steps in `.github/actions/build/action.yml`, which is also where the
Node and Rust versions are pinned.

## Licences

No licence has been chosen for this project yet.

The translator image contains
[manga-image-translator](https://github.com/zyddnys/manga-image-translator),
which is licensed under GPL-3.0 and is used here with patches. The pinned
commit and the patches are listed in `images/translator/NOTICE.md`. The origin
of the watcher is described in `services/biboo/NOTICE.md`.
