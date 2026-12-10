# nacho-acp-proxy

Data-driven HTTP/SSE daemon that runs local or containerized CLI/ACP harnesses with built-in tools disabled and all tool execution routed back to Nacho's session MCP endpoint (`POST /sessions/{id}/mcp`).

## Features

- **100% data-driven:** Harness launch specs, tool lockdown, MCP delivery, image delivery, and session cleanup are declared by each `plugins/acp-harness-*` plugin — adding a new CLI harness never requires recompiling this daemon.
- **SSE keepalives:** Emits `: keepalive` comments every 15s so Cloudflare Tunnel and Workers connections stay open through long thinking and Tier-2 sandbox builds.
- **Warm idle ACP sessions:** Keeps active `AcpStdio` processes warm between turns up to `--idle-timeout` (default 300s / 5 min) for fast follow-ups, while still rotating and revoking per-turn scoped MCP Bearer tokens via `session/close` + `session/load`.
- **Durable resume:** Returns `external_session_id` to Nacho's Durable Object and accepts it back on subsequent turns so sessions resume cleanly across proxy restarts and VM sleep/wake.
- **Native image attachments:** Supports ACP `image` content blocks (`vibe-acp`), temp image flags (`codex -i`), and `stream-json` base64 stdin payloads (`claude`).
- **Clean session & temp lifecycle:** Sweeps its own temporary MCP/image files automatically, supports `POST /v1/sessions/{id}/delete` via official ACP `session/delete` or declarative CLI delete args (e.g. `codex delete <id>`), and leaves CLI-internal transcript retention to each CLI's own settings (e.g. set `"cleanupPeriodDays": 7` in `~/.claude/settings.json` for headless boxes).

## Quick Start: Proxmox LXC + Cloudflare Tunnel (No Tailscale Needed)

1. Create a lightweight Debian/Ubuntu LXC on Proxmox (1–2 vCPU, 2 GiB RAM comfortably handles 6–10 concurrent threads since builds run in Nacho's Boat.dev / Cloudflare sandboxes).
2. Install your CLI harnesses (`vibe-acp`, `claude`, `codex`, etc.) and log in once interactively so OAuth tokens persist on the LXC disk.
3. Copy `nacho-acp-proxy` to `/usr/local/bin/nacho-acp-proxy` and start it bound to localhost:
   ```bash
   export NACHO_ACP_TOKEN="$(openssl rand -hex 32)"
   nacho-acp-proxy --bind 127.0.0.1 --port 7430 --idle-timeout 300
   ```
4. Expose `http://127.0.0.1:7430` via a **Cloudflare Tunnel (`cloudflared`)** hostname protected by a **Cloudflare Access Service Token** (`CF-Access-Client-Id` + `CF-Access-Client-Secret`).
5. In Nacho **Settings -> ACP Agents**:
   - Select **Static / Tunnel Endpoint**
   - Enter Proxy URL, Bearer Token (`NACHO_ACP_TOKEN`), and Access Client ID + Access Secret
   - Click **Check health** — then pick any enabled harness under **ACP Remote Agents**.

## Podman / Docker

```bash
podman run -d --name nacho-acp-proxy \
  -p 127.0.0.1:7430:7430 \
  -e NACHO_ACP_TOKEN="your-secret" \
  -v ~/.claude:/root/.claude \
  -v ~/.codex:/root/.codex \
  -v ~/.vibe:/root/.vibe \
  nacho-acp-proxy
```

## On-Demand Boat.dev VM

Select **Boat.dev On-Demand VM** in **Settings -> ACP Agents** — `plugins/acp-host-boat` reuses your Boat API key, wakes/resumes a shared persistent `small` VM running `nacho-acp-proxy` with private HTTPS port hosting, and auto-stops it when all sessions go idle.
