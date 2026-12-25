# UI action map

Scope: bundled UI producers and dispatch paths in the browser, GPUI (desktop and shared mobile renderer), and terminal. This maps **interactions**, not every RPC method. A plugin may generate additional actions dynamically. Those use the same primitive behavior; the client never needs to know which plugin is installed.

- **Local** — no round trip is needed to change the view. A subsequent persist operation can still fail.
- **Preview** — display the requested change over the latest host view; discard it on rejection and reconcile it on refresh. Do not replay an action to roll it back.
- **Pending** — acknowledge the action now but retain authoritative content until the host provides a result. A thin accent line (browser/GPUI) or corner spinner (terminal) covers foreground actions without a more specific preview. Buttons also retain their own loading/disabled feedback. No global input lock.
- **Background** — no foreground progress indicator for background dispatch (for example, browser dropdown warm-up). Live updates and errors follow the existing transport path.

## Renderer-owned paths

| Surface | Immediate behavior | What waits |
| --- | --- | --- |
| Input, paste, selection, caret, focus, keyboard navigation, suggestions, client-side insertion | Local draft edits; insertion never submits | Remote suggestions, search results, host-side validation |
| Composer attach, paste, drop, remove, record, transcribe | Local tray/removal and recording state where supported; browser thumbnail while reading | File bytes, upload, transcription, attachment support checks. Unread bytes cannot be sent. |
| Composer send, Enter, quick actions | Preview eligible text/media in the declared slot; isolate drafts by context | Slash-command results, remote turn ID, actual history/stream, errors. A rejected send must not overwrite subsequent typing. |
| Menus, context menus, tabs inside a picker, hover details, type-to-filter | Local opening, highlighting, filtering and dismissal | On-open population and action-specific results |
| Dropdown, side list, footer segment, model star | Preview selection within the matching menu section. Browser and GPUI also preview pin state. | Host catalogue, eligibility and actual applied configuration. Command-only menus are not selectors. |
| Switches, list items, choice cards, segmented buttons | Preview checked state, active item, alternate card or selected variant. Later choices own their preview. | Host preference, navigation content or validated value |
| Local collapsibles, scroll position, tail following, resizing, compact drawers, lightbox, gallery, zoom | Local. Dragging previews size and drop affordance. Opted-in keyed lists preview the new order on drop. | Persisted dimensions, remote history, file/image retrieval |
| Dialog dismiss, keyboard Escape, animated exits | Preview only the matching overlay or keyed subtree. Outside toggles can target an explicitly declared replacement. | Confirmations, new modal contents and side effects |
| Buttons, shortcuts, clickable tiles, menu commands, unrecognized extension controls | Use the declared preview first; otherwise pending. Clipboard, external links, local file pickers and OS actions use client handlers where supported. | Result of the actual operation; never synthesize a success toast, permission or downloaded file |

## Bundled surfaces and action families

The same action can appear as a switch, a shortcut, or a command. Preview behavior follows the rendered control, not a client-side allowlist of action names.

