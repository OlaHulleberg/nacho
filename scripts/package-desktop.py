"""Stage installers and the signed updater payload for one native target."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess

env = os.environ
version, target = env["VERSION"], env["TARGET"]
platform, fmt = env["PLATFORM"], env["UPDATER_FORMAT"]
config = Path("Packager.toml")
dist, upload = Path("dist"), Path("upload")
dist.mkdir(exist_ok=True)
upload.mkdir(exist_ok=True)
if not env.get("CARGO_PACKAGER_SIGN_PRIVATE_KEY"):
    env.pop("CARGO_PACKAGER_SIGN_PRIVATE_KEY", None)
    env.pop("CARGO_PACKAGER_SIGN_PRIVATE_KEY_PASSWORD", None)

text = config.read_text()
for key, value in {"version": version, "binaries-dir": f"./crates/nacho-gpui/target/{target}/release"}.items():
    text, count = re.subn(rf'(?m)^{key}\s*=\s*"[^"]+"', f'{key} = "{value}"', text, count=1)
    if not count:
        raise SystemExit(f"Missing {key} in Packager.toml")
config.write_text(text)

if fmt == "appimage":
    apprun = "AppRun-" + target.split("-")[0]
    cached = Path.home() / ".cache/.cargo-packager/AppImage" / apprun
    cached.parent.mkdir(parents=True, exist_ok=True)
    url = f"https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/{apprun}"
    subprocess.run(["curl", "-fsSL", url, "-o", cached], check=True)
    cached.chmod(0o755)

subprocess.run(["cargo", "packager", "--config", config, "--formats", env["FORMATS"],
                "--target", target, "--out-dir", dist], check=True)
if fmt == "app":
    payload = dist / f"Nacho_{version}_{platform}.app.tar.gz"
    subprocess.run(["tar", "-czf", payload, "-C", dist, "Nacho.app"], check=True)
    if env.get("CARGO_PACKAGER_SIGN_PRIVATE_KEY"):
        subprocess.run(["cargo", "packager", "signer", "sign", payload], check=True)
else:
    payload, = dist.glob({"appimage": "*.AppImage", "nsis": "*-setup.exe"}[fmt])

signature = Path(f"{payload}.sig")
if not payload.stat().st_size or (env.get("CARGO_PACKAGER_SIGN_PRIVATE_KEY") and not signature.stat().st_size):
    raise SystemExit("Empty updater payload or signature")
for file in dist.iterdir():
    if file.is_file() and (file == payload or file.suffix in {".dmg", ".deb", ".msi", ".sig"}):
        shutil.copyfile(file, upload / file.name)
metadata = {"platform": platform, "format": fmt, "asset_name": payload.name,
            "signature": signature.read_text().rstrip("\n") if signature.exists() else ""}
(upload / f"platform-meta-{platform}.json").write_text(json.dumps(metadata))
