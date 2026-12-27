# Releasing Nacho Desktop

Nacho desktop releases are built, packaged, signed, and hosted automatically on GitHub Releases via `.github/workflows/desktop-release.yml`.

## Release Streams in This Repository

To keep independent artifacts from colliding inside one repository, Nacho uses prefixed release tags:

| Stream | Tag Pattern | Rolling Pointer | Purpose |
| :--- | :--- | :--- | :--- |
| Desktop App | `desktop-vX.Y.Z` | `desktop-latest` (`latest.json`) | `.AppImage`, `.deb`, `.flatpak`, `.dmg`, `.app.tar.gz`, NSIS `-setup.exe` |
| Desktop Beta | `desktop-vX.Y.Z-beta.N` | `desktop-beta` (`latest.json`) | Prerelease testing channel |
| ACP Proxy | `acp-proxy-<sha>-<run>-<attempt>` | `acp-proxy-latest` | Static Linux musl binaries for remote hosts |
| WASM Plugins | `plugins-vX.Y.Z` | `plugins-latest` | Signed WASM plugin repository artifacts |

Clients fetch the static updater manifest directly from GitHub's release CDN (no API rate limits):

```text
https://github.com/OlaHulleberg/nacho/releases/download/desktop-latest/latest.json
```

## One-Time Setup: Signing Keys

In-app updates are cryptographically verified using `cargo-packager-updater` (Minisign Ed25519).

1. Generate a signing keypair once on your local machine:
   ```bash
   cargo install cargo-packager --locked
   cargo packager signer generate --path ~/.nacho/updater.key
   ```
2. Add the generated keys as secrets in the **`production`** GitHub environment (**Settings → Environments → production**), ensuring `desktop-v*` tags are allowed in its deployment branch/tag policy:
   - `NACHO_UPDATER_SIGNING_KEY`: contents of `~/.nacho/updater.key`
   - `NACHO_UPDATER_SIGNING_PASSWORD`: the password you chose
   - `NACHO_UPDATER_PUBKEY`: contents of `~/.nacho/updater.key.pub`

Keep `~/.nacho/updater.key` backed up privately (e.g. password manager). Never commit the private key.

## Cutting a Release

Push a `desktop-v*` tag (or trigger **Desktop Release** manually from the GitHub Actions tab):

```bash
git tag desktop-v0.1.0
git push origin desktop-v0.1.0
```

GitHub Actions will:
1. Build precompiled binaries for Linux (`x86_64`, `aarch64`), macOS (`aarch64`), Windows (`x86_64`), and a Linux Flatpak bundle (`x86_64`).
2. Package native installers (`.AppImage`, `.deb`, `.dmg`, `.app.tar.gz`, `-setup.exe`) and sign updater payloads.
3. Publish all artifacts to `desktop-v0.1.0`.
4. Update `desktop-latest/latest.json` (or `desktop-beta/latest.json` for prerelease tags) so installed Nacho clients pick up the update automatically.

## Package Managers & Flatpak

- **Flatpak:** Nacho detects `/.flatpak-info` (and `NACHO_DISABLE_SELF_UPDATE=1`) at runtime, disables in-app self-updates, and defers updates cleanly to Flatpak / Flathub.
- **Distro packages (`.deb`, AUR, Nix, Homebrew):** Running outside an AppImage or `.app` bundle automatically disables self-replace and displays a package-manager hint in **Settings → Updates**.
