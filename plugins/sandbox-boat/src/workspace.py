import base64
import difflib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import urllib.parse

root = Path(sys.argv[1])
operation = sys.argv[2]
baseline = root.with_name(".nacho-baseline.json")
stat_cache = root.with_name(".nacho-stat-cache.json")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def target(directory, name):
    if "\\" in name or any(p in ("", ".", "..", ".git") for p in name.split("/")):
        raise ValueError(f"Invalid workspace path: {name}")
    base = directory.resolve()
    path = base / name
    if path.is_symlink() or path.resolve() != path:
        raise ValueError(f"Refusing symbolic link: {name}")
    return path


def read(path):
    if path.is_symlink():
        return {"link": os.readlink(path)}
    if not path.exists():
        return None
    data = path.read_bytes()
    if b"\x00" in data[:8192]:
        return {"binary": digest(data)}
    try:
        return data.decode()
    except UnicodeDecodeError:
        return {"binary": digest(data)}


def load_stat_cache():
    try:
        data = json.loads(stat_cache.read_bytes())
        return data if isinstance(data, dict) else {}
    except Exception:
        return {}


def save_stat_cache(entries):
    try:
        tmp = root.with_name(".nacho-stat-cache.tmp")
        tmp.write_text(json.dumps(entries, separators=(",", ":")))
        tmp.replace(stat_cache)
    except Exception:
        pass


def snapshot(directory, old_files=None, cache=None):
    def fail(error):
        raise error

    files = {}
    next_cache = {} if cache is not None else None
    for folder, dirs, names in os.walk(directory, onerror=fail):
        dirs[:] = [d for d in dirs if d not in (".git", "target", "node_modules", "dist", "build")]
        for name in names + [d for d in dirs if (Path(folder) / d).is_symlink()]:
            path = Path(folder) / name
            if name == ".git":
                continue
            is_link = path.is_symlink()
            if not is_link and not path.is_file():
                continue
            rel = str(path.relative_to(directory))
            if is_link or cache is None or old_files is None:
                files[rel] = read(path)
                continue
            st = os.lstat(path)
            sig = [st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns]
            cached = cache.get(rel)
            val = None
            hit = False
            if isinstance(cached, list) and len(cached) == 5 and cached[:4] == sig:
                marker = cached[4]
                if marker == "$B" and rel in old_files:
                    val = old_files[rel]
                    next_cache[rel] = cached
                    hit = True
                elif isinstance(marker, dict) and "binary" in marker:
                    val = marker
                    next_cache[rel] = cached
                    hit = True
            if not hit:
                val = read(path)
                if old_files.get(rel) == val:
                    next_cache[rel] = sig + ["$B"]
                elif isinstance(val, dict) and "binary" in val:
                    next_cache[rel] = sig + [val]
            files[rel] = val
    if next_cache is not None:
        save_stat_cache(next_cache)
    return files


def git_run(directory, args, data=None, check=True):
    return subprocess.run(
        ["git", *args],
        cwd=directory,
        check=check,
        input=data,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )


def git_ok(directory, args):
    return git_run(directory, args, check=False).returncode == 0


def git_text(directory, args):
    return git_run(directory, args).stdout.decode(errors="replace").strip()


def clean_remote(raw):
    value = (raw or "").strip()
    if not value:
        return None
    if "://" in value:
        parsed = urllib.parse.urlsplit(value)
        if parsed.username or parsed.password or parsed.query or parsed.fragment:
            raise ValueError("Remote URL must not contain credentials or query data")
    return value


def set_origin(directory, remote):
    if not remote:
        git_run(directory, ["remote", "remove", "origin"], check=False)
        return
    if git_ok(directory, ["remote", "get-url", "origin"]):
        git_run(directory, ["remote", "set-url", "origin", remote])
    else:
        git_run(directory, ["remote", "add", "origin", remote])
    git_run(directory, ["config", "--unset-all", "remote.origin.pushurl"], check=False)


def has_commit(directory, commit):
    return git_ok(directory, ["rev-parse", "--verify", commit + "^{commit}"])


def ensure_commit(directory, commit):
    if has_commit(directory, commit):
        return
    for args in (["fetch", "--depth=1", "origin", commit], ["fetch", "origin", commit]):
        git_run(directory, args, check=False)
        if has_commit(directory, commit):
            return
    raise ValueError(f"Pinned commit {commit} is unavailable from origin")


