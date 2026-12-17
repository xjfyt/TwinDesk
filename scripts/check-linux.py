"""Smoke-test an unpacked desktop under xvfb-run and dbus-run-session."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def check(bundle):
    os.environ.pop("WAYLAND_DISPLAY", None)
    os.environ["XDG_SESSION_TYPE"] = "x11"
    helper = bundle / "helpers/macshare-linuxhelper"
    replies = subprocess.check_output(
        [helper], input='{"cmd":"ping","id":2}\n', text=True, timeout=15
    )
    if not any(r.get("id") == 2 and r.get("ok") is True
               for r in map(json.loads, replies.splitlines())):
        raise SystemExit("Linux helper did not acknowledge ping")

    with tempfile.TemporaryDirectory() as home:
        env = dict(os.environ, HOME=home, XDG_RUNTIME_DIR=home,
                   TWINDESK_PROFILE=f"{home}/profile", TWINDESK_PORT="0",
                   TWINDESK_DISCOVERY_PORT="58872", TWINDESK_NAME="TwinDesk CI")
        with subprocess.Popen([bundle / "TwinDesk"], env=env) as app:
            try:
                window = subprocess.check_output(
                    ["xdotool", "search", "--sync", "--onlyvisible", "--name", "^TwinDesk$"],
                    text=True, timeout=30,
                ).splitlines()[0]
                subprocess.run(["xdotool", "getwindowgeometry", window], check=True)
                if app.poll() is not None:
                    raise SystemExit("TwinDesk exited during startup")
            finally:
                app.terminate()
                try:
                    app.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    app.kill()


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve())
