import fcntl
import os
import pathlib
import stat
import subprocess
import sys
import time

ROOT = pathlib.Path("/tmp/nacho-gh")
PID = ROOT / "pid"
SOCKET = ROOT / "gh.sock"
SCRIPT = ROOT / "bridge.mjs"


def running():
    try:
        pid = int(PID.read_text().strip())
    except (OSError, ValueError):
        return False
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    try:
        return stat.S_ISSOCK(SOCKET.stat().st_mode)
    except OSError:
        return False


with (ROOT / "start.lock").open("a") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    if running():
        sys.exit(0)
    try:
        SOCKET.unlink()
    except OSError:
        pass
    log = (ROOT / "bridge.log").open("ab")
    try:
        proc = subprocess.Popen(
            ["node", str(SCRIPT), str(SOCKET)],
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=log,
            start_new_session=True,
            close_fds=True,
        )
    except OSError as error:
        print(f"GitHub CLI bridge unavailable: {error}", file=sys.stderr)
        sys.exit(1)
    PID.write_text(str(proc.pid))
    deadline = time.time() + 3
    while time.time() < deadline:
        if SOCKET.exists():
            sys.exit(0)
        if proc.poll() is not None:
            break
        time.sleep(0.02)
    sys.exit(1)