def checkout_repo(directory, repo):
    commit = (repo.get("commit") or "").strip()
    branch = (repo.get("branch") or "").strip()
    if commit:
        ensure_commit(directory, commit)
        if branch and branch != "HEAD":
            git_run(directory, ["checkout", "--force", "-B", branch, commit])
            current = git_text(directory, ["branch", "--show-current"])
            if current != branch:
                raise ValueError(f"Failed to restore branch {branch}")
        else:
            git_run(directory, ["checkout", "--force", "--detach", commit])
        head = git_text(directory, ["rev-parse", "HEAD"])
        if head.lower() != commit.lower():
            raise ValueError(f"Checkout did not reach pinned commit {commit}")
    elif branch and branch != "HEAD":
        git_run(directory, ["checkout", "--force", branch])
        current = git_text(directory, ["branch", "--show-current"])
        if current != branch:
            raise ValueError(f"Failed to restore branch {branch}")


def hydrate(directory, repo):
    remote = clean_remote(os.environ.get("NACHO_GIT_REMOTE_URL")) or clean_remote(
        repo.get("remote_url")
    )
    origin = clean_remote(os.environ.get("NACHO_GIT_CANONICAL_URL")) or remote
    if repo.get("bundle_base64"):
        bundle = directory.with_name("repo.bundle")
        bundle.write_bytes(base64.b64decode(repo["bundle_base64"], validate=True))
        git_run(directory, ["clone", str(bundle), "."])
        if origin:
            set_origin(directory, origin)
        checkout_repo(directory, repo)
        if not origin:
            set_origin(directory, None)
    elif remote or repo.get("remote_url"):
        clone_remote = remote or repo["remote_url"]
        branch = (repo.get("branch") or "").strip()
        cloned = False
        if branch and branch != "HEAD":
            clone_try = git_run(
                directory,
                [
                    "clone",
                    "--depth",
                    "1",
                    "--no-tags",
                    "--single-branch",
                    "--branch",
                    branch,
                    "--",
                    clone_remote,
                    ".",
                ],
                check=False,
            )
            cloned = clone_try.returncode == 0
        if not cloned:
            for entry in directory.iterdir():
                if entry.is_dir() and not entry.is_symlink():
                    shutil.rmtree(entry, ignore_errors=True)
                else:
                    entry.unlink(missing_ok=True)
            git_run(
                directory,
                ["clone", "--depth", "1", "--no-tags", "--", clone_remote, "."],
            )
        set_origin(directory, origin)
        checkout_repo(directory, repo)
    else:
        checkout_repo(directory, repo)
    if repo.get("patch"):
        git_run(directory, ["apply", "--whitespace=nowarn", "-"], data=repo["patch"].encode())
    ensure_git_defaults(directory)


def set_git_default(directory, key, value):
    if not git_ok(directory, ["config", "--get", key]):
        git_run(directory, ["config", key, value])


def ensure_git_defaults(directory):
    if not (directory / ".git").exists():
        return
    for key, value in (
        ("user.name", "Nacho"),
        ("user.email", "nacho@local"),
        ("push.autoSetupRemote", "true"),
    ):
        set_git_default(directory, key, value)
    if not git_ok(directory, ["config", "--get", "remote.origin.url"]):
        return
    branch_run = git_run(directory, ["symbolic-ref", "--short", "HEAD"], check=False)
    if branch_run.returncode != 0:
        return
    branch = branch_run.stdout.decode(errors="replace").strip()
    if not branch:
        return
    set_git_default(directory, f"branch.{branch}.remote", "origin")
    set_git_default(directory, f"branch.{branch}.merge", f"refs/heads/{branch}")


def apply(directory, updates):
    for name, text in updates.items():
        path = target(directory, name)
        if text is None:
            path.unlink(missing_ok=True)
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(text.encode())


def staged_chunks(request):
    updates = {}
    for path in request.get("chunks", []):
        chunk = Path(path)
        data = json.loads(chunk.read_text())
        updates.update(data)
        chunk.unlink(missing_ok=True)
    return updates


def discard_staged(key):
    staged = Path(f"/tmp/nacho-{key}.json")
    if staged.exists():
        data = staged.read_bytes()
        staged.unlink()
        if digest(data) == key.rsplit("x", 1)[-1]:
            for path in json.loads(data).get("chunks", []):
                Path(path).unlink(missing_ok=True)


