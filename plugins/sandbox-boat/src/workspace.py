import base64
import difflib
import fcntl
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

root = Path(sys.argv[1])
operation = sys.argv[2]
baseline = root.with_name(".nacho-baseline.json")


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
    try:
        return data.decode()
    except UnicodeDecodeError:
        return {"binary": digest(data)}


def snapshot(directory):
    def fail(error):
        raise error

    files = {}
    for folder, dirs, names in os.walk(directory, onerror=fail):
        dirs[:] = [d for d in dirs if d not in (".git", "target", "node_modules", "dist", "build")]
        for name in names + [d for d in dirs if (Path(folder) / d).is_symlink()]:
            path = Path(folder) / name
            if name != ".git" and (path.is_symlink() or path.is_file()):
                files[str(path.relative_to(directory))] = read(path)
    return files


def hydrate(directory, repo):
    def git(*args, data=None):
        subprocess.run(["git", *args], cwd=directory, check=True, input=data,
                       stdout=subprocess.DEVNULL)

    if repo.get("bundle_base64"):
        bundle = directory.with_name("repo.bundle")
        bundle.write_bytes(base64.b64decode(repo["bundle_base64"], validate=True))
        git("clone", str(bundle), ".")
    elif repo.get("remote_url"):
        git("clone", "--depth", "50", "--", repo["remote_url"], ".")
    if repo.get("commit"):
        git("checkout", "--detach", repo["commit"])
    if repo.get("patch"):
        git("apply", "--whitespace=nowarn", "-", data=repo["patch"].encode())


def apply(directory, updates):
    for name, text in updates.items():
        path = target(directory, name)
        if text is None:
            path.unlink(missing_ok=True)
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(text.encode())


def sync(request, state, temp):
    if state and state["revision"] == operation:
        return
    repo = request["hydration"] or {}
    updates = {**repo.get("untracked_files", {}), **request["files"]}
    updates.update(dict.fromkeys(request["deleted"]))
    if request["initial"] or request["recover"]:
        if request["recover"] and not root.is_dir():
            raise ValueError("Legacy workspace is missing")
        if state or (request["initial"] and root.exists() and any(root.iterdir())):
            raise ValueError("Workspace already exists without a matching baseline")
        directory = temp / "checkout"
        directory.mkdir()
        hydrate(directory, repo)
        apply(directory, updates)
        files = snapshot(directory)
        if request["initial"]:
            directory.replace(root)
    else:
        if not state or state["revision"] != request["previous"] or not root.is_dir():
            raise ValueError("Missing or stale workspace baseline")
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
    saved = temp / "baseline.json"
    saved.write_text(json.dumps({"revision": operation, "files": files}))
    saved.replace(baseline)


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
    old, new = state["files"], snapshot(root)
    files, deleted, diffs, statuses, bases = {}, [], {}, [], {}
    for name in sorted(old.keys() | new.keys()):
        before, after = old.get(name), new.get(name)
        if before == after:
            continue
        if isinstance(before, dict) or isinstance(after, dict):
            raise ValueError(f"Uncollected binary or symbolic link change: {name}")
        bases[name] = None if before is None else dict(sha256=digest(before.encode()), size=len(before.encode()))
        if after is None:
            deleted.append(name)
        else:
            files[name] = after
        change = diffs[name] = diff(name, before, after)
        statuses.append(dict(path=name, status="D" if after is None else "A" if before is None else "M",
                             additions=change["additions"], deletions=change["deletions"]))
    repo = (root / ".git").exists()
    branch = (
        subprocess.check_output(["git", "branch", "--show-current"], cwd=root).decode().strip()
        or None
    ) if repo else None
    status = dict(is_repo=repo, branch=branch, files=statuses,
                  total_additions=sum(d["additions"] for d in statuses),
                  total_deletions=sum(d["deletions"] for d in statuses))
    print(json.dumps(dict(source="boat_vm", bases=bases, files=files, deleted_files=deleted, status=status, diffs=diffs)))


root.parent.mkdir(parents=True, exist_ok=True)
with root.with_name(".nacho-lock").open("a") as lock:
    fcntl.flock(lock, fcntl.LOCK_EX)
    saved = json.loads(baseline.read_bytes()) if baseline.exists() else None
    if operation == "changes":
        changes(saved)
    else:
        staged = Path(f"/tmp/nacho-{operation}.json")
        data = staged.read_bytes()
        staged.unlink()
        if digest(data) != operation:
            raise ValueError("Incomplete workspace upload")
        with tempfile.TemporaryDirectory(dir=root.parent) as tmp:
            sync(json.loads(data), saved, Path(tmp))
