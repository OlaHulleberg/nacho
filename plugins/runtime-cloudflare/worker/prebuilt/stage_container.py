"""Restore the checksum-verified CI release into an empty deployment directory."""

import json
import subprocess
import sys
from pathlib import Path

from package_worker import IMAGE, restore
from verify import PINS, check_output, require


def stage(dist, dest):
    index = json.loads((dist / "cf-build-output.json").read_bytes())
    require(index["tools"] == PINS, "Unexpected release toolchain")
    version = subprocess.check_output(["cf", "--version"], cwd=dest, text=True)
    require(version.strip() == PINS["cf"], "Unexpected cf version")
    record = index["variants"]["container"]
    restore(dist / record["asset"], record["files"], dest)
    _, tag = check_output(dest, "container")
    image = record["image"]
    require(image["asset"] == IMAGE and tag == image["localReference"], "Unexpected image reference")
    subprocess.run(["docker", "image", "load", "-i", dist / IMAGE], check=True)
    actual = subprocess.check_output([
        "docker", "image", "inspect", "--format", "{{.Os}}/{{.Architecture}} {{.Id}}", tag
    ], text=True).strip()
    require(actual == "linux/amd64 " + image["id"], "Unexpected sandbox image")


if __name__ == "__main__":
    stage(Path(sys.argv[1]), Path(sys.argv[2]))