def verified_successor_delta(request, state):
    # Older controllers could lose one completed sync. Only skip inputs if the
    # exact predecessor + matching subset hashes to the committed VM revision.
    if not request.get("rehydrate") and not request.get("chunks") and not request.get("deleted"):
        files = request["files"]
        synced = {k: v for k, v in files.items() if state["files"].get(k) == v}
        candidate = json.dumps({**request, "files": synced}, ensure_ascii=False, separators=(",", ":"))
        if synced and digest(candidate.encode()) == state["revision"]:
            return {k: v for k, v in files.items() if k not in synced}
    raise ValueError("Missing or stale workspace baseline")


def sync(request, state, temp, revision):
    repo = request["hydration"] or {}
    updates = {**repo.get("untracked_files", {}), **request.get("files", {})}
    updates.update(staged_chunks(request))
    updates.update(dict.fromkeys(request.get("deleted", [])))
    if request["initial"]:
        if state or (root.exists() and any(root.iterdir())):
            raise ValueError("Workspace already exists without a matching baseline")
        directory = temp / "checkout"
        directory.mkdir()
        hydrate(directory, repo)
        apply(directory, updates)
        files = snapshot(directory)
        directory.replace(root)
    else:
        if not state or not root.is_dir():
            raise ValueError("Missing or stale workspace baseline")
        if state["revision"] != request["previous"]:
            updates = verified_successor_delta(request, state)
        files = state["files"]
        for name, new in updates.items():
            current = read(target(root, name))
            if current != files.get(name) and current != new:
                raise ValueError(f"Workspace conflict: {name}")
        apply(root, updates)
        for name, value in updates.items():
            if value is None:
                files.pop(name, None)
            else:
                files[name] = value
        if request.get("rehydrate") and repo and (root / ".git").exists():
            remote = clean_remote(os.environ.get("NACHO_GIT_REMOTE_URL")) or clean_remote(
                repo.get("remote_url")
            )
            origin = clean_remote(os.environ.get("NACHO_GIT_CANONICAL_URL")) or remote
            if origin:
                set_origin(root, origin)
            checkout_repo(root, repo)
    ensure_git_defaults(root)
    saved = temp / "baseline.json"
    saved.write_text(json.dumps({"revision": revision, "files": files}))
    saved.replace(baseline)
    stat_cache.unlink(missing_ok=True)


def diff(name, before, after):
    old = (before or "").splitlines(keepends=True)
    new = (after or "").splitlines(keepends=True)
    chunks = difflib.unified_diff(old, new, "a/" + name if before is not None else "/dev/null",
                                  "b/" + name if after is not None else "/dev/null")
    lines, patch = [], []
    added = removed = 0
    for index, line in enumerate(chunks):
        patch.append(line if line.endswith("\n") else line + "\n\\ No newline at end of file\n")
        if index < 2:
            continue
        if line.startswith("@@"):
            previous, current = [int(s[1:].split(",")[0]) for s in line.split()[1:3]]
            continue
        kind = {"+": "add", "-": "remove", " ": "context"}[line[0]]
        lines.append(dict(kind=kind, line_no=previous if kind == "remove" else current,
                          text=line[1:].rstrip("\n")))
        added += kind == "add"
        removed += kind == "remove"
        previous += kind != "add"
        current += kind != "remove"
    return dict(path=name, additions=added, deletions=removed, lines=lines, unified="".join(patch))


def changes(state):
    if not state or not root.is_dir():
        raise ValueError("Missing workspace or baseline")
    old = state["files"]
    new = snapshot(root, old, load_stat_cache())
    files, deleted, diffs, statuses, bases, conflicts = {}, [], {}, [], {}, []
    for name in sorted(old.keys() | new.keys()):
        before, after = old.get(name), new.get(name)
        if before == after:
            continue
        status_code = "D" if after is None else "A" if before is None else "M"
        if isinstance(before, dict) or isinstance(after, dict):
            conflicts.append(name)
            diffs[name] = dict(path=name, additions=0, deletions=0, lines=[], unified="Binary file changed\n")
            statuses.append(dict(path=name, status=status_code, additions=0, deletions=0))
            continue
        bases[name] = None if before is None else dict(sha256=digest(before.encode()), size=len(before.encode()))
        if after is None:
            deleted.append(name)
        else:
            files[name] = after
        change = diffs[name] = diff(name, before, after)
        statuses.append(dict(path=name, status=status_code,
                             additions=change["additions"], deletions=change["deletions"]))
    repo = (root / ".git").exists()
    branch = (
        subprocess.check_output(["git", "branch", "--show-current"], cwd=root).decode().strip()
        or None
    ) if repo else None
    status = dict(is_repo=repo, branch=branch, files=statuses,
                  total_additions=sum(d["additions"] for d in statuses),
                  total_deletions=sum(d["deletions"] for d in statuses))
    print(json.dumps(dict(source="boat_vm", bases=bases, files=files, deleted_files=deleted, conflicts=conflicts, status=status, diffs=diffs)))


