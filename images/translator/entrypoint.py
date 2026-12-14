#!/usr/bin/env python3
"""Start the manga-image-translator web server with the right device flag.

Upstream's server takes `--use-gpu` (everything on the GPU) or
`--use-gpu-limited` (GPU for everything except the offline translator), and
refuses to start if `--use-gpu` is given while torch sees no GPU. A GPU that
torch sees can still be one it cannot run on (see cuda_probe.py). So the flag is
only passed when real CUDA operations work; otherwise the server starts on CPU
and the reason is logged.

Environment:
  MIT_USE_GPU   1 (default) = use the GPU when it works, 0 = force CPU
  MIT_GPU_MODE  full (default) = --use-gpu, limited = --use-gpu-limited
  MIT_PORT      server port inside the container (default 8000)
Extra command-line arguments are passed through to server/main.py.
"""
import os
import subprocess
import sys

PROBE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "cuda_probe.py")
PROBE_TIMEOUT = 180


def run_probe():
    """(ok, detail) from cuda_probe.py, run in its own process so that a crash or
    a hang inside the CUDA libraries cannot take the server down with it."""
    try:
        r = subprocess.run([sys.executable, PROBE], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, timeout=PROBE_TIMEOUT)
    except subprocess.TimeoutExpired:
        return False, f"the CUDA check did not finish in {PROBE_TIMEOUT}s"
    except Exception as e:  # noqa: BLE001 - any failure means "use the CPU"
        return False, f"the CUDA check could not run ({type(e).__name__}: {e})"
    lines = r.stdout.decode("utf-8", "replace").splitlines()
    for line in lines:
        if line.startswith("BIBOO_CUDA_OK "):
            return True, line[len("BIBOO_CUDA_OK "):]
        if line.startswith("BIBOO_CUDA_FAIL "):
            return False, line[len("BIBOO_CUDA_FAIL "):]
    tail = " | ".join(l.strip() for l in lines[-3:] if l.strip())
    return False, f"the CUDA check ended with exit code {r.returncode} and no result ({tail[:400]})"


def choose_device(want_gpu, mode, probe=run_probe):
    """(server flags, description for the log)."""
    if not want_gpu:
        return [], "cpu"
    ok, detail = probe()
    if not ok:
        return [], f"cpu (MIT_USE_GPU=1, but the GPU cannot be used: {detail})"
    if mode == "limited":
        return ["--use-gpu-limited"], f"gpu-limited ({detail}; offline translator on CPU)"
    return ["--use-gpu"], f"gpu ({detail})"


def main():
    want_gpu = os.environ.get("MIT_USE_GPU", "1").strip().lower() not in ("0", "false", "no", "off", "")
    mode = os.environ.get("MIT_GPU_MODE", "full").strip().lower()
    port = os.environ.get("MIT_PORT", "8000")

    cmd = [sys.executable, "server/main.py", "--host", "0.0.0.0", "--port", port, "--start-instance"]
    flags, device = choose_device(want_gpu, mode)
    cmd.extend(flags)
    print(f"[biboo] device: {device}", flush=True)

    cmd.extend(sys.argv[1:])
    print("[biboo] exec: " + " ".join(cmd), flush=True)
    os.chdir("/app")
    os.execv(cmd[0], cmd)


if __name__ == "__main__":
    main()
