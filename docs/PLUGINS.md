# Nacho Plugin Authoring Guide

Nacho is built on a **Cordis microkernel** (`nacho-kernel`) where every feature — agent loops, LLM providers, tools, runtimes, UI panels, themes, and self-editing devtools — is an equal, hot-swappable plugin.

Plugins compile to **WASM Components (`wasm32-wasip2`)** against the canonical `nacho:kernel@0.1.0` WIT world and can be loaded, hot-swapped, enabled, disabled, or unloaded **live** with zero restart.

---

## 1. Cordis Mental Model

1. **Spatiotemporal Composability (`EffectScope` + LIFO Disposables)**
   - Every plugin mounts into its own `EffectScope`.
   - Every registration (`provide_service`, `subscribe`, `intercept`) returns a handle owned by that scope.
   - Unloading or hot-swapping automatically unwinds all handles in LIFO order with zero leaks.
2. **Reactive Dependency Injection (`provides` & `requires`)**
   - Declare the service keys your plugin exports (`provides`) and depends on (`requires`).
   - Dependents mount automatically when required services appear and cleanly suspend/remount when a provider reloads.
3. **Zero Protected Plugins**
   - Every plugin is equal. Never assume another optional plugin is active; degrade cleanly if a service call returns `service_not_found`.
4. **Atomic Hot-Swap with Rollback**
   - Calling `plugin_load_file` or `plugin_load_wasm` with an existing plugin's `id` hot-swaps the WASM component live. If the new version's `mount()` fails, the kernel rolls back to the previous version automatically.

### Updates and recovery

**Update all** verifies the downloads and sends the complete set to `service.kernel_control.install_batch`. The local host checks each component’s digest, identity, version, contract requirement and WIT imports. It mounts replacements in dependency order on private routes, checks the registered services, and renders a fresh UI snapshot when a root is expected. The old routes remain available during validation. A failure discards the candidates and their staged KV writes and timers. A successful update commits the binaries, metadata, KV writes and installation receipt in one SQLite transaction before publishing the routes.

Keep mount hooks idempotent. A trial mount suppresses event broadcasts. Network requests, filesystem writes and arbitrary changes to another service’s in-memory state cannot be undone by the SQLite transaction. Render handlers and services they call can run in a separate WASM instance while an event is running. Read shared state through services instead of relying on mutable guest globals.

On startup the local host validates saved overrides together, then retries them individually if the group fails. An invalid override moves to `kernel_wasm_quarantine`, leaving the bundled implementation available when present. Check `service.kernel_control.status` → `plugin_recovery` for the current startup’s rejected IDs and errors. A successful reinstall clears that plugin’s quarantine record. If you explicitly disabled the root or its dependencies, start the desktop with `--safe-mode` to review your configuration.

---

## 2. Quickstart: Write, Build, and Hot-Load a WASM Plugin

### Plugin artwork

Place a self-contained `icon.svg` next to the plugin’s `Cargo.toml`. Use a square viewBox, explicit fills or strokes, and shapes that stay legible at 21 and 32 pixels. Use `currentColor` for marks that should follow the theme. To share one SVG across plugins, set `icon = "../shared-client/icon.svg"` in `[package.metadata.nacho]`. The path must stay inside the plugins directory.

The publisher includes the SVG in the signed catalog, including when an incremental build reuses a previously released binary. A native plugin can return the same asset from `PluginInstance::icon` so the installed list also works offline. The plugins page requests this optional metadata with `{"include_icons": true}` on `service.kernel_control.status`. A catalog SVG takes priority.

### Fast Iteration Setup (1–2s Rebuilds)
Use `plugin_scaffold` (or create a standalone crate under `~/.local/share/nacho/plugins/<name>`) with a shared target directory so `serde`, `wit-bindgen`, `nacho-sdk`, and `nacho-contracts` compile only once:

```bash
rustup target add wasm32-wasip2
CARGO_TARGET_DIR="$HOME/.local/share/nacho/plugin-target" \
  cargo build --manifest-path "$HOME/.local/share/nacho/plugins/my-plugin/Cargo.toml" \
  --target wasm32-wasip2 --release
```

Then load or hot-reload the resulting `.wasm` live via `plugin_load_file` (local) or `plugin_load_wasm` (remote container / base64).

### Minimal `Cargo.toml`
```toml
[package]
name = "my-nacho-plugin"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
nacho-contracts = { git = "https://github.com/OlaHulleberg/nacho", package = "nacho-contracts" }
nacho-sdk = { git = "https://github.com/OlaHulleberg/nacho", package = "nacho-sdk" }
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"

[profile.release]
opt-level = "s"
debug = 0
```
*(When working inside a local checkout of Nacho, you may also point `nacho-contracts` and `nacho-sdk` at local `path = ".../crates/nacho-contracts"` / `".../crates/nacho-sdk"`.)*

