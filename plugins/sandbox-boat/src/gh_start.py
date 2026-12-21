import fcntl
import pathlib
import socket
import subprocess
import sys
import time

ROOT = pathlib.Path("/tmp/nacho-gh")
PID = ROOT / "pid"
SOCKET = ROOT / "gh.sock"
SCRIPT = ROOT / "bridge.mjs"


def socket_listening():
    if not SOCKET.exists():
        return False
    probe = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    probe.settimeout(0.5)
    try:
        probe.connect(str(SOCKET))
        return True
    except OSError:
        return False
    finally:
        probe.close()


with (ROOT / "start.lock").open("a") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    if socket_listening():
        sys.exit(0)
    try:
        SOCKET.unlink()
    except OSError:
        pass
    with (ROOT / "bridge.log").open("ab") as log:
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
        if socket_listening():
            sys.exit(0)
        if proc.poll() is not None:
            break
        time.sleep(0.02)
    sys.exit(1)
