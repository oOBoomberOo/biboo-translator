# Translator image: pinned versions

Biboo Desktop 0.1.0, verified on 2026-12-14:

- Translator source: `89d7a8ead7fc6f9b21236a6c51d3854ccfe0acbf` plus the two patches in [NOTICE.md](NOTICE.md).
- Linux/amd64 base: `pytorch/pytorch:2.14.1-cuda13.0-cudnn9-runtime`, manifest `sha256:3c0b174a1339193a5bcc4b37d737c9f5ca3c4782a2293d3888e4271367eddf44`.
- Installed packages: `torch==2.14.1+cu130`, `torchvision==0.29.1+cu130`, `ctranslate2==4.8.2`, `nvidia-cublas-cu12==12.9.3.13`. The extra cuBLAS runtime supplies `libcublas.so.12` for CTranslate2 alongside CUDA 13.
- Tested image ID: `sha256:509890a292941d07a1e3a8fe02213dd1ac6e5804182008d02886bf6313dde131`. All 20 required model files passed the image manifest hash check.

On an RTX 5050, the acceptance check returned a 764×1200 PNG from a
764×1200 input in 47.2 seconds on the first request and 2.9 seconds warm.
After a web-stream request, the next non-streaming request still returned a
764×1200 PNG (3.1 seconds). This checks the 1×1 regression on one page;
it does not measure translation quality or end-to-end reader performance.

With the GPU hidden and GPU preference still enabled, the same image
automatically chose CPU. On the same page the first request took 22.4 seconds,
the warm request 21.0 seconds, and the post-stream request 22.7 seconds.
All three returned 764×1200 PNGs.

## What a rebuild reproduces

The app builds this image on the user's PC, so the build has to produce the
same thing each time. Pinned, and enforced by the build:

- Dockerfile frontend: `docker/dockerfile:1.28` by digest (the `# syntax=` line).
- Base image: by digest (see above).
- Translator source: the commit's tarball, by sha256.
- `pydensecrf`: commit `3ca3d8f0cbd9701f4a765f97fbad43f9b2fe80a6` instead of
  upstream's moving branch `fix/python313-cython3` (its head on 2026-12-14, and
  the commit `pip freeze` reports in the image below).
- Every other Python package: the exact versions in `constraints.txt`, which is
  `pip freeze` of image `sha256:5174dcae9ef74a2311b47d1d397d731598de12f1b528962bd5d6784445ab34f8`
  (tagged `biboo-desktop/translator:0.1.0` and `:0.1.1` on the development PC on
  2026-12-14). The build fails if the installed set differs from it in either
  direction (`check_runtime.py --frozen`).
- `nvidia-cublas-cu12`: by version and sha256 (`requirements-cublas12.txt`).
- Default-pipeline model files: by the sha256 values in upstream's source.

Checked on 2026-12-14: a build of this Dockerfile on the development PC
produced the same `pip freeze` output (190 lines) and the same
`models-expected.json` as that image, and passed `check_runtime.py` and
`verify_models.py --hash`. No translation was run in the rebuilt image.

Not pinned in 0.1.0:

- Python packages are pinned by version, not by hash: `pip --require-hashes`
  for `requirements.txt` and `constraints.txt` is not done. A file replaced
  under the same version on PyPI or on upstream's extra wheel index would not be
  noticed.
- The packages pip installs temporarily to build `pydensecrf` from source
  (its build requirements) are not covered by `constraints.txt`.
- Ubuntu packages (`apt-get`) are installed at whatever version the archive
  serves on the day of the build.
- Optional models fetched by upstream's `docker_prepare.py --continue-on-error`:
  one that cannot be downloaded is left out of the image (a zero-length file
  fails the build); only the default-pipeline models are required and hashed.
