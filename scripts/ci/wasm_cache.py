"""Restore source mtimes for Cargo on fresh Actions checkouts with a warm WASM cache."""

import hashlib
import json
import os
from pathlib import Path
import subprocess

CACHE = Path("target/wasm-test-builds/shared/source-times.json")


def restore():
    previous = json.loads(CACHE.read_text()) if CACHE.is_file() else {}
    current = {}
    files = subprocess.check_output(["git", "ls-files", "-z", "--", "crates", "plugins"])
    for name in os.fsdecode(files).split("\0"):
        path = Path(name)
        if path.suffix not in {".rs", ".wit", ".toml"} or path.is_symlink():
            continue
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        stamp = int(path.stat().st_mtime)
        if name in previous and previous[name][0] == digest:
            stamp = previous[name][1]
            os.utime(path, (stamp, stamp))
        current[name] = [digest, stamp]
    CACHE.parent.mkdir(parents=True, exist_ok=True)
    CACHE.write_text(json.dumps(current))


if __name__ == "__main__":
    restore()
