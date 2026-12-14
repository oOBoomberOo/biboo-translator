#!/usr/bin/env python3
"""Container health check for the two server processes (the model files are
checked by verify_models.py, see the HEALTHCHECK in the Dockerfile).

  1. the web server on MIT_PORT answers GET /
  2. the translation instance it started (`--start-instance`, always MIT_PORT + 1
     in upstream's server/main.py) is alive: GET /is_locked answers with JSON
     that has a "locked" field. That route takes no nonce.

The web server keeps answering when the instance process has died, and every
translation then fails, so the first check alone is not enough.

The instance runs the models on its event loop, so while it is translating it
may accept a connection and not answer in time. That is "busy", not "dead":
only a refused connection or a wrong answer fails the check.

Prints one line and exits 1 on failure.
"""
import json
import os
import socket
import sys
import urllib.error
import urllib.request

HOST = "127.0.0.1"


def fail(msg):
    print(f"unhealthy: {msg}", flush=True)
    return 1


def main():
    port = int(os.environ.get("MIT_PORT", "8000"))
    try:
        urllib.request.urlopen(f"http://{HOST}:{port}/", timeout=8).read(1)
    except Exception as e:  # noqa: BLE001
        return fail(f"web server on port {port}: {e}")

    inst = port + 1
    try:
        socket.create_connection((HOST, inst), timeout=3).close()
    except OSError as e:
        return fail(f"translation instance on port {inst} is not listening: {e}")
    try:
        body = urllib.request.urlopen(f"http://{HOST}:{inst}/is_locked", timeout=5).read(4096)
    except urllib.error.HTTPError as e:
        return fail(f"translation instance on port {inst}: /is_locked returned HTTP {e.code}")
    except (socket.timeout, TimeoutError):
        print(f"ok (translation instance on port {inst} is busy)", flush=True)
        return 0
    except urllib.error.URLError as e:
        if isinstance(e.reason, (socket.timeout, TimeoutError)):
            print(f"ok (translation instance on port {inst} is busy)", flush=True)
            return 0
        return fail(f"translation instance on port {inst}: {e.reason}")
    except OSError as e:
        return fail(f"translation instance on port {inst}: {e}")
    try:
        locked = json.loads(body)["locked"]
    except Exception:  # noqa: BLE001
        return fail(f"translation instance on port {inst}: unexpected /is_locked answer {body[:80]!r}")
    print(f"ok (translation instance {'working' if locked else 'idle'})", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
