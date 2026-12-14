
def switch(link, release):
    tmp = root / ".switch"
    tmp.unlink(missing_ok=True)
    tmp.symlink_to(release.name)
    tmp.replace(link)


def identity(path):
    return json.loads((path / "identity").read_text())


def drain(port, token, live):
    if not live:
        return
    if not live.get("instance_generation"):
        require(live.get("active_sessions") == 0, "legacy proxy busy or authentication failed")
        return
    deadline = time.monotonic() + 15
    while True:
        status = request(port, token, drain=True)
        if status == 204:
            return
        require(status == 409 and time.monotonic() < deadline, "proxy busy or drain failed")
        time.sleep(0.25)


def start_verified(release, stale):
    expected = identity(release)
    require(sha256(release / "proxy") == expected["sha256"], "installed proxy SHA-256 mismatch")
    restart()
    deadline = time.monotonic() + 8
    while time.monotonic() < deadline:
        health = request(port, token)
        if health and health.get("instance_generation") not in stale:
            require(matches(health, expected) and running(), "live authenticated health mismatch")
            return health
        time.sleep(0.2)
    raise RuntimeError("live proxy health timeout")


def activate(candidate, stale):
    if candidate != current:
        if (current / "verified").exists():
            switch(previous, current.resolve())
        switch(current, candidate)
    try:
        health = start_verified(current, stale)
        (current / "verified").touch()
        return health
    except Exception as failure:
        if not (previous / "verified").exists() or current.resolve() == previous.resolve():
            if SYSTEMD:
                control("stop", False)
            else:
                stop_fallback()
            if not (current / "verified").exists():
                current.unlink()
            raise
        switch(current, previous.resolve())
        try:
            start_verified(previous, stale)
        except Exception as recovery:
            raise RuntimeError(f"proxy rollback failed: {recovery}") from failure
        raise RuntimeError(f"proxy upgrade rolled back; previous healthy: {failure}") from failure


def ensure():
    env_path = root / "service.env"
    old = {}
    if env_path.exists():
        for line in env_path.read_text().splitlines():
            key, value = line.split("=", 1)
            old[key] = json.loads(value)
    old_port = int(old.get("NACHO_ACP_PORT", port))
    old_token = old.get("NACHO_ACP_TOKEN", token)
    old_idle = old.get("NACHO_ACP_IDLE_SECS")
    live = request(old_port, old_token)
    known = identity(current) if (current / "verified").exists() else None
    managed = select_release(known)
    pinned = spec["expected_sha256"]
    usable = known and known["proxy_api"] >= minimum and (not pinned or known["sha256"] == pinned)
    changed = configure_unit() if SYSTEMD and usable else False
    if (usable and not changed and old_port == port and token == old_token
            and old_idle == service_env["NACHO_ACP_IDLE_SECS"]
            and matches(live, known) and running()):
        return live
    stale = {(live or {}).get("instance_generation")}
    optional = (managed and known and known["proxy_api"] >= minimum
                and old_port == port and old_token == token and running())
    if usable:
        candidate = current
    else:
        try:
            candidate, generation = stage_release()
        except Exception:
            if optional and matches(live, known):
                return live
            raise
        stale.add(generation)
        if SYSTEMD:
            configure_unit()
        live = request(old_port, old_token)
        stale.add((live or {}).get("instance_generation"))
    if optional:
        require(matches(live, known), "cannot verify running proxy before upgrade")
        status = request(port, token, drain=True)
        if status == 409:
            return live
        require(status == 204, "proxy drain failed")
    else:
        drain(old_port, old_token, live)
    if not known and live and not running():
        stop_legacy(old_port)
    atomic_write(env_path, "".join(f"{k}={json.dumps(v, ensure_ascii=False)}\n"
                                   for k, v in service_env.items()))
    return activate(candidate, stale)


def main():
    os.umask(0o077)
    require(token and 0 < port <= 65535, "missing token or invalid port")
    require(all(v.isprintable() for v in service_env.values()), "invalid service environment")
    root.mkdir(parents=True, exist_ok=True)
    with (root / "deploy.lock").open("w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            health = ensure()
            print(json.dumps({k: health[k] for k in
                              ("ok", "version", "proxy_api", "build_id", "instance_generation")}))
        finally:
            for path in root.glob("release-*"):
                if path not in (current.resolve(), previous.resolve()):
                    shutil.rmtree(path)


spec = json.loads(os.environ["NACHO_ACP_DEPLOY"])
minimum = spec["minimum"]
port = spec["port"]
token = os.environ["NACHO_ACP_TOKEN"]
root = Path.home() / ".local/share/nacho-acp-proxy"
current = root / "current"
previous = root / "previous"
service_env = dict(HOME=str(Path.home()), PATH=f"{Path.home()}/.local/bin:/usr/local/bin:{os.environ['PATH']}",
                   NACHO_ACP_TOKEN=token, NACHO_ACP_BIND="127.0.0.1", NACHO_ACP_PORT=str(port),
                   NACHO_ACP_IDLE_SECS=str(max(int(spec["idle"]), 360)))
try:
    main()
except Exception as error:
    sys.exit(f"error: {error}")
