#!/usr/bin/env python3
"""Check (and at build time, download) every model file the default Biboo
pipeline needs: detector `default`, OCR `48px`, inpainter `lama_large`,
translator `sugoi`.

The expected files come from upstream's `_MODEL_MAPPING` of those four model
classes, so nothing is hard-coded here except one rule: every CTranslate2 model
folder must contain `model.bin` (the sugoi folder was once complete-looking
with `model.bin` missing; upstream's `is_downloaded()` only checks that the
folder exists).

Modes:
  verify_models.py                      derive the list from upstream and check it
                                        (single files are also checked against
                                        upstream's sha256)
  verify_models.py --download           download what is missing or wrong through
                                        upstream's ModelWrapper._download() (which
                                        verifies sha256), with retries and no
                                        prompts, then check
  verify_models.py --write-manifest F   after a passing check, record every file
                                        with size and sha256 in F
  verify_models.py --manifest F         check against F only: exists, non-empty,
                                        size matches (no torch import; HEALTHCHECK)
  verify_models.py --manifest F --hash  same, and also compare sha256

Exit code 0 when complete, 1 when anything is missing or wrong (each problem
is printed on its own line), 2 on usage errors.
"""
import argparse
import hashlib
import json
import os
import shutil
import socket
import sys
import time

DEFAULT_MODELS_DIR = os.environ.get("MIT_MODELS_DIR", "/app/models")
DOWNLOAD_ATTEMPTS = 4
RETRY_DELAYS = (10, 30, 60)
SOCKET_TIMEOUT = 60  # seconds; upstream's requests.get() has no timeout of its own


