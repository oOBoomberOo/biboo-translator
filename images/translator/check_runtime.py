#!/usr/bin/env python3
"""Static runtime checks for the translator image.

  check_runtime.py --torch-version V   torch is exactly V (the base image's build),
                                       CUDA 13.x, sm_120 in the arch list
  check_runtime.py --cublas12          libcublas.so.12 loads (needed by ctranslate2)
  check_runtime.py --gpu               real CUDA operations work on the device
                                       (cuda_probe.py); prints its capability
  check_runtime.py --patches           the baked-in source patches are present
  check_runtime.py --frozen C [C...] --pydensecrf-commit SHA
                                       `pip freeze` equals the constraints files
                                       (the first one must be fully installed) and
                                       pydensecrf is at the pinned git commit

Prints one line per check and exits 1 if any check fails.
"""
import argparse
import re
import subprocess
import sys

failures = []


def check(name, ok, detail):
    print(f"{'PASS' if ok else 'FAIL'} {name}: {detail}", flush=True)
    if not ok:
        failures.append(name)


def _norm(name):
    return re.sub(r"[-_.]+", "-", name).lower()


def _pins(path):
    pins = {}
    for line in open(path, encoding="utf-8"):
        line = line.split("#", 1)[0].strip()
        if line:
            name, _, version = line.partition("==")
            pins[_norm(name)] = version
    return pins


def check_frozen(files, pydensecrf_commit):
    """`pip freeze` must match the constraints files exactly, in both directions."""
    allowed = {}
    for f in files:
        allowed.update(_pins(f))
    freeze = subprocess.run([sys.executable, "-m", "pip", "freeze"], check=True, stdout=subprocess.PIPE,
                            text=True).stdout.splitlines()
    wrong, direct, seen = [], [], set()
    for line in (l.strip() for l in freeze):
        if not line:
            continue
        if " @ " in line:
            direct.append(line)
            continue
        name, _, version = line.partition("==")
        seen.add(_norm(name))
        if allowed.get(_norm(name)) != version:
            wrong.append(f"{line} (constraints: {allowed.get(_norm(name), 'not listed')})")
    missing = sorted(n for n in _pins(files[0]) if n not in seen)
    check("installed packages match the constraints", not wrong,
          f"{len(seen)} packages" if not wrong else "; ".join(wrong[:20]))
    check("every constrained package is installed", not missing,
          f"{len(_pins(files[0]))} in {files[0]}" if not missing else ", ".join(missing[:20]))
    expected = [f"pydensecrf @ git+https://github.com/zyddnys/pydensecrf.git@{pydensecrf_commit}"]
    check("only pydensecrf comes from git, at the pinned commit", direct == expected, "; ".join(direct) or "none")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--torch-version")
    ap.add_argument("--cublas12", action="store_true")
    ap.add_argument("--gpu", action="store_true")
    ap.add_argument("--patches", action="store_true")
    ap.add_argument("--frozen", nargs="+", metavar="CONSTRAINTS")
    ap.add_argument("--pydensecrf-commit")
    a = ap.parse_args()

    if a.frozen:
        check_frozen(a.frozen, a.pydensecrf_commit)

    if a.torch_version or a.gpu:
        import torch
        cuda = torch.version.cuda or ""
        arches = torch.cuda.get_arch_list()
        if a.torch_version:
            check("torch version", torch.__version__ == a.torch_version,
                  f"{torch.__version__} (expected {a.torch_version}) from {torch.__file__}")
        check("torch CUDA 13", cuda.startswith("13"), f"torch.version.cuda={cuda}")
        check("sm_120 in arch list", "sm_120" in arches, ",".join(arches))
        if a.gpu:
            # Real CUDA operations, not just is_available() (see cuda_probe.py,
            # which lives next to this file in the image).
            import cuda_probe
            ok, detail = cuda_probe.probe()
            check("cuda operations work", ok, detail)
            cap = torch.cuda.get_device_capability(0) if torch.cuda.is_available() else None
            check("device capability", cap == (12, 0), str(cap))

    if a.cublas12:
        import ctypes
        try:
            lib = ctypes.CDLL("libcublas.so.12")
            check("libcublas.so.12 loads", True, str(lib))
        except OSError as e:
            check("libcublas.so.12 loads", False, str(e))

    if a.patches:
        src = open("/app/manga_translator/mode/share.py", encoding="utf-8").read()
        start = src.index('@app.post("/simple_execute/{method_name}")')
        end = src.index("@app.post(", start + 1)
        handler = src[start:end]
        check("patch 0001 (streaming flag reset)",
              "self.manga._is_streaming_mode = False" in handler,
              "reset line inside /simple_execute handler")
        main_py = open("/app/server/main.py", encoding="utf-8").read()
        check("upstream absolute RESULT_ROOT",
              'RESULT_ROOT = (BASE_DIR.parent / "result").resolve()' in main_py,
              "server/main.py (upstream, not patched by us)")
        instance_py = open("/app/server/instance.py", encoding="utf-8").read()
        check("patch 0002 (nonce sent to instance)",
              "os.environ['MT_WEB_NONCE'] = nonce" in main_py
              and instance_py.count("headers=_nonce_headers()") == 2,
              "server/main.py publishes nonce, server/instance.py sends X-Nonce")

    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
