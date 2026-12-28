#!/usr/bin/env python3
"""Nacho Cloud Git helper. Answers credential requests and mediates Git writes."""

import base64
import json
import os
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request

VERSION = "9"
ZERO_OID = "0" * 40
MAX_PROOF_COMMITS = 128
MAX_PROOF_BYTES = 512 * 1024


def capability():
    value = os.environ.get("NACHO_GIT_CAPABILITY", "")
    if not value.startswith("ngit1_") or len(value) != 6 + 64:
        raise SystemExit("missing Cloud Git capability")
    return value


def sanitize(text):
    token = os.environ.get("NACHO_GIT_CAPABILITY", "")
    value = str(text)
    if token:
        value = value.replace(token, "[redacted]")
    return value


def remote_url():
    value = os.environ.get("NACHO_GIT_REMOTE_URL", "").strip()
    if not value or "/git/v1/" not in value:
        raise SystemExit("missing Cloud Git remote")
    parsed = urllib.parse.urlsplit(value)
    if parsed.scheme not in ("https", "http") or not parsed.netloc:
        raise SystemExit("invalid Cloud Git remote")
    if parsed.password or parsed.username or parsed.query or parsed.fragment:
        raise SystemExit("invalid Cloud Git remote")
    return value.rstrip("/")


def proxy_base():
    base = os.environ.get("NACHO_GIT_PROXY_BASE", "").strip().rstrip("/")
    if not base:
        remote = remote_url()
        parsed = urllib.parse.urlsplit(remote)
        parts = parsed.path.rstrip("/").split("/")
        if len(parts) >= 5:
            base = urllib.parse.urlunsplit(
                (parsed.scheme, parsed.netloc, "/".join(parts[:-2]), "", "")
            )
    if not base:
        raise SystemExit("missing Cloud Git proxy base")
    parsed = urllib.parse.urlsplit(base)
    if (
        parsed.scheme not in ("https", "http")
        or not parsed.netloc
        or parsed.password
        or parsed.username
        or parsed.query
        or parsed.fragment
    ):
        raise SystemExit("invalid Cloud Git proxy base")
    return base


def credential(operation=""):
    lines = sys.stdin.read().strip().splitlines()
    if not lines:
        return 0
    fields = dict(line.split("=", 1) for line in lines if "=" in line)
    action = operation.strip() or fields.get("action", "")
    if not action:
        first = lines[0].split()[0] if lines[0].split() else ""
        action = first if first in ("get", "store", "erase") else ""
    if action in ("store", "erase"):
        return 0
    if action != "get":
        return 0
    base = proxy_base()
    parsed = urllib.parse.urlsplit(base)
    protocol = fields.get("protocol", "")
    host = fields.get("host", "")
    path = fields.get("path", "").lstrip("/").rstrip("/")
    base_path = parsed.path.lstrip("/").rstrip("/")
    if protocol != parsed.scheme or host != parsed.netloc:
        return 0
    if path != base_path and not path.startswith(base_path + "/"):
        return 0
    if ".." in path.split("/"):
        return 0
    sys.stdout.write("username=nacho\npassword=" + capability() + "\n")
    sys.stdout.flush()
    return 0


def run_git(args, input_data=None, extra_env=None, check=True):
    env = dict(os.environ)
    if extra_env:
        env.update(extra_env)
    completed = subprocess.run(
        ["git", "--no-replace-objects", *args],
        input=input_data,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=env,
        check=False,
    )
    if check and completed.returncode != 0:
        message = completed.stderr.decode(errors="replace").strip()
        raise SystemExit(sanitize(message or "git command failed"))
    return completed


def inspect_repo():
    def capture(args):
        done = run_git(args, check=False)
        if done.returncode != 0:
            return None
        return done.stdout.decode(errors="replace").strip()

    root = capture(["rev-parse", "--show-toplevel"])
    head = capture(["rev-parse", "HEAD"])
    branch = capture(["rev-parse", "--abbrev-ref", "HEAD"])
    if branch == "HEAD":
        branch = None
    status = capture(["status", "--porcelain"]) or ""
    remote = capture(["config", "--get", "remote.origin.url"])
    return {
        "version": VERSION,
        "root": root,
        "branch": branch,
        "ref_name": ("refs/heads/" + branch) if branch else None,
        "head_sha": head,
        "dirty": bool(status.strip()),
        "remote_url": remote,
    }


class MissingAncestry(SystemExit):
    pass


def prove(old, new):
    try:
        return prove_once(old, new)
    except MissingAncestry:
        if run_git(["rev-parse", "--is-shallow-repository"]).stdout.strip() != b"true":
            raise
        run_git(["fetch", "--unshallow", "--no-tags"])
        return prove_once(old, new)