### Minimal `src/lib.rs` (WASM Component)
```rust
use nacho_contracts::services;
use nacho_sdk::{Manifest, NachoPlugin, Payload, PluginCtx, PluginError, export_plugin};
use serde_json::json;

#[derive(Default)]
struct MyPlugin;

impl NachoPlugin for MyPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "community.my-plugin".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.my_plugin".to_owned()],
            requires: vec![services::STORAGE.to_owned()],
        }
    }

    fn mount(&self, ctx: PluginCtx, _config: Payload) -> Result<(), PluginError> {
        ctx.provide_service("service.my_plugin")?;
        Ok(())
    }

    fn unmount(&self, _ctx: PluginCtx) -> Result<(), PluginError> {
        Ok(())
    }

    fn invoke_service(
        &self,
        _ctx: PluginCtx,
        _service: &str,
        method: &str,
        _input: Payload,
    ) -> Result<Payload, PluginError> {
        match method {
            "ping" => Payload::json(&json!({ "ok": true })),
            other => Err(PluginError::new("unknown_method", format!("unsupported {other}"))),
        }
    }
}

export_plugin!(MyPlugin);
```

---

## 3. WIT Interface (`nacho:kernel@0.1.0`) & `PluginCtx`

Every plugin imports `host` and exports `lifecycle` (generated automatically by `nacho_sdk::export_plugin!`):

| `PluginCtx` method | Purpose |
|---|---|
| `provide_service(service)` | Expose `service` routed to `invoke_service`. |
| `call_service(service, method, payload)` / `call_json(...)` | Call any active kernel or plugin service. |
| `subscribe(topic)` | Subscribe to broadcast events dispatched to `on_event`. |
| `intercept(topic, priority)` | Register a waterfall interceptor dispatched to `on_intercept` (lower priority runs first; return `InterceptOutcome::Pass(payload)` or `InterceptOutcome::Halt(payload)`). |
| `emit(topic, payload)` | Emit a topic event through interceptors and subscribers. |
| `dispose(handle)` | Release a registration handle early. |
| `log(level, message)` | Emit a host log line. |

---

## 4. Core & Standard Service Directory

All service keys are defined in `nacho_contracts::services`:

| Service Key | Key Methods | Purpose |
|---|---|---|
| `service.storage` | `kv_get`, `kv_put`, `kv_compare_put`, `kv_delete`, `kv_list`, `log_append`, `log_read` | Persistent SQLite KV store (namespaced) & append-only event logs. |
| `service.update_provider.*` | `list`, `check`, `apply`, optional `dismiss` | Companion artifacts managed by a plugin. |
| `service.usage_limits.*` | `read_usage_limits` | Generic rate-limit / quota provider discovered dynamically by `nacho.usage`. |
| `service.timer` | `schedule`, `cancel`, `cancel_owner` | Bounded one-shot wakeups (`50ms..24h`, max `64` per owner) emitting events onto the kernel bus; auto-cancelled when the owning plugin is disabled, unloaded, or hot-swapped. |
| `service.ui` | `register_surface`, `register_provider`, `register_keybindings`, `set_theme_patch`, `set_layout_patch`, `unregister_plugin`, `get_snapshot`, `dispatch_action` | Pure replace window-root UI registry, keyboard shortcuts, themes, and window chrome (`use_system_titlebar`). |
| `service.ui.shell` | `register_slot_provider`, `register_slot_surface`, `register_view`, `register_settings_section`, `register_drawer_tab`, `unregister_plugin`, `list_extensions`, `render_slot`, `get_state` | Optional, replaceable UI Framework plugin (`nacho.ui.shell`) used by bundled & external UI plugins alike. Its `ui_action`s include `select_session { session_id }`, which selects that session, switches to the chat view and emits `ui.updated`; any plugin can send it instead of writing the studio state. `set_view { view }` remembers the view it replaces under the `ui_state` key `previous_view`, and `back` returns to that view if it is still built in or registered, else to `chat`. |
| `service.loop` | `run_turn`, `resume`, `steer`, `followups_read`, `followups_apply`, `run_followups`, `compact`, `clear`, `cancel_turn`, `turn_status` | Optional, replaceable Agent Loop Framework plugin (`nacho.durable-loop`). `clear { session_id }` returns `{ session_id, cleared }`: it empties the session's conversation, discards any pending model or tool step, and drops its stream and cancel keys, keeping the turn ID, event log, and queued steers. The next `run_turn` starts a new conversation with a freshly composed system prompt. Discarding a pending step reports `cleared: true` even if the conversation is empty. `clear` answers `session_busy` while a turn is running. At mount, the loop clears stale running flags on local status rows without changing their checkpoints or touching remote status rows. `compact { session_id }` returns `{ session_id, compacted, messages_before, messages_after }`: it keeps the leading system messages and a recent tail of about 16k estimated tokens (4 bytes per token, 8192 per image) without splitting a tool call from its result, summarises the older turns with `service.llm.complete` (retrying once with the oldest half dropped on a context overflow), rebuilds the system message through `agent.system_prompt`, and saves the checkpoint once. It answers `session_busy` when `loop_status` says a turn is running or the checkpoint is `PendingModel` or `PendingExec`, and leaves the checkpoint untouched when the summary fails or is empty. The loop also compacts by itself, before a model step, once the conversation is estimated at 75% of the model's `context_window` (the last response's `usage.prompt_tokens` plus an estimate for the messages added since); a failed attempt is skipped for the rest of the turn and retried on the next turn or resume, and `agent.post_compact` is emitted after automatic compaction too. It never compacts automatically when the window is unknown. `context_window` comes from `service.model_catalog.lookup` through `service.providers.resolve_model` and `RunTurnReq` into the checkpoint. |
| `service.tools` | `list_defs`, `register_tool`, `unregister_plugin`, `invoke`, `set_disabled_builtins` | Dynamic LLM agent tool registry. `set_disabled_builtins {names}` takes built-in tools (`run_command`, ...) out of `list_defs` and dispatch so a plugin can register a tool of that name; the default is none. |
| `service.web_search` | `search`, `list_providers` | Pluggable web search registry and `web_search` tool (`nacho.web-search`). `search { query, provider_id?, limit? }` finds active `service.web_search_provider.*` plugins, tries available providers by priority with failover, and returns `{ query, provider_id, provider_label, results }` where each result has `{ title, url, snippet, published? }`. The tool is registered in `service.tools`, so native turns and ACP harnesses through Nacho MCP get web search automatically. |
| `service.web_search_provider.*` | `info`, `search` | Web search provider plugins (`nacho.web-search.exa`, `nacho.web-search.tavily`). `info` returns `{ id, label, description, priority, available }`; `search { query, limit }` returns `{ results }`. Both providers work keyless, or use `EXA_API_KEY` / `TAVILY_API_KEY` when set. |
| `service.commands` | `register_command`, `unregister_plugin`, `run`, `list` | Slash command registry (`nacho.commands`): `run` finds a command by name and calls its owner's `run_command`; `list {}` returns `{ commands: [{ name, description }] }`, one entry per name (the one `run` picks), sorted by name. |
| `service.kernel_control` | `status`, `install_batch`, `load_plugin`, `load_plugin_file`, `reload_plugin`, `schedule_reload_plugin`, `enable_plugin`, `disable_plugin`, `unload_plugin`, `revert_plugin`, `list_persisted` | Live plugin lifecycle & WASM persistence. |
| `service.plugin_repos` | `get_state`, `add_repo`, `remove_repo`, `toggle_repo`, `refresh_repos`, `install_plugin`, `update_plugin`, `update_all`, `revert_plugin` | Signed plugin repository catalog & installs. |
| `service.session` | `create_session`, `create_child_session`, `get_session`, `delete_session`, `append_event`, `get_events`, `fork_session`, `list_sessions`, `get_checkpoint`, `save_checkpoint` | Conversation threads & durable checkpoints. |
| `service.providers` | `get_state`, `register_provider`, `unregister_provider`, `save_provider`, `select_model`, `set_reasoning`, `resolve_model`, `test_provider`, `refresh_models`, `clear_key` | Model provider registry & active model selection. Requests accept an optional `account_id` (defaulting to `"default"`), carried on `ModelConfig`; `test_provider` classifies rate-limit (`rate_limited` / `http_429`) and auth (`auth_expired` / `http_401` / `http_403`) failures via `ProviderErrorKind`. |
| `service.projects` | `list`, `add`, `select`, `remove`, `git_status`, `git_diff`, `list_files`, `read_file` | Local project directories & git status/diffs. |
| `service.runtimes` | `list`, `set_default`, `get_thread_runtime`, `set_thread_runtime`, `run_turn`, `steer`, `followups_read`, `followups_apply`, `cancel_turn`, `turn_status`, `compute_status` | Local & remote compute runtime targets. `steer`, `followups_read`, `followups_apply`, `cancel_turn`, and `turn_status` go to the thread's runtime and fall back to `service.loop` when it doesn't implement them. |
| `service.automations` | `invoke_tool`, `list`, `tick` | [Signed GitHub listeners](./github-listeners.md) use automatic webhook registration via the connected Worker, GitHub write policy, thread-scoped `listener_*` tools (create, list, update, pause, resume, test, delete) and CodeMode JavaScript. Only explicit tool calls act; listener stdout never starts a model. Existing Rhai listeners keep their original sandbox until explicitly converted. [CodeMode timers](./timers.md) (`timer_*`) run JavaScript in the owning thread with the same explicit-wake semantics and no webhook. Durable schedules and code-first monitors (`nacho.automations`). Tools `schedule_*` and `monitor_*` support `create`, `list`, `update`, `delete`, `pause`, `resume`, and `run_now`. Triggers support one-shot `at` (`run_at_ms`/`delay_ms`), intervals (`every_ms`), and 5-field UTC cron expressions. Monitors default to code actions executed through `service.codemode`: empty stdout is quiet, non-empty stdout with exit code 0 triggers the model with a rendered prompt (`{{output}}`, `{{name}}` placeholders), and busy threads are steered. Schedules persist in `service.storage` and drive one-shot `service.timer` wakeups. |
| `service.runtime.cloudflare` | `preview_deploy`, `confirm_deploy`, `cancel_deploy`, `sign_in`, `update_worker`, `sign_out`, `refresh_deployments`, `sleep_all`, `run_turn`, `resume`, `followups_read`, `followups_apply`, `cancel_turn`, `compute_status`, `sleep_compute`, `pull_changes`, `remote_git_status`, `remote_git_diff` | Cloudflare Workers Durable Object runtime target. `sign_in` and `confirm_deploy` use the default cf profile with browser login or inherited `CLOUDFLARE_API_TOKEN`. Set `CLOUDFLARE_ACCOUNT_ID` for multiple accounts or to confirm a legacy deployment. Requires a stable cf 1.x release (1.2.0 or later) and GitHub CLI with attestation verification. Updates preserve Worker secrets. |
| `service.workspace` | `read_file`, `write_file`, `delete_file`, `list_files`, `snapshot`, `file_sizes` | Session virtual filesystem. |
| `service.http` | `request` | Generic outbound HTTP client. |
| `service.fs_local` | `read`, `write`, `edit`, `list`, `search` | Scoped local filesystem operations. |
| `service.shell_local` | `run`, `cancel_session` | Scoped local shell execution with stdin, process-group cancellation, timeouts, and output limits. Runs with the normal host environment and PATH; no command shims or shell guards are installed. |
| `service.git_local` | `status`, `diff`, `ref_sha`, `is_ancestor`, `origin_url`, `push_exact`, `worktree_add`, `worktree_remove` | Local git inspection, worktrees, and exact managed pushes. `push_exact` validates the reviewed repository against the remote's effective push URL (including `pushurl` and `url.*.insteadOf`/`pushInsteadOf` rewrites), verifies the exact source commit exists, and runs `git push --porcelain` with an exact OID refspec and explicit `--force-with-lease` using the user's normal local Git configuration and credential helpers. |
| `service.github` | `status`, `whoami`, `render_ui`, `write_state`, `resolve_decision`, `ui_action` | GitHub settings and approval-gated Cloud Git pushes (`nacho.github`) use the account in Settings → GitHub. Models use normal `git` and `gh` CLI commands instead of custom GitHub agent tools; Cloud workspaces get default Git proxy settings, identity, and upstream defaults so `git clone`, `git fetch`, `git commit`, and `git push` work transparently for the workspace repository. Writes follow the default access level and repository rules. Review requests in the thread or the shared For you inbox. See [GitHub write approvals](#github-write-approvals) for thread grants and repository rules. Pending approvals are stored as generic decisions in `service.decisions` and rendered by `nacho.decisions`; `resolve_decision` is the approval action handler. Pending requests can suspend the native durable loop or return a structured `approval_required` result to MCP/CLI agents. The Worker holds the token and rejects credential export. Repository write capability is checked before prompting and read-only credentials surface a Connect write-capable account warning. Normal local shell `git`/`gh` are not intercepted or restricted. Legacy device tokens and grants are ignored. |
| `service.decisions` | `create`, `list`, `get`, `resolve`, `invoke_tool`, `render_ui`, `ui_action` | Durable generic human-decision inbox (`nacho.decisions`) for plugin approvals and asynchronous agent questions. Stores `DecisionRecord`s in `service.storage` (statuses `pending`, `dispatching`, `resolved`, `rejected`, `failed`, `cancelled`, `expired`), runs generic approval action handlers via `DecisionHandlerReq`/`DecisionHandlerRes`, and renders the shared top-left `For you` inbox with a count and scrollable requests plus `composer_top` cards. Requests may include a compact `inbox_label` and optional `review` rows with plain-text `label` and `value` fields. Approval cards fall back to `detail` when rows are absent. Registers the `ask_user` agent tool for multi-step `single_choice`, `multi_choice`, and `text` questionnaires; the Back action revisits earlier steps before submission. Answers are collected one step at a time, validated, and delivered as a durable tool result. Resolving a bound tool decision resumes the durable loop asynchronously through `service.loop.resolve_tool_approval` or sends the result to external threads through `service.orchestration`. Cancelling a turn cancels its pending decisions, and interrupted dispatching decisions are marked failed on mount. |
| `service.file_store` | `put`, `get_meta`, `resolve_local`, `resolve_for_session`, `read_bytes`, `delete` | Scoped file attachment storage backing `/files` HTTP upload and download routes (`nacho.file-store-local`). `put` takes `bytes_base64` (any backend) or a host-staged `staged_name` (local fast-path); `resolve_local` and `resolve_for_session`'s optional `session_path` are local-only, and `/files/{id}` falls back to `get_meta` + `read_bytes` for stores without them. |
| `service.devtools` | `get_permissions`, `set_permission`, `reset_overrides`, `invoke_tool`, `ui_action` | Self-editing devtools & scoped agent permissions. |

On the local SQLite host, `kv_put` and `kv_compare_put` accept `"ephemeral": true`. Rust callers can wrap a request in `KvMutation::ephemeral(request)`. The value shadows any durable row at the same key until the host restarts. Ordinary reads and lists see the overlay. A durable put replaces it. A regular delete removes both values, while an ephemeral delete reveals the durable value. Read the key before an ephemeral compare so the host can compare against a previously persisted value without disk I/O.

For progress shared between concurrent service calls, include `"lease": {}` on an ephemeral write. The host removes that revision when the calling service returns, fails, times out or is cancelled. An optional `lease.on_drop` topic and `lease.event` payload let the plugin invalidate a view when cleanup removes the value. Explicitly clearing or replacing the key disarms that notification.

A native plugin that only displays the official catalog can call `nacho_plugin_repos::read_official_index(&ctx)` with the `native` feature and declare `service.http` in its manifest. The reader returns the verified index as JSON using the built-in official URL and signing key. It does not require `service.plugin_repos` or use repository settings, credentials, or lifecycle methods.

### GitHub write approvals

**Settings → GitHub** manages a single account for desktop and cloud threads. **Connect with GitHub** authorizes the `nacho-harness-cloud` GitHub App through the OAuth device flow: the Worker requests a code, the settings page shows it, and the Worker exchanges it for an expiring user access token plus a refresh token stored only in the Worker's Durable Object SQLite database inside the user's own Nacho deployment. Tokens and refresh tokens are never sent to or stored by central Nacho infrastructure; only the user's deployment can access them, API responses never include them, and the `get_credential` service method is denied to all callers. The page also links to install or manage the app on GitHub and can recheck repository access. On desktop, when a local `gh` login is detected, **Continue with gh CLI** uploads that token as a secondary option; **Use a personal access token** remains available as a fallback. Desktop tools use a ready runtime with `integration_settings_v1` to fetch the account and forward GitHub API requests. The Worker checks the credential generation and policy revision before making a request and refreshes expiring GitHub App tokens without changing the generation. If the account is unavailable, Cloud Git proxy requests stop. Local shell `git` and `gh` continue to use their own credentials.

To allow automatic writes to one repository, set **Default access** to **Ask before writing**, then expand **Add repository** under **Repository rules**. Enter `owner/repository` and choose **Full access** in the **Save as** row. Each access button saves immediately. Expand an existing rule to change its access or branches, or choose **Remove** to restore the default.

- **Read only** blocks writes. **Ask before writing** requests approval unless the current thread already has permission. **Full access** skips approval. Repository names are matched case-insensitively.
- Protected branch names are exact, case-sensitive matches. Allowed prefixes such as `feat/` and `fix/` restrict writes to branches starting with one of those prefixes. Separate entries with commas. Protection takes precedence, including on merges and pushes. With branch rules, specify a branch for file writes.
- **Accept once** approves only the pending write. **Always accept** approves it and remembers the choice for that root thread and its subagents, including future managed pushes and ordinary Cloud Git pushes with a known thread. Forks and unrelated threads have their own approvals. Direct service calls without thread context cannot use a thread grant.
- The chevron opens **Auto Accept for All Threads**. This approves the request and changes the default to **Full access**. Explicit repository rules still apply. **Reject** declines the write. A credential warning offers **Reject** and **Open GitHub settings**.
- **Manage account → Clear approvals** invalidates remembered choices across threads without changing the default or repository rules. Changing the default, saving or removing a rule, or reconnecting credentials also invalidates prior grants. The `reset_write_grants` action restores **Ask before writing** and keeps repository rules. **Disconnect** removes the token and keeps the rules. **Reset** disconnects the account, removes the rules and restores the default of **Full access**.

Approvals are stored when the decision is made, even if the operation later fails. They never bypass credentials, read-only access, branch restrictions or exact-commit checks. Local shell commands run outside the GitHub plugin.

Cloud Git push mediation supports branch updates, tag pushes, ref deletion, and multi-ref pushes. Branch protection and allowed-prefix rules apply to branch pushes and deletions.

### Managed updates

Declare a unique `service.update_provider.<name>` in your manifest and provide it when mounted. `nacho.app-updater` discovers active services through `service.kernel_control.status` and updates eligible managed components automatically; providers do not expose manual update controls or sidebar notices. The service name and the item's stable `id` identify one update. The provider owns release verification, credentials, installation and recovery.

- `list` takes `ListManagedUpdatesReq` and returns an array of `ManagedUpdate` from `nacho_contracts::managed_updates`. Return cached metadata without waking targets or starting an update. Set `can_apply` only when an update is actionable. Mark pinned and unavailable items with the corresponding status. Keep tokens and private endpoints out of all display fields.
- `check`, `apply` and optional `dismiss` take `ManagedUpdateReq` with the item ID and return `ManagedUpdateRes` with `ok` and an optional `message`. Refresh release metadata on check. Revalidate the target before installing. For background work, publish `updating` while it runs.
- Emit `topics::UPDATES_CHANGED` after state changes. The UI reads the current service list again, so disabling or unloading a provider removes its capabilities.

### Usage Limits Providers

Declare a unique `service.usage_limits.<name>` in your manifest (`nacho_contracts::services::USAGE_LIMITS_PREFIX`) and provide it when mounted. `nacho.usage` discovers active services with that prefix through `service.kernel_control.status` and calls `read_usage_limits` on each one, deduplicating snapshots by `(source_id, host_id)`.

- `read_usage_limits` accepts `ReadUsageLimitsReq` (`harness_id`, `force`) and returns `UsageLimitsRes { snapshots: Vec<UsageLimitSnapshot> }` from `nacho_contracts::usage`.
- If the provider has no configured credentials, return an empty `UsageLimitsRes { snapshots: vec![] }` cleanly rather than an error. Never leak API keys or tokens in logs, snapshots, or error messages.
- Respect `force`: cache recent successful responses briefly (e.g. 60 seconds) so repeated UI refreshes do not hammer upstream APIs, and bypass the cache when `force` is `true`.
- Degrade cleanly on auth or subscription errors (for example, return a snapshot with an empty `windows` list and a concise `detail` string) so other active usage-limit providers continue to load normally.

> **Mandatory API Policy:** Usage-limit providers MUST **ONLY** query officially documented public REST endpoints explicitly intended for clients (such as OpenCode Go's `GET https://opencode.ai/inference/go/v1/usage`, documented at `https://opencode.ai/docs/go/#usage`) or native CLI/ACP local protocols. **NEVER** call undocumented/internal subscription endpoints, scrape web dashboards, or spoof first-party client headers or tokens — many subscription plans forbid direct undocumented polling and will ban accounts.

---

## 5. Event Topics & Waterfall Interceptors

All standard topic names live in `nacho_contracts::topics`:
- `ui.updated` — triggers live GPUI snapshot refresh (always emit after mutating UI state in `service.storage`!).
- `kernel.plugin.deactivated` — emitted by the kernel (`{ "plugin_id": "..." }`) when a plugin is disabled, unloaded, or deactivated during a sequential reload. A staged replacement publishes the new services without a deactivation gap.
- `session.event` — emitted whenever an event is appended to a thread.
  - `payload.timestamp_ms` is the event time in Unix milliseconds. When appending messages, reasoning summaries, tool calls/results, assistant attachments and terminal notes, the session log fills in missing timestamps without replacing a producer's timestamp. Forks and remote replay preserve the original payload, so older events may have no timestamp.
  - A `reasoning_summary` event carries a block of user-visible progress text in `payload.content`. Keep it in sequence with tool calls and assistant messages, not in the model prompt or final answer. Streams marked `kind: "raw"` do not produce summaries.
- `agent.system_prompt` — waterfall interceptor emitted on the first admitted turn of a fresh history (`SystemPromptPayload { session_id, base, sections }`) so plugins (such as `nacho.projects` or custom memory/persona plugins) can append priority-sorted `SystemPromptSection` blocks without modifying `durable-loop`.
- `agent.post_compact` — emitted by `durable-loop` after `service.loop.compact` or an automatic compaction saves a compacted checkpoint, with plain data `{ session_id, turn_id, messages_before, messages_after, summary }`. It carries no storage operations; a plugin that keeps state about the system prompt writes its own key when it sees it.
- `agent.pre_turn` — waterfall interceptor emitted once when `service.loop.run_turn` starts, before the system prompt (`PreTurnPayload { session_id, turn_id, model_config, external_loop_service, abort_reason }`). Interceptors can adjust `model_config`, including its `account_id`, or set `abort_reason` to fail the turn without calling the model. Changes to `model_config` are ignored on abort. `resume` uses the persisted model config without re-running the hook. On admission, `external_loop_service` puts the checkpoint in `LoopPhase::PendingExternal` and routes the turn through `<service>.run_external_turn` (with `ExternalTurnReq.fresh` signaling a new or reset external conversation, and `system_prompt` populated on `fresh` turns and `None` otherwise) while `durable-loop` keeps the outer checkpoint, event log, status, and cancel lifecycle; `step_budget: 0` returns `unsupported_step_budget`, external services subscribe to `agent.cancel_requested` to stop in-flight work, and `resume` fails an interrupted external turn (`external_turn_interrupted`) instead of falling back to `service.llm`.
- Durable follow-up queues (`followups_read` / `followups_apply`) support ordered `queue`, `hold`, `steer`, and `interrupt` items; interrupt cancels the active turn and runs the promoted replacement as the next turn, while queued items run after the current turn completes. `run_followups { session_id }` consumes the next ready queued item and runs its turn when the session is idle. Queued messages wait for suspended steps (including tool approvals); only an interrupt can supersede them. Stop pauses pending items, not future messages on an empty queue. If admission fails before the checkpoint is saved, the message returns to the paused queue for retry.
  - During a running turn, Enter (also the default for `send_prompt`) uses `steer`. It never requests cancellation. Tab adds a FIFO `queue` item for a later turn. Both appear immediately above the composer. Interrupt and replace is a separate explicit action.
  - Local steers enter the next `agent.pre_model` boundary. For external turns the loop reserves the message against the current turn and calls `steer_external_turn`. Acceptance leaves the message visible as “Steering…”. A matching `agent.input_delivery` receipt moves it into the transcript exactly once. Unsupported or declined input becomes a queued follow-up. If delivery is still unknown when the turn ends, the message stays on hold for manual review instead of replaying automatically.
- `agent.pre_model` — waterfall interceptor emitted before each model call and before `agent.done` (`PreModelPayload { session_id, turn_id, step, messages }`), populated with any queued `service.loop.steer` follow-ups; plugins can inspect or append visible (`user_message`) or hidden (`context_message`) messages.
  - A `PreModelMessage` defaults to `continuation: "follow_up"`. Set `continuation: "context_only"` on a hidden refresh to save it in history without requesting another model call before `agent.done`. If every new message is a hidden refresh, the loop returns the completed answer. A visible message always requests a follow-up, even if marked `context_only`. Any follow-up, including a hidden steer, sends the entire batch to the model.
  - Set `expire_on_compact: true` on a hidden `PreModelMessage` to keep it in the durable loop's model history only until the next successful compaction. The flag defaults to `false` and is ignored for visible inputs. Manual and automatic compaction exclude marked inputs from both the summary and the retained history without removing their events. If no older input remains to summarize, compaction is skipped without calling the model or emitting `agent.post_compact`. A failed or skipped compaction leaves the history and marks unchanged.
- `agent.cancel_requested` — emitted once by `durable-loop` when it records a `cancel_turn` request, without waiting for the running tool to return. Carries `{ session_id, turn_id }` (zero if there is no checkpoint yet). External services should ignore requests for an older turn. The native local shell capability subscribes and cancels its commands for that session. A replacement `service.shell_local` must subscribe to keep implicit Stop behavior: `cancel_session` remains callable, but the loop no longer calls it. A WASM component cannot handle this notification concurrently with its own blocked `invoke_service`; put the process owner in a separately runnable component if it needs to handle Stop during that call.
- `agent.step`, `agent.thinking`, `agent.delta`, `agent.tool_call`, `agent.tool_result`, `agent.done`, `agent.cancelled` — durable agent loop lifecycle. `agent.cancelled` reports the stopped turn, not the request. On failure, `agent.done` includes `error`, `error_code` when known, and `account_id` from the checkpoint’s model config when set, including after `resume`.
- `exec.output` — live command output chunks.
- `orchestration.updated`, `swarm.updated`, `github.updated` — subsystem updates.

### Background Polling & OS Notifications (Plugin Patterns)
- **Recurring polling / cron via `service.timer`:** Subscribe to a custom topic in `mount()`, call `service.timer` → `"schedule"` with `{ "delay_ms": 30000, "topic": "my_plugin.poll", "payload": {}, "owner_plugin_id": ID }`, and re-schedule inside `on_event` after each poll. When your plugin is disabled, unloaded, or hot-swapped, the host automatically cancels all active timers for `owner_plugin_id`.
- **OS desktop notifications via `service.shell_local`:** Plugins can trigger native notifications without any core bloat by invoking `notify-send` (Linux), `osascript -e 'display notification ...'` (macOS), or PowerShell toast APIs (Windows) through `service.shell_local`.

### Registering a Custom Agent Tool Plugin
1. Call `service.tools` → `"register_tool"` with `RegisterToolReq { plugin_id, service, def: ToolDef { name, description, parameters } }` in `mount()`.
2. Handle `method == "invoke_tool"` on your plugin's service, decoding `InvokeToolReq { session_id, tool_name, arguments }` and returning `InvokeToolRes { ok, summary, output, file_path, additions, deletions, backend_used, exit_code, images }` (`images` is optional and defaults to empty; tools-core validates any images once before they reach the loop or a model).
3. Call `service.tools` → `"unregister_plugin"` with `{ "plugin_id": ID }` in `unmount()`.

Successful tool results with `images` appear as clickable thumbnails below the tool or grouped file reads in the desktop and web conversation. Nacho MCP also returns them as image content blocks alongside the text. Keep base64 data in `images`, not in `output`. The built-in `read_file` uses this path for PNG, JPEG, GIF and WebP files up to 2 MiB in a local project or active sandbox. Reading an image does not publish a downloadable attachment.

### Registering a Slash Command
1. Call `service.commands` → `"register_command"` with `RegisterCommandReq { plugin_id, service, def: CommandDef { name, description } }` in `mount()`, ignoring failure: do not list `service.commands` in `requires`, and tolerate the registry being absent. The registry (`nacho.commands`) must be mounted before your plugin. `name` is lowercased and a leading `/` is dropped; it may not be empty or contain `/`, whitespace or `::`, and a name held by another plugin is refused.
2. Handle `method == "run_command"` on your plugin's service, decoding `RunCommandReq { session_id, name, args }` and returning `CommandOutcome { prompt, banner }`. A `prompt` is sent as the user's message; without one the command is handled, nothing is sent, and `banner` is shown. An error is shown to the user.
3. Call `service.commands` → `"unregister_plugin"` with `{ "plugin_id": ID }` in `unmount()`. The registry also drops a plugin's commands when it sees `kernel.plugin.deactivated` for it.

The conversation treats a leading `/word` as a command only when the word is followed by whitespace or the end of the text, so paths like `/etc/hosts` go to the model untouched. Text for an unregistered command is sent unchanged; an error from a registered command's handler is shown and the text is not sent.

`nacho.durable-loop` registers `/compact`, which compacts the conversation and shows the message count before and after, and `/clear`, which starts a new conversation in the same session. Both answer `session_busy` while a turn is running. If a turn is interrupted or parked, `/clear` discards its pending work, whereas `/compact` still refuses it. A parked turn remains resumable if it is not cleared.

### Offering Composer Suggestions
A `composer` node can offer a list as the user types. Set its `suggest` to groups of `{ trigger, items }`, where `trigger` is one character and each item is `{ label, detail, insert }`. When the word before the caret starts with a group's trigger, at the start of the text or after whitespace, the renderer shows that group's items whose `label` starts with the rest of the word, ignoring case, in the node's order, at most 8. Up and Down move the selection; Enter, Tab or a click replaces the trigger and the typed word with `insert` (so `insert` includes the trigger and any trailing space, e.g. `"/compact "`); Escape closes the list and keeps the text. With the list closed every key behaves as before.

The renderer filters locally and calls no plugin while the user types, so put the whole list in the node when you render it. If two groups share a trigger, the first is used. A composer without `suggest` behaves as before. `nacho.ui.conversation` fills a `/` group from `service.commands` → `list`.

---

## 6. Agent Self-Editing Permissions & Recovery

The `nacho.plugin-devtools` plugin exposes live self-editing tools grouped into 4 scopes (all **enabled by default**, and toggleable anytime in **Settings → Devtools** or by disabling the plugin completely):
- **`inspect`**: `plugin_list`, `ui_inspect`, `nacho_docs`, `plugin_repo_list`
- **`live_ui`**: `ui_set_theme`, `ui_set_layout`, `ui_register_surface`, `ui_remove_surface`
- **`plugin_toggle`**: `plugin_enable`, `plugin_disable`, `plugin_revert`
- **`plugin_install`**: `plugin_load_file`, `plugin_load_wasm`, `plugin_unload`, `plugin_install`, `plugin_repo_add`, `plugin_repo_refresh`, `plugin_scaffold`

### Safe-Mode Recovery
If a custom UI plugin or disabled UI panel ever breaks your layout, launch with `--safe-mode`:
```bash
nacho-gpui --safe-mode
# or
nacho-host-local serve --safe-mode
```
Safe mode skips loading persisted WASM overrides and persisted disabled-plugin states for that boot so you can inspect, fix, or revert plugins cleanly.