def send_part(upload, number, data):
    import http.client
    import time

    url = urllib.parse.urlsplit(upload["url"])
    if url.scheme != "https" or not url.hostname or "@" in url.netloc or url.query or url.fragment:
        raise ValueError("Invalid upload endpoint")
    path = f"{url.path}/part/{number}"
    headers = {"Authorization": "Bearer " + upload["token"], "Content-Type": "application/octet-stream"}
    for attempt in range(3):
        conn = http.client.HTTPSConnection(url.hostname, url.port, timeout=60)
        try:
            conn.request("PUT", path, body=data, headers=headers)
            response = conn.getresponse()
            if response.status == 200:
                return json.loads(response.read(4096))["etag"]
            if response.status != 429 and response.status < 500:
                raise ValueError(f"Upload rejected: {response.status}")
        except (OSError, http.client.HTTPException):
            pass
        finally:
            conn.close()
        if attempt < 2:
            time.sleep(2 ** attempt)
    raise ValueError("File transfer interrupted; retry attaching the file")


def upload_output(fd, info):
    upload = json.loads(os.environ["NACHO_UPLOAD"])
    if not stat.S_ISREG(info.st_mode) or info.st_size > min(upload["limit"], 512 * 1024 * 1024):
        raise ValueError("Expected a regular file up to 512 MiB")
    part_bytes = upload["part_bytes"]
    if part_bytes != 8 * 1024 * 1024:
        raise ValueError("Invalid upload part size")
    etags = []
    remaining = info.st_size
    with os.fdopen(fd, "rb", closefd=False) as file:
        while remaining:
            size = min(remaining, part_bytes)
            data = file.read(size)
            if len(data) != size:
                raise ValueError("File truncated during upload")
            etags.append(send_part(upload, len(etags) + 1, data))
            remaining -= size
            del data
    final = os.fstat(fd)
    if (final.st_size, final.st_mtime_ns, final.st_ctime_ns) != (info.st_size, info.st_mtime_ns, info.st_ctime_ns):
        raise ValueError("File changed during upload")
    print(json.dumps(dict(size_bytes=info.st_size, etags=etags)))


def read_bytes():
    parts = os.environ["NACHO_READ_PATH"].split("/")
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    fd = os.open(root, flags | os.O_DIRECTORY)
    try:
        for part in parts:
            if not part or part.startswith(".") or "\\" in part:
                raise ValueError("Invalid workspace path")
            child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        info = os.fstat(fd)
        if operation == "upload_output":
            return upload_output(fd, info)
        limit = 4 * 1024 * 1024
        if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
            raise ValueError("Expected a regular file up to 4 MiB")
        with os.fdopen(fd, "rb", closefd=False) as file:
            data = file.read(limit + 1)
        if len(data) != info.st_size:
            raise ValueError("File changed during read")
        print(json.dumps(dict(size_bytes=len(data), bytes_base64=base64.b64encode(data).decode())))
    finally:
        os.close(fd)


root.parent.mkdir(parents=True, exist_ok=True)
with root.with_name(".nacho-lock").open("a") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    if operation in ("read_bytes", "upload_output"):
        read_bytes()
        sys.exit(0)
    saved = json.loads(baseline.read_bytes()) if baseline.exists() else None
    if operation == "changes":
        changes(saved)
    elif operation.startswith("reconcile"):
        # Removing the unique manifest under the apply lock fences a delayed submitter.
        discard_staged(operation.removeprefix("reconcile"))
        if saved and not root.is_dir():
            raise ValueError("Missing workspace")
        print(json.dumps(saved["revision"] if saved else None))
    else:
        revision = operation.rsplit("x", 1)[-1]
        if saved and saved["revision"] == revision and root.is_dir():
            discard_staged(operation)
            sys.exit(0)
        staged = Path(f"/tmp/nacho-{operation}.json")
        if not staged.exists():
            raise ValueError("Workspace sync superseded or staging unavailable")
        data = staged.read_bytes()
        staged.unlink()
        if digest(data) != revision:
            raise ValueError("Incomplete workspace upload")
        with tempfile.TemporaryDirectory(dir=root.parent) as tmp:
            sync(json.loads(data), saved, Path(tmp), revision)
