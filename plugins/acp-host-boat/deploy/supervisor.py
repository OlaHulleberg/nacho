
UNIT = "nacho-acp-proxy.service"
UNIT_DIR = Path("/etc/systemd/system")
SYSTEMD = Path("/run/systemd/system").is_dir() and shutil.which("systemctl")
SUDO = [] if os.getuid() == 0 else ["sudo", "-n"]


def atomic_write(file, data):
    with tempfile.NamedTemporaryFile(dir=file.parent, delete=False, mode="w") as tmp:
        tmp.write(data)
    os.replace(tmp.name, file)


def control(verb, check=True):
    args = [verb] if verb == "daemon-reload" else [verb, UNIT]
    return subprocess.run(SUDO + ["systemctl", *args], check=check,
                          stdout=subprocess.DEVNULL, timeout=20).returncode == 0


def configure_unit():
    require(re.fullmatch(r"/[a-zA-Z0-9/_.-]+", str(root)), "unsupported systemd home path")
    unit = f"""[Unit]
Description=Nacho ACP proxy (unit v1)
After=network.target
StartLimitIntervalSec=60
StartLimitBurst=5

[Service]
Type=exec
User={os.getuid()}
WorkingDirectory={Path.home()}
EnvironmentFile={root}/service.env
ExecStart={root}/current/proxy --bind 127.0.0.1
Restart=always
RestartSec=2
TimeoutStopSec=15
KillMode=mixed
StandardOutput=journal
StandardError=journal

[Install]
WantedBy=multi-user.target
"""
    target = UNIT_DIR / UNIT
    changed = not target.exists() or target.read_text() != unit
    if changed:
        local = root / UNIT
        atomic_write(local, unit)
        subprocess.run(SUDO + ["install", "-m", "0644", local, target], check=True)
        control("daemon-reload")
    if changed or not control("is-enabled", False):
        control("enable")
    return changed


FALLBACK = """
import fcntl, os, pathlib, signal, subprocess, time
root = pathlib.Path(__file__).parent
lock = (root / 'supervisor.lock').open('w')
fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
(root / 'supervisor.pid').write_text(str(os.getpid()))
starts = []
def stop(*args):
    raise SystemExit()
signal.signal(signal.SIGTERM, stop)
while True:
    starts = [t for t in starts if time.monotonic() - t < 60]
    if len(starts) >= 5:
        break
    starts.append(time.monotonic())
    child = subprocess.Popen([root / 'current/proxy', '--bind', '127.0.0.1'])
    try:
        child.wait()
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=15)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()
    time.sleep(1)
"""


def fallback_pid():
    try:
        pid = int((root / "supervisor.pid").read_text())
        argv = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
        if os.fsencode(root / "supervisor.py") in argv:
            return pid
    except (OSError, ValueError):
        pass
    return None


def stop_fallback():
    pid = fallback_pid()
    if pid:
        os.kill(pid, signal.SIGTERM)
        for _ in range(170):
            if not fallback_pid():
                return
            time.sleep(0.1)
        raise RuntimeError("fallback supervisor stop timeout")


def restart():
    stop_fallback()
    if SYSTEMD:
        control("reset-failed", False)
        control("restart")
    else:
        script = root / "supervisor.py"
        atomic_write(script, FALLBACK)
        with (root / "service.log").open("ab") as log:
            subprocess.Popen([sys.executable, "-I", script], env=service_env, cwd=Path.home(),
                             start_new_session=True, stdin=subprocess.DEVNULL, stdout=log, stderr=log)


def running():
    return control("is-active", False) if SYSTEMD else fallback_pid() is not None


def stop_legacy(port):
    executable = shutil.which(spec["start_command"], path=service_env["PATH"])
    if not executable:
        return
    for proc in Path("/proc").glob("[0-9]*"):
        try:
            if proc.stat().st_uid != os.getuid() or not (proc / "exe").samefile(executable):
                continue
            args = (proc / "cmdline").read_bytes().split(b"\0")
            if b"--port" in args and args[args.index(b"--port") + 1] == str(port).encode():
                os.kill(int(proc.name), signal.SIGTERM)
                return
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            continue