def prove_once(old, new):
    if len(new) != 40 or any(ch not in "0123456789abcdef" for ch in new) or new == ZERO_OID:
        raise SystemExit("invalid new commit")
    old = (old or ZERO_OID).strip()
    if len(old) != 40 or any(ch not in "0123456789abcdef" for ch in old):
        raise SystemExit("invalid old commit")
    if old == new:
        raise SystemExit("old and new commits are identical")
    if old == ZERO_OID:
        oids = [new]
        shallow = False
    else:
        run_git(["cat-file", "-e", new + "^{commit}"])
        if run_git(["cat-file", "-e", old], check=False).returncode:
            raise MissingAncestry("missing remote commit")
        raw = run_git(["rev-list", "--ancestry-path", "--parents", old + ".." + new]).stdout
        lines = [line.split() for line in raw.decode().splitlines() if line.strip()]
        if not lines or len(lines) > MAX_PROOF_COMMITS:
            raise SystemExit("ancestry proof is too large or incomplete; deepen the clone")
        by_oid = {line[0]: line[1:] for line in lines}
        chain = [new]
        current = new
        seen = {new}
        while current != old:
            if current not in by_oid:
                raise SystemExit("ancestry proof does not reach the remote commit; deepen the clone")
            parents = by_oid[current]
            if old in parents:
                next_oid = old
            else:
                next_oid = next((parent for parent in parents if parent in by_oid), "")
            if not next_oid or next_oid in seen:
                raise SystemExit("ancestry proof is not linear; deepen the clone or push a smaller update")
            seen.add(next_oid)
            chain.append(next_oid)
            current = next_oid
        if len(chain) > MAX_PROOF_COMMITS:
            raise SystemExit("ancestry proof is too large or incomplete; deepen the clone")
        oids = chain
        shallow = (
            run_git(["rev-parse", "--is-shallow-repository"]).stdout.decode().strip() == "true"
        )
    commits = []
    total = 0
    for oid in oids:
        raw = run_git(["cat-file", "commit", oid]).stdout
        total += len(raw)
        if total > MAX_PROOF_BYTES:
            raise SystemExit("ancestry proof exceeds the decoded limit")
        commits.append({"oid": oid, "raw_commit_base64": base64.b64encode(raw).decode()})
    return {"new_oid": new, "old_oid": old, "commits": commits, "shallow": shallow}


def decode_payload(raw):
    if not raw:
        raise SystemExit("missing payload")
    if raw.lstrip().startswith("{"):
        return json.loads(raw)
    return json.loads(base64.b64decode(raw.encode(), validate=True).decode())


def parse_destination(raw, base):
    value = (raw or "").strip().rstrip("/")
    if not value or any(ch.isspace() or ord(ch) < 32 for ch in value):
        return None
    parsed = urllib.parse.urlsplit(value)
    if parsed.scheme in ("http", "https") and parsed.netloc:
        base_parsed = urllib.parse.urlsplit(base)
        base_path = base_parsed.path.rstrip("/")
        if parsed.scheme == base_parsed.scheme and parsed.netloc == base_parsed.netloc:
            if not base_path or not parsed.path.startswith(base_path + "/"):
                return None
            rest = parsed.path[len(base_path) + 1:]
        elif parsed.hostname and parsed.hostname.lower() in ("github.com", "www.github.com", "gist.github.com"):
            rest = parsed.path.lstrip("/")
        else:
            return None
    elif value.startswith("git@github.com:"):
        rest = value[len("git@github.com:"):]
    elif value.startswith("ssh://git@github.com/"):
        rest = value[len("ssh://git@github.com/"):]
    else:
        return None
    rest = rest.strip("/")
    if rest.endswith(".git"):
        rest = rest[:-4]
    parts = [part for part in rest.split("/") if part]
    if len(parts) != 2:
        return None
    owner, repo = parts
    if owner in (".", "..") or repo in (".", "..") or not owner or not repo:
        return None
    return owner, repo


def destination(args, base):
    urls = []
    if len(args) >= 2 and args[1].strip():
        urls.append(args[1].strip())
    if args and args[0]:
        completed = run_git(
            ["remote", "get-url", "--push", "--all", args[0]],
            check=False,
        )
        if completed.returncode == 0:
            urls.extend(
                line.strip()
                for line in completed.stdout.decode(errors="replace").splitlines()
                if line.strip()
            )
    for url in urls:
        found = parse_destination(url, base)
        if found:
            return found
    return None


