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
import time
import urllib.parse

SKIP_DIRS = {".git", "target", "node_modules", "dist", "build", ".wrangler"}
MAX_SYNC_FILE_BYTES = 512 * 1024
MAX_TOTAL_SYNC_BYTES = 2 * 1024 * 1024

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


def cached_read(path, rel, st, old_files, cache, next_cache):
    sig = [st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns]
    cached = cache.get(rel)
    if isinstance(cached, list) and len(cached) == 5 and cached[:4] == sig:
        marker = cached[4]
        if marker == "$B" and rel in old_files:
            next_cache[rel] = cached
            return old_files[rel]
        if isinstance(marker, dict) and "binary" in marker:
            next_cache[rel] = cached
            return marker
    value = read(path)
    if old_files.get(rel) == value:
        next_cache[rel] = sig + ["$B"]
    elif isinstance(value, dict) and "binary" in value:
        next_cache[rel] = sig + [value]
    return value


def is_valid_sync_path(name):
    parts = name.split("/")
    return (
        "\\" not in name and os.fsencode(name).decode(errors="replace") == name
        and not any(p in ("", ".", "..", ".git") for p in parts)
        and SKIP_DIRS.isdisjoint(parts[:-1])
    )


def sync_changes(state):
    if not state or not root.is_dir():
        print(json.dumps(dict(revision=None, files={}, deleted_files=[])))
        return
    old = state["files"]
    pending = set(state.get("pending", []))
    cache, next_cache = load_stat_cache(), {}
    seen_or_skipped = set()
    files = {}
    total = 0
    for folder, dirs, names in os.walk(root):
        dirs[:] = [d for d in dirs if d not in SKIP_DIRS]
        for entry in names:
            path = Path(folder) / entry
            name = str(path.relative_to(root))
            seen_or_skipped.add(name)
            if not is_valid_sync_path(name):
                continue
            try:
                st = os.lstat(path)
                if not stat.S_ISREG(st.st_mode) or st.st_size > MAX_SYNC_FILE_BYTES:
                    continue
                value = cached_read(path, name, st, old, cache, next_cache)
            except OSError:
                continue
            if not isinstance(value, str) or (value == old.get(name) and name not in pending):
                continue
            size = len(value.encode())
            if size <= MAX_SYNC_FILE_BYTES and total + size <= MAX_TOTAL_SYNC_BYTES:
                files[name] = value
                total += size
    save_stat_cache(next_cache)
    deleted = [
        name for name in sorted(old.keys() | pending)
        if (name in pending or isinstance(old.get(name), str)) and name not in seen_or_skipped
        and is_valid_sync_path(name) and not os.path.lexists(root / name)
    ]
    print(json.dumps(dict(revision=state["revision"], files=files, deleted_files=deleted)))


def snapshot(directory, old_files=None, cache=None):
    def fail(error):
        raise error

    files = {}
    next_cache = {} if cache is not None else None
    for folder, dirs, names in os.walk(directory, onerror=fail):
        dirs[:] = [d for d in dirs if d not in SKIP_DIRS]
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
            files[rel] = cached_read(path, rel, st, old_files, cache, next_cache)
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


def preserve(directory, path):
    conflicts = root.with_name(".nacho-conflicts")
    if conflicts.is_symlink():
        raise ValueError("Unsafe conflict directory")
    conflicts.mkdir(mode=0o700, exist_ok=True)
    backup = Path(tempfile.mkdtemp(prefix=f"{time.time_ns()}-", dir=conflicts))
    destination = backup / path.relative_to(directory.resolve())
    destination.parent.mkdir(parents=True, exist_ok=True)
    path.replace(destination)


def apply(directory, updates):
    for name, text in sorted(updates.items(), key=lambda item: item[1] is None):
        path = target(directory, name)
        if text is None:
            if path.is_file():
                path.unlink(missing_ok=True)
            continue
        for parent in path.relative_to(directory.resolve()).parents:
            entry = directory.resolve() / parent
            if entry.is_file():
                preserve(directory, entry)
                break
        path.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as output:
            staged = Path(output.name)
            output.write(text.encode())
        try:
            if path.is_dir():
                preserve(directory, path)
            elif path.is_file():
                staged.chmod(stat.S_IMODE(path.stat().st_mode) & 0o777)
            staged.replace(path)
        finally:
            staged.unlink(missing_ok=True)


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
    if (not request.get("rehydrate") and not request.get("chunks")
            and not request.get("deleted") and not request.get("baseline_only")):
        files = request["files"]
        synced = {k: v for k, v in files.items() if state["files"].get(k) == v}
        candidate = json.dumps({**request, "files": synced}, ensure_ascii=False, separators=(",", ":"))
        if synced and digest(candidate.encode()) == state["revision"]:
            return {k: v for k, v in files.items() if k not in synced}
    raise ValueError("Missing or stale workspace baseline")


