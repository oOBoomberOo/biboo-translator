#!/usr/bin/env python3
"""Does CUDA actually work in this container? Runs real operations on the GPU.

`torch.cuda.is_available()` alone is not enough: it is True for any card the
driver exposes, including cards this torch build has no kernels for (the build
covers the architectures in `torch.cuda.get_arch_list()`, sm_75 and up, so e.g.
a GTX 10xx is "available" and then fails on its first operation).

Prints exactly one result line and exits 0 in both cases:
  BIBOO_CUDA_OK <device name> | sm_<capability>
  BIBOO_CUDA_FAIL <why>
A crash of the interpreter (no result line, non-zero exit) also means "no".

The Biboo app runs this same file with `python -c` inside the image (it is
compiled into the app), so it must stay self-contained: standard library and
torch only, no relative imports, no arguments.
"""
import sys


def probe():
    """(ok, detail): detail is the device on success and the reason on failure."""
    try:
        import torch
        if not torch.cuda.is_available():
            return False, "torch sees no CUDA device (torch.cuda.is_available() is False)"
        name = torch.cuda.get_device_name(0)
        major, minor = torch.cuda.get_device_capability(0)
        device = f"{name} | sm_{major}{minor}"
    except Exception as e:  # noqa: BLE001 - any failure means "use the CPU"
        return False, f"{type(e).__name__}: {e}"
    try:
        import torch.nn.functional as F
        total = torch.zeros(8, device="cuda").add(1).sum().item()
        if total != 8.0:
            return False, f"{device}: wrong result from a CUDA operation ({total})"
        # A small convolution, so cuDNN is exercised too.
        out = F.conv2d(torch.ones(1, 1, 8, 8, device="cuda"), torch.ones(1, 1, 3, 3, device="cuda"))
        if out.sum().item() != 324.0:
            return False, f"{device}: wrong result from a CUDA convolution"
        torch.cuda.synchronize()
    except Exception as e:  # noqa: BLE001
        arches = ",".join(torch.cuda.get_arch_list())
        reason = " ".join(f"{type(e).__name__}: {e}".split())
        return False, f"{device}: a CUDA operation failed ({reason[:400]}); this build supports {arches}"
    return True, device


def main():
    ok, detail = probe()
    print(f"{'BIBOO_CUDA_OK' if ok else 'BIBOO_CUDA_FAIL'} {detail}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