def configure_upstream(remote_name, local_ref, remote_ref):
    if not remote_name or not local_ref.startswith("refs/heads/"):
        return
    branch = local_ref[len("refs/heads/"):]
    if not branch or len(branch) > 255 or any(ch.isspace() or ord(ch) < 32 for ch in branch):
        return
    existing = run_git(["config", "--get", f"branch.{branch}.remote"], check=False)
    if existing.returncode == 0 and existing.stdout.strip():
        return
    remotes = run_git(["remote"], check=False)
    names = {line.strip() for line in remotes.stdout.decode(errors="replace").splitlines()}
    if remote_name not in names:
        return
    run_git(["config", f"branch.{branch}.remote", remote_name], check=False)
    run_git(["config", f"branch.{branch}.merge", remote_ref], check=False)


def validate_ref_name(ref_name):
    if ref_name.startswith("refs/heads/"):
        kind = "heads"
        name = ref_name[len("refs/heads/"):]
    elif ref_name.startswith("refs/tags/"):
        kind = "tags"
        name = ref_name[len("refs/tags/"):]
    else:
        raise SystemExit("Cloud Git only supports branches and tags")
    if (
        not name
        or len(name) > 255
        or name.startswith("/")
        or name.endswith("/")
        or name.endswith(".")
        or ".." in name
        or "@{" in name
        or name == "@"
        or any(ch.isspace() or ord(ch) < 32 or ch in "~^:?*[\\" for ch in name)
        or any(part in ("", ".", "..") or part.endswith(".lock") for part in name.split("/"))
    ):
        raise SystemExit("invalid push ref")
    return kind, name