def sha256_of(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def pipeline_classes():
    """The model classes of the default pipeline, taken from upstream."""
    from manga_translator.config import Detector, Ocr, Inpainter, Translator
    from manga_translator.detection import DETECTORS
    from manga_translator.ocr import OCRS
    from manga_translator.inpainting import INPAINTERS
    from manga_translator.translators import OFFLINE_TRANSLATORS

    return [
        DETECTORS[Detector.default],
        OCRS[Ocr.ocr48px],
        INPAINTERS[Inpainter.lama_large],
        OFFLINE_TRANSLATORS[Translator.sugoi],
    ]


def single_file_path(wrapper, map_key, mapping):
    """Final path of a non-archive mapping, resolved the way upstream does."""
    from manga_translator.utils.generic import get_filename_from_url

    path = mapping.get("file", ".")
    if os.path.basename(path) in ("", "."):
        path = os.path.join(path, get_filename_from_url(mapping["url"], map_key))
    return wrapper._get_file_path(path)


def mapping_targets(wrapper):
    """Return ([paths upstream checks], [(file, expected sha256)])."""
    targets, hashed = [], []
    for map_key, mapping in wrapper._MODEL_MAPPING.items():
        if "archive" in mapping:
            for orig, dest in mapping["archive"].items():
                if os.path.basename(dest) in ("", "."):
                    dest = os.path.join(dest, os.path.basename(orig.rstrip("/")))
                targets.append(wrapper._get_file_path(dest))
        else:
            p = single_file_path(wrapper, map_key, mapping)
            targets.append(p)
            if "hash" in mapping:
                hashed.append((p, mapping["hash"].lower()))
    for folder in getattr(wrapper, "_CT2_MODEL_FOLDERS", {}).values():
        targets.append(wrapper._get_file_path(folder, "model.bin"))
    return targets, hashed


def expand(targets):
    """Return (files, problems). Folders expand to the files inside them."""
    files, problems = [], []
    for t in targets:
        if os.path.isdir(t):
            found = [os.path.join(r, n) for r, _, ns in os.walk(t) for n in ns]
            if not found:
                problems.append(f"empty folder: {t}")
            files.extend(found)
        elif os.path.isfile(t):
            files.append(t)
        else:
            problems.append(f"missing: {t}")
    for f in files:
        if os.path.getsize(f) == 0:
            problems.append(f"empty file: {f}")
    return sorted(set(files)), problems


def remove_partials(wrapper):
    shutil.rmtree(wrapper._temp_working_directory, ignore_errors=True)
    for map_key, mapping in wrapper._MODEL_MAPPING.items():
        if "archive" not in mapping:
            part = single_file_path(wrapper, map_key, mapping) + ".part"
            if os.path.exists(part):
                os.remove(part)


def download_class(cls):
    """Download one model class with retries. Never prompts; raises on failure.

    Upstream's ModelWrapper.download() asks "restart the download?" on a hash
    mismatch, which hits EOF in a build and gets skipped. _download() is the
    same code without the prompt: it raises ModelVerificationException instead.
    """
    import asyncio

    wrapper = cls()
    _, hashed = mapping_targets(wrapper)
    for path, expected in hashed:
        if os.path.isfile(path) and sha256_of(path) != expected:
            print(f" -- {path}: sha256 mismatch, removing and downloading again", flush=True)
            os.remove(path)

    for attempt in range(1, DOWNLOAD_ATTEMPTS + 1):
        try:
            asyncio.run(wrapper._download())
            break
        except Exception as e:  # network error, ModelVerificationException, bad archive
            print(f" -- {cls.__name__}: attempt {attempt}/{DOWNLOAD_ATTEMPTS} failed: "
                  f"{type(e).__name__}: {e}", flush=True)
            remove_partials(wrapper)
            if attempt == DOWNLOAD_ATTEMPTS:
                raise RuntimeError(f"could not download models for {cls.__name__}") from e
            time.sleep(RETRY_DELAYS[min(attempt - 1, len(RETRY_DELAYS) - 1)])


def live_check(download):
    from manga_translator.utils import ModelWrapper

    if download:
        socket.setdefaulttimeout(SOCKET_TIMEOUT)
        for cls in pipeline_classes():
            print(f" -- ensuring {cls.__name__}", flush=True)
            download_class(cls)

    targets, hashed = [], []
    for cls in pipeline_classes():
        t, h = mapping_targets(cls())
        targets.extend(t)
        hashed.extend(h)
    files, problems = expand(targets)
    for path, expected in hashed:
        if os.path.isfile(path) and os.path.getsize(path) and sha256_of(path) != expected:
            problems.append(f"wrong hash: {path}")
    return ModelWrapper._MODEL_DIR, files, problems


def manifest_check(manifest_path, models_dir, deep):
    with open(manifest_path, encoding="utf-8") as f:
        manifest = json.load(f)
    problems = []
    for entry in manifest["files"]:
        p = os.path.join(models_dir, entry["path"])
        if not os.path.isfile(p):
            problems.append(f"missing: {p}")
            continue
        size = os.path.getsize(p)
        if size == 0:
            problems.append(f"empty file: {p}")
        elif size != entry["size"]:
            problems.append(f"wrong size: {p} ({size} bytes, expected {entry['size']})")
        elif deep and sha256_of(p) != entry["sha256"]:
            problems.append(f"wrong hash: {p}")
    return len(manifest["files"]), problems


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--download", action="store_true")
    ap.add_argument("--write-manifest", metavar="FILE")
    ap.add_argument("--manifest", metavar="FILE")
    ap.add_argument("--hash", action="store_true", help="with --manifest: also compare sha256")
    ap.add_argument("--models-dir", default=DEFAULT_MODELS_DIR, help="with --manifest (default: %(default)s)")
    ap.add_argument("-q", "--quiet", action="store_true")
    args = ap.parse_args()

    if args.manifest and (args.download or args.write_manifest):
        ap.error("--manifest cannot be combined with --download or --write-manifest")

    if args.manifest:
        count, problems = manifest_check(args.manifest, args.models_dir, args.hash)
    else:
        models_dir, files, problems = live_check(args.download)
        count = len(files)
        if args.write_manifest and not problems:
            entries = [
                {"path": os.path.relpath(f, models_dir).replace(os.sep, "/"),
                 "size": os.path.getsize(f), "sha256": sha256_of(f)}
                for f in files
            ]
            with open(args.write_manifest, "w", encoding="utf-8") as f:
                json.dump({"pipeline": "detector=default ocr=48px inpainter=lama_large translator=sugoi",
                           "files": entries}, f, indent=1)
            if not args.quiet:
                print(f"wrote {args.write_manifest} ({len(entries)} files)")

    for p in problems:
        print(p, file=sys.stderr)
    if problems:
        print(f"models incomplete: {len(problems)} problem(s)", file=sys.stderr)
        return 1
    if not args.quiet:
        print(f"models OK: {count} files")
    return 0


if __name__ == "__main__":
    sys.exit(main())
