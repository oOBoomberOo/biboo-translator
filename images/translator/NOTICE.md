# Notice: translator image

This image contains **manga-image-translator**, a third-party project, in
modified form.

| | |
|---|---|
| Project | manga-image-translator |
| Source | https://github.com/zyddnys/manga-image-translator |
| Licence | GNU General Public License v3.0 (GPL-3.0), see `/app/LICENSE` in the image |
| Pinned commit | `89d7a8ead7fc6f9b21236a6c51d3854ccfe0acbf` |
| Source archive | `https://github.com/zyddnys/manga-image-translator/archive/89d7a8ead7fc6f9b21236a6c51d3854ccfe0acbf.tar.gz`, sha256 `355a4512c64cd8884860b114088fc5937d28132dee84b3a48ff054249f72a5fe` |

## Modifications

The upstream source is used unchanged except for these patches, written by
Biboo Desktop on 2026-12-14 and applied at build time in this order (files in
`patches/`, also copied into the image at `/app/bd/patches/`):

| Patch | File changed | What it does |
|---|---|---|
| `0001-reset-streaming-flag-for-non-streaming-requests.patch` | `manga_translator/mode/share.py` | The `/simple_execute/{method_name}` handler resets `_is_streaming_mode` before running, so a request from the web UI no longer makes later `/translate/image` calls return a 1x1 white placeholder. |
| `0002-send-nonce-to-translator-instance.patch` | `server/main.py`, `server/instance.py` | The web server publishes its nonce in `MT_WEB_NONCE` and sends it as `X-Nonce` on the two calls it makes to a translator instance (`/simple_execute/translate` and `/execute/translate`). At the pinned commit it sent no nonce, so an instance that has one (the instance `--start-instance` starts always does, and that is how this image runs) answered those calls with 401 and the caller got an error instead of a translation. Upstream's batch helpers are not changed. |

Each patched place in the source carries a comment starting with
`Biboo Desktop patch`.

Files added by Biboo Desktop (not part of upstream) live in `/app/bd/`:
`entrypoint.py`, `cuda_probe.py`, `healthcheck.py`, `verify_models.py`,
`check_runtime.py`, `models-expected.json`, `base-constraints.txt`,
`constraints.txt`, `requirements-pinned.txt`, `requirements-cublas12.txt`, this
notice and `VERSIONS.md`.

`requirements-pinned.txt` is upstream's `requirements.txt` with one line
changed at build time: `pydensecrf` is installed from commit
`3ca3d8f0cbd9701f4a765f97fbad43f9b2fe80a6` of
https://github.com/zyddnys/pydensecrf instead of from the branch
`fix/python313-cython3` (that commit was the head of the branch on 2026-12-14).
Upstream's own `/app/requirements.txt` is left as it is.

The absolute `RESULT_ROOT` fix (web UI `final.png` 404) is not a patch: upstream
`server/main.py` already has it at the pinned commit.

## Model files

Model files are downloaded at build time from the URLs in upstream's source
(`_MODEL_MAPPING` of each model class, release `beta-0.3` and the
`dreMaz/AnimeMangaInpainting` Hugging Face repository) and checked against the
sha256 values recorded there. Their licences are those of their respective
authors.

## Other components

- Base image `pytorch/pytorch:2.14.1-cuda13.0-cudnn9-runtime` (PyTorch: BSD-3-Clause;
  NVIDIA CUDA/cuDNN libraries under NVIDIA's licence terms).
- `nvidia-cublas-cu12` (NVIDIA proprietary licence, redistributable runtime).
- Python packages pinned by upstream's `requirements.txt` and their
  dependencies, at the versions listed in `constraints.txt`, under their own
  licences. `pydensecrf` is built from source at the commit given above.
- System packages installed with `apt-get` from the Ubuntu archive, the same
  list as upstream's Dockerfile: `git`, `python3-venv`, `ffmpeg`, `libsm6`,
  `libxext6`, `gimp`, `libvulkan1` and their dependencies. GIMP and FFmpeg are
  copyleft-licensed programs in their own right; the licence of each package is
  in `/usr/share/doc/<package>/copyright` in the image. `g++` is installed for
  the build and removed again.