def post_intent(base, encoded, owner, repo, payload):
    intent_url = (
        f"{base}/{urllib.parse.quote(owner, safe='')}/{urllib.parse.quote(repo, safe='')}.git/nacho-intent"
    )
    request = urllib.request.Request(
        intent_url,
        data=json.dumps(payload).encode(),
        method="POST",
        headers={
            "Authorization": "Basic " + encoded,
            "Content-Type": "application/json",
            "Accept": "application/json",
            "User-Agent": "nacho-cloud-git/1",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            status = response.status
            body = response.read().decode()
    except urllib.error.HTTPError as error:
        try:
            body = error.read().decode()
        except Exception:
            body = ""
        try:
            value = json.loads(body or "{}")
        except Exception:
            value = {}
        message = value.get("message") or value.get("error") or ("push intent failed (" + str(error.code) + ")")
        raise SystemExit(sanitize(message))
    except Exception as error:
        raise SystemExit(sanitize("push intent failed: " + str(error)))
    try:
        value = json.loads(body or "{}")
    except Exception:
        value = {}
    if status == 202 or value.get("status") == "pending":
        message = value.get("message") or "Cloud GitHub push approval is required. Approve it in Nacho to run the push."
        raise SystemExit(sanitize(message))
    if status != 200 or not value.get("ok"):
        message = value.get("message") or "Cloud Git push was not authorized"
        raise SystemExit(sanitize(message))


def valid_oid(value):
    return len(value) == 40 and all(ch in "0123456789abcdef" for ch in value)


def pre_push(args):
    if os.environ.get("NACHO_GIT_SKIP_INTENT") == "1":
        return 0
    base = proxy_base()
    target = destination(args, base)
    if not target:
        return 0
    owner, repo = target
    lines = [line.split() for line in sys.stdin.read().splitlines() if line.strip()]
    if not lines or len(lines) > 64 or any(len(line) != 4 for line in lines):
        raise SystemExit("invalid Cloud Git push updates")
    encoded = base64.b64encode(("nacho:" + capability()).encode()).decode()
    for local_ref, local_oid, remote_ref, remote_oid in lines:
        kind, name = validate_ref_name(remote_ref.strip())
        new_oid = local_oid.strip().lower()
        old_oid = remote_oid.strip().lower()
        if not valid_oid(new_oid) or not valid_oid(old_oid):
            raise SystemExit("invalid push object id")
        if old_oid == new_oid or (old_oid == ZERO_OID and new_oid == ZERO_OID):
            raise SystemExit("invalid push update")
        if new_oid == ZERO_OID:
            proof = {"commits": [], "shallow": False}
        elif kind == "tags":
            proof = {"commits": [], "shallow": False}
        else:
            proof = prove(old_oid, new_oid)
        payload = {
            "branch": name if kind == "heads" else "",
            "ref_name": remote_ref.strip(),
            "old_oid": old_oid,
            "new_oid": new_oid,
            "commits": proof["commits"],
            "shallow": proof["shallow"],
        }
        post_intent(base, encoded, owner, repo, payload)
        if kind == "heads" and new_oid != ZERO_OID:
            configure_upstream(args[0] if args else "", local_ref, remote_ref)
    return 0


def valid_repo_part(value):
    return (
        bool(value)
        and len(value) <= 100
        and value not in (".", "..")
        and all(ch.isalnum() or ch in "-_." for ch in value)
        and not value.endswith(".git")
    )


def destination_remote(payload):
    owner = str(payload.get("owner", "")).strip()
    repo = str(payload.get("repo", "")).strip()
    if not owner and not repo:
        return remote_url()
    if not valid_repo_part(owner) or not valid_repo_part(repo):
        raise SystemExit("invalid push repository")
    base = proxy_base()
    return (
        f"{base}/{urllib.parse.quote(owner, safe='')}/"
        f"{urllib.parse.quote(repo, safe='')}.git"
    )


def push_payload(payload):
    branch = str(payload.get("branch", ""))
    ref_name = str(payload.get("ref_name", "")).strip() or ("refs/heads/" + branch)
    kind, name = validate_ref_name(ref_name)
    if not branch and kind == "heads":
        branch = name
    source = str(payload.get("source_sha", "")).lower()
    expected = payload.get("expected_remote_sha")
    expected = "" if not expected or expected == ZERO_OID else str(expected).lower()
    if not valid_oid(source):
        raise SystemExit("invalid source commit")
    if expected and not valid_oid(expected):
        raise SystemExit("invalid expected remote commit")
    remote = destination_remote(payload)
    ref = ref_name
    refspec = (":" if source == ZERO_OID else source + ":") + ref
    lease = "--force-with-lease=" + ref + ":" + expected
    done = run_git(
        ["push", "--porcelain", lease, remote, refspec],
        extra_env={"NACHO_GIT_SKIP_INTENT": "1"},
        check=False,
    )
    stdout = sanitize(done.stdout.decode(errors="replace"))
    stderr = sanitize(done.stderr.decode(errors="replace"))
    if stdout:
        sys.stdout.write(stdout)
    if stderr:
        sys.stderr.write(stderr)
    return done.returncode


COMMIT_VALUE_OPTIONS = {
    "-m",
    "-F",
    "-t",
    "-c",
    "-C",
    "--message",
    "--file",
    "--template",
    "--reedit-message",
    "--reuse-message",
    "--fixup",
    "--squash",
    "--author",
    "--date",
    "--cleanup",
    "--trailer",
    "--pathspec-from-file",
}


def commit_help_requested(args, start):
    skip_next = False
    for arg in args[start:]:
        if skip_next:
            skip_next = False
            continue
        if arg == "--":
            return False
        if arg in ("-h", "--help"):
            return True
        if arg.startswith("--"):
            name, has_value, _ = arg.partition("=")
            if not has_value and name in COMMIT_VALUE_OPTIONS:
                skip_next = True
            continue
        if arg.startswith("-") and arg != "-":
            for position, flag in enumerate(arg[1:], 1):
                if flag == "h":
                    return True
                if f"-{flag}" in COMMIT_VALUE_OPTIONS:
                    if position == len(arg) - 1:
                        skip_next = True
                    break
    return False


def commit_command(args):
    trailer = os.environ.get("NACHO_GIT_COAUTHOR_TRAILER", "").strip()
    if trailer and os.environ.get("NACHO_GIT_SKIP_INTENT") != "1":
        skip = False
        command_index = None
        for index, arg in enumerate(args):
            if skip:
                skip = False
                continue
            if arg in (
                "-C",
                "-c",
                "--git-dir",
                "--work-tree",
                "--namespace",
                "--super-prefix",
                "--config-env",
            ):
                skip = True
                continue
            if arg.startswith("-"):
                continue
            command_index = index
            break
        if (
            command_index is not None
            and args[command_index] == "commit"
            and not commit_help_requested(args, command_index + 1)
        ):
            args = [
                *args[: command_index + 1],
                "--trailer",
                trailer,
                *args[command_index + 1 :],
            ]
    os.execv("/usr/bin/git", ["git", *args])


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else ""
    if mode == "credential":
        return credential(sys.argv[2] if len(sys.argv) > 2 else "")
    if mode == "pre-push":
        return pre_push(sys.argv[2:])
    if mode == "commit":
        return commit_command(sys.argv[2:])
    if mode == "inspect":
        print(json.dumps(inspect_repo()))
        return 0
    if mode == "prove":
        data = decode_payload(sys.argv[2] if len(sys.argv) > 2 else "")
        print(json.dumps(prove(data.get("old_oid", ""), data.get("new_oid", ""))))
        return 0
    if mode == "push":
        data = decode_payload(sys.argv[2] if len(sys.argv) > 2 else sys.stdin.read())
        return push_payload(data)
    raise SystemExit("unknown mode: " + mode)


if __name__ == "__main__":
    sys.exit(main())
