# nacho-acp-proxy

HTTP/SSE daemon that runs local or containerized harnesses. Each launch profile controls built-in tools, permission modes and routing to Nacho's session MCP endpoint (`POST /sessions/{id}/mcp`).

## Google Antigravity (`agy`)

Use a **private, single-user** ACP host and update the proxy to API 19 or later. Update the ACP Remote plugin alongside the harness. The agent-only registration method, agent-session route and code-login route deliberately have no fallback on older installations. The host needs to support the CLI's terminal sandbox.

1. Install the [official CLI](https://antigravity.google/docs/cli/acp/) on that host and check `agy acp --help` (tested with 1.6.4). Sign in there with `agy acp --login` and check `agy login --status`. Alternatively, **Sign in** in Nacho runs the CLI login on that host and relays the one-time code to its stdin. Only paste the code from Antigravity, never tokens, passwords or callback URLs.
2. In Nacho's agent settings, check the account on the selected host. Choose **Google Antigravity** and a model offered by the CLI. Start a thread. Use `agy usage` on the host for quotas; Nacho does not poll Google. Use `agy update` to update and `agy logout` to sign out. Sign-out affects the CLI profile on that host.
3. Check permissions before use. Native tools run on the agent host, not in the project sandbox. The agent gets a per-session scratch directory under `~/.nacho/acp-workspaces`; the project is available through session MCP. CLI settings and hooks still apply. Nacho answers permission requests according to the selected mode using one-time decisions. **Full Access** can approve native commands. Keep that host isolated and clear unneeded scratch data there.

### Integration boundary

Nacho identifies itself and speaks [standard ACP](https://antigravity.google/docs/ide/extensions/acp/) over stdio to `agy acp --sandbox --process-per-session`. The CLI owns the agent loop, authentication, session history, model catalog and native tools. As in [T3 Code's ACP integration](https://github.com/pingdotgg/t3code/blob/9f19d7c66013ff9c61b926db6692305a2e327562/apps/server/src/provider/acp/AntigravityAcpSupport.ts), the client explicitly binds a selected model even when the initial session already reports that value.

The harness does not read credential files, implement Google OAuth, impersonate another client, or provide text completions or an MCP-only mode. Do not share credentials or individual entitlements between users or turn this into a raw inference backend. See [Google Antigravity Additional Terms §6](https://antigravity.google/terms).

## Features

- **Data-driven launch:** Each `plugins/acp-harness-*` plugin supplies launch, delivery and cleanup settings. A new profile can reuse an existing transport. A new wire protocol needs its own decoder.
- **SSE keepalives:** Emits `: keepalive` comments every 15s so Cloudflare Tunnel and Workers connections stay open through long thinking and Tier-2 sandbox builds.
- **Warm idle ACP sessions:** Keeps active `AcpStdio` processes warm between turns up to `--idle-timeout` (default 300s / 5 min) for fast follow-ups, while still rotating and revoking per-turn scoped MCP Bearer tokens via `session/close` + `session/load`.
- **Durable resume:** Returns `external_session_id` to Nacho's Durable Object and accepts it back on subsequent turns so sessions resume cleanly across proxy restarts and VM sleep/wake.
- **Native image attachments:** Supports ACP `image` content blocks, thread input items, temporary image files and `stream-json` base64 stdin payloads.
- **Clean session & temp lifecycle:** Sweeps its own temporary MCP/image files automatically, supports `POST /v1/sessions/{id}/delete` via official ACP `session/delete` or declarative CLI delete args (e.g. `codex delete <id>`), and leaves CLI-internal transcript retention to each CLI's own settings (e.g. set `"cleanupPeriodDays": 7` in `~/.claude/settings.json` for headless boxes).

## Steering an active turn

Send an authenticated `POST /v1/sessions/{id}/steer` with `{session_id, turn_id, id, prompt, images}`. Use the Nacho turn number and a unique input ID. Steering does not cancel the active turn. `accepted: true` only admits input to the live driver. The existing turn SSE stream reports `{"type":"input_delivery","id":"…","turn_id":1,"delivered":true}` for a matching receipt. A negative receipt means the input was not consumed; missing evidence is **not** an instruction to resend.

- Codex: `turn/steer` with the native thread and expected turn; correlate the recorded user item by client ID.
- Claude Code: send a UUID-tagged, next-priority message on persistent stream-json stdin; wait for command start or a matching prompt UUID, not a replay.
- Antigravity: update the harness, ACP Remote and proxy together. The harness opts into [steering via a second `session/prompt`](https://antigravity.google/docs/ide/extensions/acp/#work-with-the-agent) on the same session. The previous prompt's `end_turn` without usage signals an immediate handoff: acknowledge the steer and keep streaming until the new prompt finishes. If the previous prompt's `end_turn` includes usage while a steer is in flight, keep reading for the new prompt instead of terminating the turn; confirm delivery once progress or a successful reply arrives for the new prompt, decline if the new prompt returns an error, or finish with the previous result and leave the steer unconfirmed if the connection drops. This confirms handoff to the CLI, not when the model reads the message. An explicit rejection keeps the original prompt running.
- OpenCode: use `_session/steering` only when advertised by ACP. `injected` confirms injection; `promptRequired` leaves the follow-up to Nacho. Plain ACP has no equivalent.
- Mistral Vibe: interactive sessions use `vibe-app-server` when installed, with `turn/steered` delivery notifications. Older ACP-only installations retain standard prompts without concurrent injection.

## Native questions

When Decisions is available, Nacho opts into `question_mode: "interactive"` for a turn. The proxy sends `question` and `question_closed` events to the existing questionnaire UI. A completed asynchronous message is committed as its own assistant segment even in text-only mode. It does not end the turn.

- Async questions use normal follow-up steering (or queue when the turn has finished). Users can pick a suggestion or write their own answer.
- **Decline** dismisses just that card. A blocking question gets an empty answer map, an asynchronous one queues nothing, and a form declines without submitting draft fields.
- Server input requests use the same authenticated steering route with the question ID, empty prompt, and an `answers` map. The proxy checks the active session, turn, and question keys, then answers the original RPC rather than sending a new prompt. Resolution, timeout, and turn teardown clear pending requests. Secret inputs are not supported by the durable inbox.

## Context compaction

Compaction makes room in the agent's context window by replacing older history with a shorter representation. The agent owns this process. It can take time, lose detail, or fail. It is **not** a new prompt, a reason to truncate Nacho's transcript, or proof that the turn finished. The proxy continues reading the same turn. Do not infer compaction from a token count drop, a pause, or assistant prose.

| Transport | Progress | Successful boundary |
| --- | --- | --- |
| [Claude Code stream-json](https://code.claude.com/docs/en/agent-sdk/typescript) | system status `compacting` | `system/compact_boundary` or explicit successful `compact_result` |
| [Codex app-server](https://developers.openai.com/codex/app-server/) | `item/started` for `contextCompaction` | matching `item/completed` (legacy: `thread/compacted`) |
| Vibe app-server | No separate progress signal required | `session/compacted` with a new session snapshot. `session/contextCleared` is a reset, not a compaction. |
| [ACP v1](https://agentclientprotocol.com/announcements/session-compaction-stabilized) | opt into `clientCapabilities.session.compaction`; in-progress update or first summary chunk | `compaction_update` with `completed`, by ID |

The proxy flushes preceding text as an assistant segment, reports live progress via `status`, and emits a content-free `{"type":"compacted"}` boundary. Explicit failure or cancellation uses `compaction_failed` or `compaction_cancelled`; the agent may still continue. The local and Worker stream readers append those events in order. The UI also recognizes Nacho's native `compacted` event. No retained summary is copied into chat. Upgrade the proxy, host and conversation plugin together: older or silent harnesses may show no marker. On API 20 the [operation stream](#turn-recovery) replays retained markers as well as the terminal receipt. A receipt alone cannot reconstruct evicted activity.

If a thread appears to stop, distinguish the live status from the terminal event. Codex can retry (`willRetry`) before `turn/completed`; Claude Code must supply a `result`. Partial text or tools alone cannot turn an interruption into success. Check for a failed turn, pending input, or transport loss before retrying manually: tools may already have run. A long quiet operation still has the idle limit below.

## Event stream (API 20)

`POST /v1/turns/stream` translates interactive ACP v1, thread RPC, stream-json and session-server events to SSE. This is Nacho's proxy protocol, **not** the ACP agent endpoint. The pinned wire inventories and reducer tests are in [src/tests](src/tests/catalog.rs).

- `delta` appends to the current draft. `assistant_snapshot` replaces it, including with the empty string. `assistant_segment` commits it before a tool and starts a new draft. A later `segment_revision` activity corrects that segment in place.
- Match `tool_call`, `tool_update` and `tool_result` by operation and call ID, not name. Merge the fields provided by each update or result. An omitted field does not erase earlier arguments, tool names or progress. Append `output_delta`; replace with `output_snapshot`. Nacho's session MCP log is authoritative for its own executions: frames with `source: "session_mcp"` are not additional tool runs.
- `done` means the turn ended normally. A stopped turn emits `error` with `stop_reason`, `message`, `retryable` and any partial `answer`. The answer is the **tail**, not a concatenation of previously committed segments. Errors without a stop reason are not typed outcomes. Never infer success from text alone.
- A non-billable `context_updated` SSE frame reports live harness occupancy in `prompt_tokens` and a nullable `context_window`. Only `usage` frames carry billing counters.
- Usage can carry separate session totals for tokens and cost. Context occupancy is not billable usage. Record only increments since the last observation for that session and model.
- Interactive requests use the existing session binding and decision UI. Permission modes are unchanged. When a reusable approval is offered, **Allow Always** is preferred; **Allow Once** is a separate choice. The harness determines the available scopes. Existing one-shot-only agent profiles retain their one-shot scope. Ephemeral completions do not open cards.

## Turn recovery

Authenticated health responses advertise `operations_supported`. Send a unique `operation_id` (1–128 letters, digits, underscores or hyphens) with the turn. The proxy claims the ID before starting the harness. Reuse for another session, turn or harness returns HTTP 409. Turns without IDs have no durable recovery.

After a disconnect, keep the original ID and authorization headers. Do not resubmit the prompt. Ownership follows the active attachment: a late exit from a superseded stream cannot revoke its tools.

To stop a running turn, send `POST /v1/sessions/{id}/cancel` with the matching `x-nacho-turn-id`. A positive acknowledgement means cancellation was requested, not that the stream is closed. Keep reading: the agent may send partial text, pending request cancellations, tool results or usage before the terminal frame.

- `GET /v1/operations/{id}` returns the ID and phase. Terminal responses include the original terminal frame in `receipt` and retained activity in `frames`.
- `GET /v1/operations/{id}/stream` replays retained frames, follows live output and ends with one receipt. Deduplicate by `operation_id` and `seq`, not the text. The terminal receipt is separate from the sequence. Repeated POSTs do not execute another turn. They return only the receipt for legacy clients, or replay activity too if the request contains `"replay_events": true`.
- Up to 4,096 frames and 2 MiB of activity are retained per operation. A `stream_gap` activity identifies the evicted prefix. Missing (404), evicted (410) and interrupted are not successful completions.

Keep `NACHO_ACP_STATE_DIR` (default `~/.nacho/acp-proxy`) private and persistent across restarts. One proxy owns the SQLite journal. It stores identifiers, terminal answers or errors, and periodic activity snapshots that may include tool inputs and outputs. After restart an unfinished operation is interrupted; a retained draft may be partial. The journal limits active operations to 64, stops an operation after one hour without activity, keeps 256 recent terminal frames up to 1 MiB each and retains IDs for 24 hours, pruning on admission. Oversized receipts become explicit errors. Admission returns HTTP 429 at 16,384 retained IDs. Never reuse expired IDs.

## Protocol fixtures and tests

[wire-tags.json](src/tests/wire-tags.json) pins the ACP v1 schema revision, Codex app-server unions, Claude Code stream and SDK unions, OpenCode ACP translation, and both Vibe transports. When updating a harness, compare the public wire types against the fixture and add a classification and a behavior test for new events. Classification includes deliberate omissions, such as signatures, raw reasoning and channels that were not negotiated. The fixture is not a subscription to every internal event. New unrecognized names are counted per turn without their payloads.

Run from the repository root on Unix with Python 3. The proxy tests include scripted peers and disconnects. The host tests cover the standard agent endpoint, actual decision cards, cancellation and process restarts. No model credentials are needed.

```sh
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
cargo test --locked --manifest-path plugins/acp-remote/proxy/Cargo.toml
cargo test --locked -p nacho-host-local --test rpc_acp_server
cargo build --locked --manifest-path plugins/acp-remote/proxy/Cargo.toml
NACHO_TEST_PROXY="$CARGO_TARGET_DIR/debug/nacho-acp-proxy" cargo test --locked -p nacho-host-local --test acp_remote_e2e -- --include-ignored --test-threads=1
```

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

### Supervision and upgrades

The VM needs Linux, Python 3.8 or newer, curl and permission to install a system unit (root or noninteractive sudo). The enabled `nacho-acp-proxy.service` runs as the existing CLI user on loopback. Its mode-0600 environment file and managed releases live under `~/.local/share/nacho-acp-proxy`. On systems without systemd, a bounded local supervisor restarts failed processes and is started again on the next acquire after a reboot.

API 16 adds a build ID and per-process generation to authenticated health. The host checks those values, the version and API against the hosted route. A healthy compatible process is reused. A changed SHA-256 pin or incompatible API triggers staging. Unpinned downloads require the adjacent release manifest and checksum file. An explicit SHA-256 pin also supports standalone binaries. Published builds use the first 12 characters of the Git commit as their build ID.

The installer runs the candidate on an ephemeral loopback port before requesting an authenticated drain. Busy proxies reject the drain and stay online. After switching `current`, the installer checks for a new generation with the expected identity. On failure it switches back to `previous`, verifies recovery and reports the failed upgrade. CLI credentials and session data stay in the existing home directory.

## Background commands (API 21)

After 120 seconds, a pending MCP `run_command` returns a job ID and
`watch_command` arguments. Watch from the same session instead of rerunning
the command. Each watch waits up to 60 seconds (default 30; 0 polls).
Completed results are held in memory for up to 10 minutes. The handoff
does not extend the command's execution budget.
