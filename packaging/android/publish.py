import hashlib
import json
import os
import re
from itertools import count
from pathlib import Path
from urllib.request import Request, urlopen

env = os.environ
tag = "android-latest"
repo = env["GITHUB_REPOSITORY"]
api = f"https://api.github.com/repos/{repo}/releases"
code = int(env["VERSION_CODE"])
apk = "Nacho-arm64.apk"
signed = Path(apk).read_bytes()
digest = hashlib.sha256(signed).hexdigest()
if not 1 <= code <= 2100000000 or digest != env["SIGNED_SHA256"]:
    raise SystemExit("Invalid versionCode or signed APK digest")
files = {apk: signed, apk + ".sha256": f"{digest}  {apk}\n".encode()}

files["latest.json"] = json.dumps({
    "package": "app.getnacho.android",
    "version_code": code,
    "version_name": env["VERSION_NAME"],
    "sha256": digest,
    "size": len(signed),
    "git_sha": env["GITHUB_SHA"],
    "apk_url": f"https://github.com/{repo}/releases/download/{tag}/{apk}",
    "min_worker_api": 6,
}).encode()

def request(method, url, data=None, content_type="application/json"):
    if isinstance(data, dict):
        data = json.dumps(data).encode()
    req = Request(url, data=data, method=method, headers={
        "Content-Type": content_type, "Accept": "application/vnd.github+json",
        "X-GitHub-Api-Version": "2026-03-10",
    })
    req.add_unredirected_header("Authorization", "Bearer " + env["GH_TOKEN"])
    with urlopen(req, timeout=120) as response:
        if response.status != 204:
            return json.load(response)

# Include a draft left by an interrupted first publication.
policy = {"tag_name": tag, "make_latest": "false", "prerelease": False}
for page in count(1):
    batch = request("GET", f"{api}?per_page=100&page={page}")
    release = next((r for r in batch if r["tag_name"] == tag), None)
    if release:
        break
    if len(batch) < 100:
        release = request("POST", api, {
            **policy, "target_commitish": env["GITHUB_SHA"],
            "draft": True, "name": "Nacho Android", "body": "versionCode: 0",
        })
        break

previous = re.search(r"^versionCode: ([0-9]+)\s*$", release["body"] or "", re.M)
if release["tag_name"] != tag or release.get("immutable") or not previous:
    raise SystemExit("Unexpected Android channel; check release settings and versionCode")
if int(previous[1]) >= code:
    raise SystemExit("Refusing a stale versionCode; start a new dispatch")
url = f"{api}/{release['id']}"
upload = f"https://uploads.github.com/repos/{repo}/releases/{release['id']}/assets"
assets = {a["name"]: a for a in release["assets"]}

def remove(name):
    if name in assets:
        request("DELETE", f"{api}/assets/{assets[name]['id']}")

def rename(asset, name):
    request("PATCH", f"{api}/assets/{asset['id']}", {"name": name})

def verify(asset, data):
    expected = "sha256:" + hashlib.sha256(data).hexdigest()
    if asset["state"] != "uploaded" or asset["digest"] != expected:
        raise SystemExit("Release asset failed server-side digest verification")

# Stage all assets first. Promote the manifest last.
staged = {}
for name, data in files.items():
    remove(name + ".next")
    mime = "application/vnd.android.package-archive" if name == apk else "text/plain"
    if name == "latest.json":
        mime = "application/json"
    staged[name] = request("POST", f"{upload}?name={name}.next", data, mime)
    verify(staged[name], data)

# Reserve the code before the non-atomic rename so a retry cannot downgrade.
if release["draft"]:
    policy["target_commitish"] = env["GITHUB_SHA"]
marker = f"versionCode: {code}"
reserved = request("PATCH", url, {**policy, "body": f"Updating Android downloads.\n\n{marker}"})
if reserved["tag_name"] != tag:
    raise SystemExit(f"Unexpected tag_name after reserving versionCode: {reserved['tag_name']!r}")
backups = {}
promoted = {}
try:
    for name, asset in staged.items():
        remove(name + ".previous")
        if name in assets:
            rename(assets[name], name + ".previous")
            backups[name] = assets[name]
        rename(asset, name)
        promoted[name] = asset
except Exception:
    for name, asset in promoted.items():
        rename(asset, name + ".next")
    for name, asset in backups.items():
        rename(asset, name)
    raise

for asset in backups.values():
    request("DELETE", f"{api}/assets/{asset['id']}")
title = f"Nacho Android {env['VERSION_NAME']} (arm64)"
body = f"{marker}\n\nSource: {env['GITHUB_SHA']}\n\nAPK SHA-256: {digest}"
result = request("PATCH", url, {**policy, "draft": False, "name": title, "body": body})
if result["tag_name"] != tag or result["draft"] or result["prerelease"]:
    raise SystemExit(
        f"Unexpected Android release state: tag_name={result['tag_name']!r}, "
        f"draft={result['draft']}, prerelease={result['prerelease']}"
    )
live = {a["name"]: a for a in result["assets"]}
for name, data in files.items():
    verify(live[name], data)
print(result["html_url"])