def value_digest(value):
    if value is None:
        return None
    if isinstance(value, str):
        encoded = value.encode()
        return {"kind": "text", "sha256": digest(encoded), "size": len(encoded)}
    if isinstance(value, dict) and "binary" in value:
        return {"kind": "binary", "sha256": value["binary"]}
    if isinstance(value, dict) and "link" in value:
        return {"kind": "symlink", "sha256": digest(value["link"].encode())}
    return {"kind": "unknown", "sha256": digest(json.dumps(value, sort_keys=True).encode())}


def safe_git_text(directory, args):
    result = git_run(directory, args, check=False)
    if result.returncode != 0:
        return None
    return result.stdout.decode(errors="replace").strip() or None


def inspect(state):
    baseline_files = state["files"] if isinstance(state, dict) and isinstance(state.get("files"), dict) else {}
    vm_revision = state.get("revision") if isinstance(state, dict) else None
    root_present = root.is_dir()
    current_files = (
        snapshot(root, baseline_files if state else None, load_stat_cache() if state else None)
        if root_present
        else {}
    )
    include_contents = os.environ.get("NACHO_INSPECT_CONTENTS") == "1"
    max_file_bytes = 256 * 1024
    max_total_bytes = 2 * 1024 * 1024
    total_bytes = 0
    vm_changes = []
    vm_files = {}
    omitted_files = {}
    for name in sorted(baseline_files.keys() | current_files.keys()):
        before, after = baseline_files.get(name), current_files.get(name)
        if before == after:
            continue
        status_code = "D" if after is None else "A" if before is None else "M"
        binary = isinstance(before, dict) or isinstance(after, dict)
        entry = {
            "path": name,
            "status": status_code,
            "binary": binary,
            "baseline": value_digest(before),
            "disk": value_digest(after),
        }
        if not binary:
            change = diff(name, before, after)
            entry["additions"] = change["additions"]
            entry["deletions"] = change["deletions"]
            if include_contents:
                entry["unified"] = change["unified"]
                if after is not None:
                    encoded_len = len(after.encode())
                    if encoded_len <= max_file_bytes and total_bytes + encoded_len <= max_total_bytes:
                        vm_files[name] = after
                        total_bytes += encoded_len
                    else:
                        omitted_files[name] = "exceeds_export_limit"
        elif include_contents and after is not None:
            omitted_files[name] = "binary_or_symlink"
        vm_changes.append(entry)
    is_repo = root_present and (root / ".git").exists()
    branch = safe_git_text(root, ["branch", "--show-current"]) if is_repo else None
    head = safe_git_text(root, ["rev-parse", "HEAD"]) if is_repo else None
    print(json.dumps({
        "baseline_present": state is not None,
        "root_present": root_present,
        "vm_revision": vm_revision,
        "is_repo": is_repo,
        "branch": branch,
        "head": head,
        "baseline_entries": {name: value_digest(val) for name, val in baseline_files.items()},
        "disk_entries": {name: value_digest(val) for name, val in current_files.items()},
        "vm_changes": vm_changes,
        "vm_files": vm_files,
        "omitted_files": omitted_files,
    }))


def valid_backup_name(name):
    return (
        isinstance(name, str)
        and bool(name)
        and len(name) <= 128
        and all(ch.isalnum() or ch in ("-", "_") for ch in name)
    )


