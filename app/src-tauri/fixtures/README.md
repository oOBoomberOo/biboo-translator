# Test fixtures

Real output of image builds, read by the tests in `src/build_progress.rs`. Every
`<name>.txt` is what Docker printed; `<name>.expected.txt` is every line the installer
shows for it, in order. Nothing here is hand-made.

| File                      | Source                                                                                                                                                                                                 |
| ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `real-compose-start.txt`  | The start of `docker compose --progress plain build translator` in a first install (setup log of 2026-12-14): compose's own line, the build's first steps and the slow download of the package lists.  |
| `real-apt.txt`            | The system-packages step of a full `docker build --progress=plain` of the translator image (2026-12-14), complete.                                                                                     |
| `real-source.txt`         | The source download and unpack steps of the same build, complete.                                                                                                                                      |
| `real-pip.txt`            | The translation-software step of the same build, complete.                                                                                                                                             |
| `real-gpu-library.txt`    | The graphics-library step of the same build, complete.                                                                                                                                                 |
| `real-optional-files.txt` | The optional-translation-files step of another full build of the same day that downloaded every file. Of the download bars, which repeat several times a second, every 30th and the last of each file. |
| `real-models.txt`         | The translation-files step of that build, with the same thinning of the download bars.                                                                                                                 |
| `real-export.txt`         | The saving step of the first build, complete.                                                                                                                                                          |
| `watcher-build.txt`       | `docker compose --progress plain build biboo` from the first install's setup log, complete (every step was cached).                                                                                    |

The two full builds were captured through a PowerShell redirect, which wrapped long
lines and decoded Docker's UTF-8 as code page 437. Both were undone when the fixtures
were cut (continuation lines joined to their line, text re-encoded), so the files hold
the lines Docker printed. Lines naming local paths were left out.

Not covered, because no real output of them exists yet: the download of a base image
(it was cached in every captured build) and `docker compose pull` of the reader and its
page helper.

After changing what the installer says, regenerate an `.expected.txt` from the test's
failure output and read the whole diff before committing it.
