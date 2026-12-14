# syntax=docker/dockerfile:1.28@sha256:bb22d9815c728170f72750f4e5b0d672e06176142e1d602c7e66c050100b7e5b
# The line above must stay first. `ADD --checksum` below needs Dockerfile frontend
# 1.6 or newer (https://docs.docker.com/reference/dockerfile/#add); pinning it by
# tag and digest gives every builder the same frontend instead of whichever one
# its Docker version has built in.
#
# Biboo Desktop translator image: zyddnys/manga-image-translator (GPL-3.0) at a
# pinned commit, on a CUDA 13 PyTorch base (RTX 50xx / sm_120 support), with
# Biboo's patches and every model of the default pipeline baked in.
# Build (from this folder):  docker build -t biboo-desktop/translator:0.1.0 .
# See README.md, VERSIONS.md and NOTICE.md.

# Base pinned by tag AND digest (pulled 2026-12-14, linux/amd64 single-arch manifest).
FROM pytorch/pytorch:2.14.1-cuda13.0-cudnn9-runtime@sha256:3c0b174a1339193a5bcc4b37d737c9f5ca3c4782a2293d3888e4271367eddf44 AS deps

ARG MIT_COMMIT=89d7a8ead7fc6f9b21236a6c51d3854ccfe0acbf
# The base image's exact torch build. The build fails if pip changes it.
ARG BASE_TORCH=2.14.1+cu130
# Upstream's requirements.txt takes pydensecrf from the moving branch
# fix/python313-cython3. This is that branch's head on 2026-12-14 and the commit
# in the tested image; the build installs exactly it.
ARG PYDENSECRF_COMMIT=3ca3d8f0cbd9701f4a765f97fbad43f9b2fe80a6

ENV VIRTUAL_ENV=/opt/venv \
    PATH="/opt/venv/bin:${PATH}" \
    PYTHONPATH=/app \
    PYTHONUNBUFFERED=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1 \
    PIP_NO_INPUT=1 \
    PIP_RETRIES=10 \
    PIP_DEFAULT_TIMEOUT=60 \
    DEBIAN_FRONTEND=noninteractive \
    TZ=Etc/UTC