def recover_safe(recovery, state, updates):
    if not root.is_dir():
        raise ValueError("Missing workspace")
    files = dict(state["files"]) if isinstance(state, dict) and isinstance(state.get("files"), dict) else {}
    preserved = recovery.get("preserved_hashes") or {}
    for name, expected_hash in preserved.items():
        existing = files.get(name)
        if not isinstance(existing, str) or digest(existing.encode()) != expected_hash:
            raise ValueError(f"Recovery precondition changed: {name}")
    expected_bases = recovery.get("expected_base_hashes") or {}
    to_write = {}
    for name, new in updates.items():
        current = read(target(root, name))
        base = files.get(name)
        if new is None:
            if current is None:
                files.pop(name, None)
            elif current == base:
                to_write[name] = None
                files.pop(name, None)
            else:
                raise ValueError(f"Recovery precondition changed: {name}")
            continue
        if current == new:
            files[name] = new
            continue
        if current != base:
            raise ValueError(f"Recovery precondition changed: {name}")
        expected_base = expected_bases.get(name)
        actual_base = digest(base.encode()) if isinstance(base, str) else None
        if isinstance(base, dict) or actual_base != expected_base:
            raise ValueError(f"Recovery precondition changed: {name}")
        to_write[name] = new
        files[name] = new
    apply(root, to_write)
    return files


def recover_fresh_copy(recovery, state, repo, updates, temp):
    preserve_backup = bool(recovery.get("preserve_backup", True))
    if not preserve_backup and root.is_dir():
        base_files = state["files"] if isinstance(state, dict) and isinstance(state.get("files"), dict) else {}
        if snapshot(root, base_files if state else None) != base_files:
            raise ValueError("Workspace has uncommitted VM changes; enable preserve_backup or export changes first")
    directory = temp / "checkout"
    directory.mkdir()
    if repo:
        hydrate(directory, repo)
    apply(directory, updates)
    files = snapshot(directory)
    if preserve_backup and (root.exists() or baseline.exists()):
        backup_name = recovery.get("backup_name")
        if not valid_backup_name(backup_name):
            raise ValueError("Invalid recovery backup name")
        backup_dir = root.with_name(backup_name)
        backup_dir.mkdir(exist_ok=False)
        moved_root = False
        try:
            if root.exists():
                root.replace(backup_dir / "workspace")
                moved_root = True
            directory.replace(root)
        except Exception:
            if moved_root and not root.exists():
                (backup_dir / "workspace").replace(root)
            raise
        if baseline.exists():
            baseline.replace(backup_dir / "baseline.json")
    elif root.exists():
        old_tmp = temp / "old-workspace"
        root.replace(old_tmp)
        try:
            directory.replace(root)
        except Exception:
            old_tmp.replace(root)
            raise
    else:
        directory.replace(root)
    return files


def disk_value(name):
    path = target(root, name)
    try:
        if not path.is_file():
            return None
        if path.stat().st_size > MAX_SYNC_FILE_BYTES:
            return {"oversized": True}
        return read(path)
    except (FileNotFoundError, NotADirectoryError, IsADirectoryError):
        return None


def baseline_updates(request, adopted):
    updates = {}
    expected = {**request["baseline_hashes"], **dict.fromkeys(request["deleted"])}
    for name, hashed in expected.items():
        current = disk_value(name)
        if isinstance(current, dict):
            adopted.append(name)
            current = None
        elif (digest(current.encode()) if current is not None else None) != hashed:
            adopted.append(name)
        updates[name] = current
    return updates