| Area / producer | Preview or local response | Pending or host-owned result |
| --- | --- | --- |
| Shell and registry | `set_view`, `select_session`, `back`, `new_thread`, `pick_thread`: destination selection and loading stage. Desktop `toggle_sidebar` changes rail width; `resize_sidebar` previews width. Compact pane navigation is local. | Destination contents, saved widths and focus layout. The stage does not reuse potentially stale pages. |
| Sidebar: active, archived, compact and search | `archive_session`, `unarchive_session`, `delete_session` remove the matching card; `undo_archive` dismisses the undo affordance. `toggle_archived` folds the section. `reorder_pinned_thread` moves the dragged row. `close_modal`, `cancel_sign_out` dismiss dialogs. | `pin_thread` / `unpin_thread` membership and section counts; `regenerate_title`, `rename_thread`, `save_title`; `open_search`, `set_search`, `clear_search`, `search_submit`, `search_next`, `search_previous`, `search_page`; sign-out request and confirmation |
| Conversation: prompt and live turn | `send_prompt` / `send_quick_prompt` where a submit template matches; `toggle_subagents_group` disclosure | `stop_turn`, `fork_session`, `retry_history`, `load_older_history`, tool/agent results, `open_file`, `download_file`, `open_download` |
| Follow-up tray | `followup_set_paused` previews the new heading; `followup_set_mode`, `followup_move_up`, `followup_move_down`, `followup_remove`, `followup_clear` preview changes to queued rows only | Scheduling, interruption, steering, delivery, counts and position-specific button enablement |
| Composer selectors | `set_runtime`, `set_project`, `set_model`, `set_reasoning`, `set_permission_mode`, `toggle_pin_model` on selectable entries | `refresh_models`, `sync_stale_models`, model availability and granted permissions |
| Decisions, approvals, inbox | `select_option` previews single/multiple answers. Final `next_step`, `submit_text:…`, and `resolve` remove their own card. Inbox links navigate. | Intermediate next/previous question contents, validation, decision resolution and execution; a hidden card is not authorization |
| Workbench: changes, files, agents, lineage and extension tabs | `set_drawer` selects the tab; `select_file` highlights the row. `toggle_changes`, `toggle_lineage`, `toggle_previous_agents` fold details. `close_drawer`, closing via `toggle_panel` or entering focus hide the pane. | Opening a missing pane, remaining focus layout, tab contents, diff, `show_all_previous_agents`, `refresh`, `pull_changes`, `sleep_compute` |
| Settings, appearance, accounts, workspaces, permissions, titles | Settings navigation through `set_view`; `set_attachment_retention` checkmarks; artwork, system-titlebar, scope and policy switches; title mode/model selectors; dialog cancellation | Theme palette/window changes, `set_settings_tab` redirects, workspace picker/add/removal, account sign-out, reset overrides, save title instructions |
| Plugin manager, repositories, devtools | `set_plugin_tab`, `set_plugin_filter`, `set_plugin_category` segmented controls. Local search typing, toggles, detail dismissals. | Catalogue results and details; browse/load, enable/disable/unload, install/update/revert, repository search/add/remove/refresh/submit, repository authorization, polling and sign-out |
| Compute: routing, budget, agents, providers, runtime and integration sheets | Runtime, routing, host, spend-mode and cap segments; enablement, harness and MCP switches; `toggle_expand_agent`, `toggle_expand_api_provider`, `close_sheet`, banner dismissals | Opening editors, custom caps, connection checks, credentials and tests, connect/disconnect confirmations, integration refresh/reset, install/update, sign-in, codes, poll, logout |
| First run | `local`, `continue`, `next`, `back`, `finish` replace the step with a loading state | Discovery, account switch, deployment, restore, sync, CLI selection and connect progress; never claim enrollment early |
| Usage and limits | Tab, period and grouping segments plus provider/environment selectors | Shortcut cycling without a selected control, charts, totals, refresh and limits |
| Runtime, agent host, sandbox registry and provider integrations | Switches/selectors for enabled state, overage, harness, host, idle timeout, strategy, machine type and presets when provided; dismissible notices | Health/version probes, setup, endpoint/field saves, host updates, VM sleep/reset, snapshots, CLI/key detection and authorization |
| Repository integration and write policies | Policy selectors, coauthor switches and dismissal controls | Connection, device flow, installation, identity changes, sign-out, grants and resets |
| Updater | Notice/banner dismissal and auto-update switch | Check, retry, save/reset feed, component/plugin updates, progress, install and restart |
| Orchestration, swarm, voice and contributed actions | Client-side insert, record controls, mode selectors and any contributed preview | Cancel task, stop member, post message, transcription, remote decisions and extension-defined results |

## Motion at the preview boundary

Animate a change of **visible state**, not each dispatch, render or snapshot. The same affordances apply to keyboard and pointer activation. No interaction waits on a timer. The terminal keeps its cell geometry and pending spinner; the following timings are for graphical clients.

| Change | Visual response |
| --- | --- |
| Submit from the welcome screen | Lift the preview row in 160 ms. Move the composer from its old **bottom** edge to the dock over 330 ms. A shorter draft or disappearing attachment tray must not pull the dock away from the bottom. |
| Send in a thread, queue a follow-up, submit media only | Lift just the preview above the dock. Don't replay a second entrance on the pending or recorded user row. Keep distinct selectable text identities. Unmatched commands still get ordinary waiting feedback. |
| Navigate, switch threads, start a thread or change setup step | Change selection immediately. Ease in the declared placeholder, then reveal the destination (or restored page) without leaving the old page interactive. Never stagger historical rows. |
| Choose an item, segment, tab, menu option or star | Blend the changed fill or tint in about 100–140 ms. Keep the existing switch travel, press, menu and tray animations. Don't move adjacent controls to emphasize a choice. |
| Fold a group or swap a panel | Reveal in 160 ms, fold in 120 ms. Use the declared replacement, not a copy of a stale pane. Existing keyed column motion handles the room gained or lost. |
| Reorder by button or drag | Move keyed siblings over 210 ms; a rejected move returns to host order. On Web, dip the descending row out where labels would cross. |
| Remove or dismiss | Use the matching exit or sheet motion. Keep exiting DOM out of the focus order; on refusal, restore interaction immediately and reverse keyed exits from the painted frame. |
| No matching preview | Ease in the thin accent line once per busy interval. No simulated completion percentage or success signal. Background work stays quiet. |

With reduced motion, show the same projected state at its final geometry. Reconciliation, draft recovery, focus, and scroll ownership are independent of animation playback. See [motion and identity](UI_GUIDE.md#motion-and-identity) for capture and retargeting conventions.

## Review checklist

1. Inventory emitted UI nodes, keybindings and `ui_action` handlers together. Include nested menu entries, matching client actions, optional slots and compact surfaces. Do not mistake backend-only APIs for clickable controls.
2. Prefer a local interaction, then a reversible presentation hint. Keep pending feedback when the next value depends on fresh data, validation, credentials or an external operation. Never include secret values or an entire transcript in a preview.
3. Test with the request held open, then reject it. Repeat with an intervening snapshot, a second selection, and a different control sharing the same action. Verify the original host snapshot and outgoing action count.
4. Regression coverage: `crates/nacho-contracts/src/ui/preview/tests.rs`, `crates/nacho-web/web/tests/craft.test.js`, renderer tests, native UI plugin suites and `crates/nacho-host-local/tests/full_harness_e2e.rs`.