# System packages: the same list as upstream's Dockerfile at MIT_COMMIT.
RUN apt-get -o Acquire::Retries=5 update \
    && apt-get -o Acquire::Retries=5 install --yes --no-install-recommends \
        g++ git python3-venv ffmpeg libsm6 libxext6 gimp libvulkan1 \
    && rm -rf /var/lib/apt/lists/* /var/cache/apt

# Upstream source at the pinned commit; the tarball is checked by sha256.
ADD --checksum=sha256:355a4512c64cd8884860b114088fc5937d28132dee84b3a48ff054249f72a5fe \
    https://github.com/zyddnys/manga-image-translator/archive/${MIT_COMMIT}.tar.gz /tmp/mit.tar.gz
RUN mkdir -p /app \
    && tar -xzf /tmp/mit.tar.gz --strip-components=1 -C /app \
    && rm /tmp/mit.tar.gz

COPY check_runtime.py constraints.txt /app/bd/

# Python dependencies: upstream's requirements.txt pins, in a venv that sees the
# base image's packages. The base image's torch/torchvision/triton/nvidia-*
# builds are passed as constraints, so pip can only keep them (a resolver that
# wants a different torch, e.g. a cu126 wheel from PyPI, fails the build).
#
# Reproducibility: upstream's file is installed from a copy
# (requirements-pinned.txt) whose only difference is the pydensecrf line, moved
# from the branch to PYDENSECRF_COMMIT; the build fails if that line is not
# found. constraints.txt holds the exact version of every other package in the
# tested image, so dependencies upstream does not pin cannot drift either, and
# `check_runtime.py --frozen` fails the build if what got installed differs from
# it in either direction. Versions are pinned, hashes are not (see VERSIONS.md).
RUN python -m venv --system-site-packages "${VIRTUAL_ENV}" \
    && /usr/bin/python -m pip freeze \
        | grep -iE '^(torch|torchvision|torchaudio|triton|nvidia-[a-z0-9-]+)==' > /app/bd/base-constraints.txt \
    && cat /app/bd/base-constraints.txt \
    && grep -qx "torch==${BASE_TORCH}" /app/bd/base-constraints.txt \
    && PYDENSECRF="pydensecrf @ git+https://github.com/zyddnys/pydensecrf.git" \
    && grep -qxF "${PYDENSECRF}@fix/python313-cython3" /app/requirements.txt \
    && sed "s|^${PYDENSECRF}@fix/python313-cython3\$|${PYDENSECRF}@${PYDENSECRF_COMMIT}|" \
        /app/requirements.txt > /app/bd/requirements-pinned.txt \
    && grep -qxF "${PYDENSECRF}@${PYDENSECRF_COMMIT}" /app/bd/requirements-pinned.txt \
    && test "$(grep -c 'git+' /app/bd/requirements-pinned.txt)" = 1 \
    && pip install --no-cache-dir -c /app/bd/base-constraints.txt -c /app/bd/constraints.txt \
        -r /app/bd/requirements-pinned.txt spin==0.19 \
    && pip check \
    && python /app/bd/check_runtime.py --torch-version "${BASE_TORCH}" \
        --frozen /app/bd/constraints.txt /app/bd/base-constraints.txt \
        --pydensecrf-commit "${PYDENSECRF_COMMIT}" \
    && apt-get remove --yes g++ \
    && apt-get autoremove --yes \
    && rm -rf /var/lib/apt/lists/* /var/cache/apt /root/.cache

FROM deps

ARG MIT_COMMIT=89d7a8ead7fc6f9b21236a6c51d3854ccfe0acbf
ARG BD_VERSION=0.1.0

# The base image's WORKDIR is /workspace; upstream's scripts expect /app.
WORKDIR /app

# ctranslate2 4.8.2 (sugoi) dlopens libcublas.so.12; the CUDA 13 base only has
# libcublas.so.13 and no dependency provides it (checked at build time, see
# VERSIONS.md). Installed without its nvrtc dependency (not needed for this).
COPY requirements-cublas12.txt /app/bd/requirements-cublas12.txt
RUN pip install --no-cache-dir --no-deps --require-hashes -r /app/bd/requirements-cublas12.txt
ENV LD_LIBRARY_PATH="/opt/venv/lib/python3.12/site-packages/nvidia/cublas/lib${LD_LIBRARY_PATH:+:${LD_LIBRARY_PATH}}"
RUN python /app/bd/check_runtime.py --cublas12

COPY verify_models.py /app/bd/verify_models.py

# Models, step 1: upstream's own preparation (all detectors, OCR models and
# inpainters, so they can be picked under Advanced). --continue-on-error keeps
# a single failed optional model from failing the build, as upstream intends.
# Unlike upstream's `a || true && b && c || true`, only the cache copies may
# fail: if the script itself cannot run, the build fails. So does a zero-length
# model file (an interrupted download that --continue-on-error let through, or
# one restored from the build cache): the optional models are not in
# models-expected.json, so nothing later would notice it. A bad file is removed
# from the build cache too, so that the next build downloads it again.
RUN --mount=type=cache,target=/.cache/models \
    (cp -rn /.cache/models/. /app/models/ 2>/dev/null || true) && \
    timeout 5400 python -u /app/docker_prepare.py --continue-on-error < /dev/null && \
    find /app/models -type f -size 0 > /tmp/empty-models.txt && \
    if [ -s /tmp/empty-models.txt ]; then \
        echo "zero-length model files after docker_prepare.py:"; cat /tmp/empty-models.txt; \
        sed 's|^/app/models/|/.cache/models/|' /tmp/empty-models.txt | xargs -r -d '\n' rm -f; \
        exit 1; \
    fi && \
    (cp -rn /app/models/. /.cache/models/ 2>/dev/null || true)

# Models, step 2: the default pipeline (detector default, OCR 48px, inpainter
# lama_large, translator sugoi incl. sugoi-models.zip and the jparacrawl big
# models). Downloads through upstream's ModelWrapper._download(), which checks
# sha256, with retries and no prompts; any failure fails the build. Then records
# size + sha256 of every file for the HEALTHCHECK and the app's repair.
RUN python -u /app/bd/verify_models.py --download --write-manifest /app/bd/models-expected.json < /dev/null \
    && python /app/bd/verify_models.py --manifest /app/bd/models-expected.json --hash

RUN rm -rf /tmp && mkdir /tmp && chmod 1777 /tmp

# Biboo patches to upstream source (listed in NOTICE.md). Fails if any does not apply.
COPY patches/ /app/bd/patches/
RUN cd /app \
    && for p in /app/bd/patches/*.patch; do echo "applying $p"; git apply --verbose "$p" || exit 1; done \
    && python /app/bd/check_runtime.py --patches

COPY entrypoint.py cuda_probe.py healthcheck.py /app/bd/
COPY NOTICE.md VERSIONS.md /app/bd/

LABEL org.opencontainers.image.title="biboo-desktop/translator" \
      org.opencontainers.image.version="${BD_VERSION}" \
      org.opencontainers.image.revision="${MIT_COMMIT}" \
      org.opencontainers.image.source="https://github.com/zyddnys/manga-image-translator" \
      org.opencontainers.image.licenses="GPL-3.0-only" \
      org.opencontainers.image.base.name="docker.io/pytorch/pytorch:2.14.1-cuda13.0-cudnn9-runtime" \
      org.opencontainers.image.base.digest="sha256:3c0b174a1339193a5bcc4b37d737c9f5ca3c4782a2293d3888e4271367eddf44"

ENV BD_VERSION=${BD_VERSION} \
    MIT_USE_GPU=1 \
    MIT_GPU_MODE=full \
    MIT_PORT=8000

WORKDIR /app
EXPOSE 8000
# /app/result is meant to be a mounted volume. /app/models is baked into the
# image and must NOT be mounted over (a mount would hide the baked models).

# Healthy = the default-pipeline model files are intact, the web server answers,
# and the translation instance it started on MIT_PORT+1 is alive (healthcheck.py).
# The instance starts listening well after the web server (about 100 s on CPU on
# the development PC), hence the longer start period; a passing check still marks
# the container healthy at once.
HEALTHCHECK --interval=60s --timeout=20s --start-period=300s --retries=3 \
    CMD python /app/bd/verify_models.py --quiet --manifest /app/bd/models-expected.json \
        && python /app/bd/healthcheck.py \
        || exit 1

ENTRYPOINT ["python", "/app/bd/entrypoint.py"]