def sync(request, state, temp, revision):
    repo = request["hydration"] or {}
    updates = {**repo.get("untracked_files", {}), **request.get("files", {})}
    updates.update(staged_chunks(request))
    updates.update(dict.fromkeys(request.get("deleted", [])))
    recovery = request.get("recovery")
    baseline_only = request.get("baseline_only")
    adopted = []
    pending = set()
    if recovery is not None:
        actual = state.get("revision") if isinstance(state, dict) else None
        if actual != recovery.get("expected_vm_revision"):
            raise ValueError("VM baseline changed during recovery")
        mode = recovery.get("mode")
        if mode == "safe_recover":
            files = recover_safe(recovery, state, updates)
        elif mode == "fresh_copy":
            files = recover_fresh_copy(recovery, state, repo, updates, temp)
        else:
            raise ValueError(f"Unsupported recovery mode: {mode}")
    elif request["initial"]:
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
        pending = set(state.get("pending", []))
        if baseline_only:
            updates = baseline_updates(request, adopted)
        else:
            writes = {}
            for name, new in updates.items():
                current = disk_value(name)
                if current != files.get(name) and current != new:
                    adopted.append(name)
                    updates[name] = current if isinstance(current, str) else None
                elif current != new:
                    writes[name] = new
            apply(root, writes)
        if not baseline_only and request.get("rehydrate") and repo and (root / ".git").exists():
            remote = clean_remote(os.environ.get("NACHO_GIT_REMOTE_URL")) or clean_remote(
                repo.get("remote_url")
            )
            origin = clean_remote(os.environ.get("NACHO_GIT_CANONICAL_URL")) or remote
            if origin:
                set_origin(root, origin)
            checkout_repo(root, repo)
        for name, value in updates.items():
            if value is None:
                files.pop(name, None)
            else:
                files[name] = value
    if not baseline_only:
        ensure_git_defaults(root)
    saved = temp / "baseline.json"
    pending.difference_update(updates)
    pending.update(adopted)
    saved.write_text(json.dumps({"revision": revision, "files": files, "pending": sorted(pending)}))
    saved.replace(baseline)
    if baseline_only:
        cache = load_stat_cache()
        for name in updates:
            cache.pop(name, None)
        save_stat_cache(cache)
    else:
        stat_cache.unlink(missing_ok=True)
    print(json.dumps({"adopted": adopted}))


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


def download_file(output, request):
    import http.client

    size = request["object"]["size_bytes"]
    url = urllib.parse.urlsplit(request["url"])
    if url.scheme != "https" or not url.hostname or "@" in url.netloc or url.query or url.fragment:
        raise ValueError("Invalid file endpoint")
    if not 0 <= size <= 512 * 1024 * 1024:
        raise ValueError("Invalid file size")
    conn = http.client.HTTPSConnection(url.hostname, url.port, timeout=60)
    try:
        conn.request("GET", url.path)
        response = conn.getresponse()
        if response.status != 200 or response.getheader("Content-Length") != str(size):
            raise ValueError("File unavailable")
        remaining = size
        while remaining:
            chunk = response.read(min(remaining, 128 * 1024))
            if not chunk:
                raise ValueError("Incomplete file")
            output.write(chunk)
            remaining -= len(chunk)
    finally:
        conn.close()


def import_file():
    import secrets

    request = json.loads(os.environ["NACHO_UPLOAD"])
    path = request["path"]
    parts = path.split("/")
    if len(path) > 1024 or "\\" in path or ":" in path or any(not p or p.startswith(".") for p in parts):
        raise ValueError("Invalid workspace path")
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_DIRECTORY
    parent = os.open(root, flags)
    try:
        for part in parts[:-1]:
            try:
                os.mkdir(part, 0o700, dir_fd=parent)
            except FileExistsError:
                pass
            child = os.open(part, flags, dir_fd=parent)
            os.close(parent)
            parent = child
        temp = ".import-" + secrets.token_hex(16)
        fd = os.open(temp, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_NOFOLLOW, 0o600, dir_fd=parent)
        try:
            with os.fdopen(fd, "wb") as output:
                download_file(output, request)
            os.link(temp, parts[-1], src_dir_fd=parent, dst_dir_fd=parent, follow_symlinks=False)
        finally:
            os.unlink(temp, dir_fd=parent)
    finally:
        os.close(parent)
    print(json.dumps(dict(size_bytes=request["object"]["size_bytes"])))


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
    if operation == "import_file":
        import_file()
        sys.exit(0)
    if operation in ("read_bytes", "upload_output"):
        read_bytes()
        sys.exit(0)
    saved = json.loads(baseline.read_bytes()) if baseline.exists() else None
    if operation == "changes":
        changes(saved)
    elif operation == "sync_changes":
        sync_changes(saved)
    elif operation == "inspect":
        inspect(saved)
    elif operation.startswith("reconcile"):
        # Removing the unique manifest under the apply lock fences a delayed submitter.
        if operation != "reconcile":
            discard_staged(operation.removeprefix("reconcile"))
        if not root.is_dir():
            saved = None
            baseline.unlink(missing_ok=True)
        elif not saved and any(root.iterdir()):
            saved = {"revision": digest(os.urandom(32)), "files": {}}
            with tempfile.TemporaryDirectory(dir=root.parent) as tmp:
                staged = Path(tmp) / "baseline.json"
                staged.write_text(json.dumps(saved))
                staged.replace(baseline)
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
