# Translator image

manga-image-translator at a pinned commit, with Biboo's fixes and every model
of the default pipeline (detector `default`, OCR `48px`, inpainter
`lama_large`, translator `sugoi`) baked in. One image serves GPU and CPU: it
uses an NVIDIA GPU when Docker exposes one and falls back to CPU otherwise.

Pinned versions: `VERSIONS.md`. Upstream licence and patches: `NOTICE.md`.

## Build

The app builds the image on the user's machine with plain `docker build`; there
is no registry. From this folder:

```powershell
docker build --build-arg BD_VERSION=0.1.0 -t biboo-desktop/translator:0.1.0 .
```

- The tag is `biboo-desktop/translator:<BD_VERSION>`; `BD_VERSION` defaults to
  `0.1.0` and is also stored as the label `org.opencontainers.image.version`.
- `org.opencontainers.image.revision` holds the upstream commit.
- The build downloads about 6 GB of base image layers plus Python packages and
  model files. Downloads are retried; a model whose sha256 does not match
  upstream's value fails the build instead of being skipped.
- Needs network access to Docker Hub, PyPI (plus upstream's extra wheel index),
  the Ubuntu archive, GitHub and Hugging Face.
- Python packages are installed at the exact versions in `constraints.txt`
  (taken from the tested image) and the build fails if the installed set
  differs from it. What is and is not pinned: `VERSIONS.md`.

## Run

```powershell
docker run -d --gpus all -p 127.0.0.1:8100:8000 -v C:\path\to\result:/app/result biboo-desktop/translator:0.1.0
```

| Setting | Default | Meaning |
|---|---|---|
| `MIT_USE_GPU` | `1` | `0` forces CPU. With `1` the GPU is used only if real CUDA operations work on it (`cuda_probe.py`); otherwise the server starts on CPU and logs why |
| `MIT_GPU_MODE` | `full` | `limited` keeps the offline translator on CPU and the rest on GPU (upstream `--use-gpu-limited`) |
| `MIT_PORT` | `8000` | Server port inside the container |

- Mount `/app/result` as a volume. **Do not mount anything over `/app/models`**:
  the models are part of the image, and a mount would hide them.
- The health check fails if any default-pipeline model file is missing, empty
  or has the wrong size, if the web server does not answer, or if the
  translation instance it started (port `MIT_PORT` + 1 inside the container) is
  gone (`healthcheck.py`).
- A graphics card that torch lists but cannot compute on (the build has kernels
  for the architectures in `torch.cuda.get_arch_list()`, sm_75 and newer, so
  not for e.g. GTX 10xx) is not used: the start-up log line `[biboo] device:`
  says which device was chosen and, for CPU, the reason.
- `python /app/bd/verify_models.py --manifest /app/bd/models-expected.json --hash`
  checks the model files against the sha256 values recorded at build time.

## Development

`compose.dev.yaml` runs only this image on host port 8100 with the GPU.
The acceptance checks for the image are a local script that is not part of
this repository; the container's health check and `verify_models.py` (see Run)
are the checks that ship with the image.
