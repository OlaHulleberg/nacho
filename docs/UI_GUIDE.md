# Nacho Live UI & Theming Guide

Nacho's GPUI renderer (`nacho-gpui`) is a pure, domain-agnostic primitive renderer. Every window frame, sidebar, header, chat stream, settings panel, theme, and widget is produced dynamically by plugins calling `service.ui` (`nacho.ui-registry`).

You can edit Nacho's UI **live** in two ways:
1. **Instant (zero compile):** Call `ui_set_theme`, `ui_set_layout`, or `ui_register_surface` to tweak colors, layout, or inject declarative UI panels immediately.
2. **Full Stateful WASM Plugin (~1–2s rebuilds):** Scaffold a `wasm32-wasip2` plugin that registers a dynamic `UiProvider` (`render_ui`), handles button/toggle clicks (`ui_action`), persists state in `service.storage`, and hot-swaps live via `plugin_load_file` / `plugin_load_wasm`.

---

## 1. Core `service.ui` vs Framework `service.ui.shell`

Nacho splits UI ownership into two clean layers:

1. **Core Window Registry (`service.ui`, `nacho.ui-registry`) — Pure Replace:**
   - Has **zero slot or shell layout concepts**.
   - Renders the highest-priority active window-root provider/surface (falling back to the next active root if one fails), plus merged `ThemePatch`, `LayoutPatch` (`use_system_titlebar`), and `UiKeybinding`s.
   - Because Core is pure replace, any plugin can disable `nacho.ui.shell` (or register a higher-priority root provider—even a tab host running multiple UI frameworks side-by-side) and take over 100% of the window.

2. **UI Framework Plugin (`service.ui.shell`, `nacho.ui.shell`) — Composable Slots & Extensions:**
   - `nacho.ui.shell` is an ordinary, 100% replaceable Framework plugin registered on `service.ui` at priority `0`.
   - Both bundled plugins (`ui-sidebar`, `ui-conversation`, `ui-workbench`) and external plugins extend it through the exact same `service.ui.shell` methods:
     - `register_slot_provider` / `register_slot_surface` — attach dynamic or static nodes to a named slot.
     - `register_view` — add a top-level view (automatically appears in the Workspace switcher and renders its slot when selected).
     - `register_settings_section` — add a custom tab inside the Settings page.
     - `register_drawer_tab` — add a custom tab inside the right workbench drawer.
     - `list_extensions`, `render_slot`, `unregister_plugin`, `get_state` — active-plugin filtered via `service.kernel_control`.

| Shell Slot Name (`service.ui.shell`) | Where it renders | Behavior |
|---|---|---|
| `left_rail` | Left sidebar (`ui-sidebar`, priority `10`) | Stacked vertically if multiple providers target it. |
| `center_stage` | Main workspace (`ui-conversation`, priority `10`) | Default active view slot when `active_view == "chat" \| "plugins" \| "settings"`. |
| `right_drawer` | Slide-out workbench drawer (`ui-workbench`, priority `10`) | Shown when drawer is open. |
| `sidebar_top` | Inside expanded sidebar, right below top bar | Additive extension slot (zero-height when empty). |
| `sidebar_footer` | Inside expanded sidebar, above profile dock | Additive extension slot (zero-height when empty). |
| `header_extra` | Inside chat top header bar, before right controls | Additive extension slot (zero-height when empty). |
| `composer_top` | Directly above the chat composer card | Additive extension slot (zero-height when empty). |
| `status_bar` | Thin bottom bar below main workspace | Additive extension slot (zero-height when empty). |
| `overlay` | Root-level modal layer above any active view | Additive extension slot for standalone modal plugins; `Spacer` nodes are dropped. |

**Tip:** To **add** a widget without touching existing panels, register on `service.ui.shell` using one of the additive slots (`header_extra`, `sidebar_top`, `sidebar_footer`, `composer_top`, `status_bar`) or register a custom view/settings section/drawer tab. To **replace** the entire UI, disable `nacho.ui.shell` (or out-prioritize it on `service.ui`).

---

### Immediate action feedback

Clients render previews locally while the host handles the original action. They never patch the authoritative snapshot with preview data. A rejection removes the preview, so intervening host updates are retained. Keep IDs stable and unique:

- A modal closes when its own backdrop, Escape or a child invokes its `dismiss` target. Use a keyed box with `style.exit.on` for a dismissible inline widget. Include only actions that should remove the widget, not intermediate form steps.
- A dropdown with an active item previews another enabled item with the same plugin, service and action. Keep command items on separate actions. Use `style.action_preview: {kind: "choice", group: "question-1", alternate: <node>}` on a clickable to show the opposite selection state. Omit the group for independent toggles.
- Put `style.action_preview: {kind: "navigate", on: [{service, action_id}], placeholder: <node>}` on a keyed destination box. The placeholder replaces its children while navigation is pending. Use non-interactive content until the host supplies the actual destination.
- A box with `style.submit_preview` binds submitted text to a selectable text node in its replacement. Use a distinct key per draft context and a bounded replacement. The composer keeps later edits if a submission fails.

- Mark a **keyed box** containing only mutually exclusive action buttons with `style.action_preview: {kind: "segments", selected: "secondary", unselected: "ghost"}`. Include decorative labels or badges, but keep unrelated buttons outside the group.
- For a keyed box with a header followed by optional detail rows, use `{kind: "disclosure", on: {service, action_id}, expanded: true}`. Only a header action folds the group. Expansion reserves a spinner until the host supplies the details.
- Use `{kind: "reorder", earlier: {service, action_id}, later: {service, action_id}}` on a keyed box of keyed rows. Omit both actions for drag-and-drop ordering on a keyed scroll or box. The source and destination must share a drag channel. The preview stops applying once either row moves.
- Use `{kind: "replace", on: [{service, action_id}], replacement: <node>}` to replace a whole keyed box, including its geometry, even when a shortcut or an outside button triggered the action. Use different keys for different host states. Use `navigate` instead to preserve the container.
- Give switches and list items stable IDs. List items sharing a plugin, service and action form a selection set; a declared navigation destination takes precedence. A dropdown's primary list, side list and footer picker reconcile independently.

See the [interaction map](ui-action-map.md) for the distinction between local changes, reversible previews and pending-only actions.

Previews are presentation only. Never use one to authorize an operation, execute a command, or infer that a request succeeded.

## 2. ThemePatch & LayoutPatch

### `ThemePatch` (via `ui_set_theme` or `service.ui` → `"set_theme_patch"`)
Higher `priority` patches overlay lower-priority ones (`ui-theme-obsidian` uses priority `0`; use priority `50+` for overrides). Colors use `#RRGGBB` or `#RRGGBBAA` hex strings:

| Field | Example | Meaning |
|---|---|---|
| `mode` | `"dark"` / `"light"` | Base palette mode |
| `canvas` | `"#0E0F13"` | Main window background |
| `surface` | `"#14161D"` | Elevated surface / cards |
| `panel` | `"#12141A"` | Sidebar / header panel fill |
| `hover` | `"#1E222D"` | Interactive hover fill |
| `code_bg` | `"#0B0D11"` | Code & diff block fill |
| `user_bubble` | `"#1D2230"` | User message bubble fill |
| `border` | `"#262A36"` | Subtle divider / border |
| `text` | `"#F2F4F8"` | Primary foreground text |
| `muted` | `"#8E95A5"` | Secondary / muted text |
| `accent` | `"#FF6B2C"` | Primary accent color |
| `success` | `"#22C55E"` | Success tone |
| `warning` | `"#F59E0B"` | Warning tone |
| `danger` | `"#EF4444"` | Danger / error tone |
| `radius` | `10` | Base corner radius in px |

### `LayoutPatch` (via `ui_set_layout` or `service.ui` → `"set_layout_patch"`)
Window chrome options (all optional): `use_system_titlebar` (bool). Shell layout state (sidebar collapse, active view, drawer) lives inside `service.ui.shell`, not Core.

---

## 3. `UiNode` Primitive Reference

Every `UiNode` uses `#[serde(tag = "type", rename_all = "snake_case")]`:

### Layout & Containers
- `box`: `{ "type": "box", "style": NodeStyle, "children": [UiNode] }`
- `row` / `column`: `{ "type": "row", "gap": 8, "children": [UiNode] }`
- `grid`: `{ "type": "grid", "columns": 2, "gap": 8, "children": [UiNode] }`
- `card`: `{ "type": "card", "title": "Title", "tone": "default", "children": [UiNode] }`
- `scroll`: `{ "type": "scroll", "id": "my-scroll", "style": NodeStyle, "mode": "standard"|"virtualized_top"|"virtualized_tail", "on_near_start": UiActionTarget?, "on_near_end": UiActionTarget?, "children": [UiNode] }`
  - Use `virtualized_top` for large top-down feeds/queues (infinite scroll via `on_near_end`) and `virtualized_tail` for chat/log streams that follow the bottom.
- `overlay`: `{ "type": "overlay", "id": "my-modal", "dim_backdrop": true, "dismiss": UiActionTarget?, "children": [UiNode] }` — renders in a top-level deferred modal layer with backdrop occlusion and click-outside dismiss.
- `split_pane`: `{ "type": "split_pane", "id": "main-split", "axis": "horizontal"|"vertical", "initial_ratio_pct": 35, "min_first_px": 220, "min_second_px": 320, "first": UiNode, "second": UiNode }` — smooth 60fps draggable split panes with per-ID client state.
- `clickable`: `{ "type": "clickable", "id": "...", "style": NodeStyle, "active": false, "service": "...", "plugin_id": "...", "action_id": "...", "payload": {}, "children": [UiNode] }`
- `spacer`: `{ "type": "spacer" }`
- `divider`: `{ "type": "divider" }`
- `window_controls`: `{ "type": "window_controls" }`. Include once inside a top-row `box` with `"window_region": "drag"`. GPUI places the controls at the desktop’s preferred window edges, reserving space across adjacent draggable headers. Web and terminal renderers omit this marker.

### Content

Use Unicode emoji directly in text and Markdown (e.g. `Ready 👍🏽`), not icon names or image URLs. Desktop uses the system color emoji font on macOS and Windows. Linux desktop and the browser have a bundled [Noto Color Emoji](https://github.com/googlefonts/noto-emoji/tree/v2.051) fallback ([license](../assets/fonts/OFL.txt), [rebuild script](../scripts/build-emoji-font.py)). The TUI keeps emoji sequences together when editing and wrapping; appearance depends on the terminal and its fonts.

- `text`: `{ "type": "text", "value": "Hello", "tone": "default", "bold": false }`
- `rich_text`: `{ "type": "rich_text", "value": "Title", "size": "sm", "tone": "default", "bold": true, "mono": false, "color": "#1d9bf0", "size_px": 15, "weight": "semibold" }` (`size`: `xs`, `sm`, `base`, `lg`, `xl`; optional `weight`: `normal`, `medium`, `semibold`, `bold`)
- `selectable_text`: `{ "type": "selectable_text", "id": "...", "value": "...", "size": "sm", "tone": "default" }`
- `markdown`: `{ "type": "markdown", "id": "...", "content": "**Bold** and `code`" }`
- `icon`: `{ "type": "icon", "name": "sparkles", "size": 14, "tone": "accent", "color": "#f91880" }` — supports any Lucide icon name (`sparkles`, `cpu`, `terminal`, `zap`, `flame`, `heart`, `clock`, `sliders-horizontal`, `palette`, `wrench`, `layers`, `check`, `x`, `plus`, `trash-2`, `refresh-cw`, `panel-left`, `folder`, `git-branch`, `bot`, `users`, `eye`, `search`, `globe`, `copy`, `link`, `settings`, `plug`, etc.) **or inline SVG** (`"svg:<svg ...>...</svg>"`).
- `image`: `{ "type": "image", "id": "hero", "source": { "kind": "url", "url": "https://..." } | { "kind": "asset", "name": "nacho-logo" } | { "kind": "base64", "mime_type": "image/png", "data_base64": "..." }, "width": 48, "height": 48, "radius": 24, "fit": "cover"|"contain"|"fill"|"scale_down", "alt": "Avatar", "lightbox": false }` — remote `http`/`https` images load asynchronously through a bounded LRU cache (`256` entries / `64 MiB`).
- `badge`: `{ "type": "badge", "label": "LIVE", "tone": "accent" }`
- `status_dot`: `{ "type": "status_dot", "tone": "success", "size": 8 }`
- `key_value`: `{ "type": "key_value", "key": "Tokens", "value": "12.4k" }`
- `progress`: `{ "type": "progress", "value": 42, "max": 100, "label": "Build" }`
- `code`: `{ "type": "code", "value": "fn main() {}", "language": "rust" }`
- `diff_view`: `{ "type": "diff_view", "path": "src/lib.rs", "additions": 3, "deletions": 1, "lines": [...] }`
- `spinner`: `{ "type": "spinner", "label": "Working...", "size": 18 }`
- `avatar`: `{ "type": "avatar", "asset": "nacho-logo", "size": 20, "rounded": 6 }`
- `image_gallery`: `{ "type": "image_gallery", "id": "...", "images": [...], "thumb_size": 72 }`

### Controls & Inputs
- `action_button`: `{ "type": "action_button", "id": "my-btn", "label": "Run", "icon": "zap", "tooltip": "Run selected task", "variant": "secondary", "service": "service.my_plugin", "plugin_id": "community.my-plugin", "action_id": "click", "payload": {}, "field_ids": [] }`
  - Use `primary` for the main action, `secondary` (default) for alternatives, `ghost` for quiet actions and `danger` for destructive ones. Give `icon` and `compact_icon` an action-oriented `tooltip`. Reserve the 22 px compact variant for constrained slots such as row actions.
  - Pair a `split_primary` action with a `split_menu` dropdown in a horizontal box with zero gap. Give each half a distinct ID and label so they can be activated independently.
  - For a composer, bind `circle_send` to its `field_ids`. An empty draft cannot be sent. `circle_stop` interrupts without consuming the draft. Both provide default icons.
  - Set `disabled: true` to make an action unavailable, or `loading: true` to show a spinner and block activation. Keep the same ID, label and icon while work is pending.
- `toggle_switch`: `{ "type": "toggle_switch", "id": "...", "label": "Enabled", "checked": true, "service": "...", "plugin_id": "...", "action_id": "...", "payload": {} }`
- `list_item`: `{ "type": "list_item", "id": "...", "icon": "sparkles", "title": "Row", "subtitle": "Sub", "badge": "New", "active": false, "service": "...", "plugin_id": "...", "action_id": "...", "payload": {} }`
- `collapsible`: `{ "type": "collapsible", "id": "...", "title": "Details", "subtitle": null, "trailing": "ok", "icon": "terminal", "tone": "default", "default_open": false, "children": [] }`
  - With just a title, the chevron follows the label. With an icon, subtitle or trailing status it leads the row. Use a stable, unique ID so expanding one disclosure never opens another.
- `text_input`: `{ "type": "text_input", "field_id": "my_field", "placeholder": "Type...", "value": "", "masked": false, "service": "...", "plugin_id": "...", "submit_action": "submit" }`
- `dropdown`: `{ "type": "dropdown", "id": "...", "label": "Pick", "variant": "secondary", "placement": "bottom", "items": [...] }`
  - Add `"detail": {}` to a main list item to reveal its full label on hover or keyboard highlight. An optional `description` adds a muted hint. The search field also matches `identifier` and `tags`, so `"detail": { "identifier": "archive/2026", "tags": ["Read only"] }` makes the item searchable without repeating metadata in the preview.
- `composer`: `{ "type": "composer", "field_id": "prompt", "placeholder": "Ask anything...", "service": "...", "plugin_id": "...", "action_id": "send_prompt", "supports_attachments": false, "attachment_scope": null, "bottom_left": [UiNode], "bottom_right": [UiNode], "suggest": [{ "trigger": "/", "items": [{ "label": "compact", "detail": "Compact the conversation", "insert": "/compact " }] }] }` — a multi-line field whose Enter dispatches `action_id` with `{ "text" }` (plus `"images"` when attached via `supports_attachments`, or `"attachments": [AttachmentRef]` when `attachment_scope` is set). Setting `attachment_scope` to a non-empty scope ID switches the paperclip, drop, and paste flow to upload any file (up to 50 MiB, up to 10 per message) through `POST /files` (`service.file_store`) with `X-Scope-Id` and renders image thumbnails plus compact file chips in the tray; leaving `attachment_scope` unset preserves the existing `supports_attachments` image-only behavior. Optional `suggest` offers a list for a trigger character as the user types: the renderer shows the items whose `label` starts with the typed word (at most 8) and replaces the word with `insert` on Enter, Tab or click (see `PLUGINS.md`, Offering Composer Suggestions).

**Images in chat.** Click a thumbnail in chat history to open the lightbox, zoom, pan, or move between images. A preview means the image is available to display, not necessarily that the model saw it. For a vision-capable model, Nacho sends PNG, JPEG, WebP and GIF uploads as images (up to 10 MiB each, 10 images per message). Before a remote turn, the runtime registry reads eligible uploads on the sending host so the worker doesn't need access to the local file store. Missing or unsupported files remain file references. If an earlier turn only sent a file reference, reattach the image in a new message.

**Downloadable outputs.** Use an `action_button` with `action_id: "download_file"`, a stable `payload.id`, and a plain filename in `payload.name`. Return `{ "ok": true, "data": { "download": { "file": { "id": "...", "name": "...", "mime_type": "text/csv", "size_bytes": 1 }, "bytes_base64": "YQ==" } } }` only on request. For large files return `download_url` instead of `bytes_base64`. Mint an HTTPS URL only when resolving a preview or download; never put file bytes or links in the snapshot or event. The client checks the ID, name and declared size. Desktop prompts for a destination, terminal saves under `~/Downloads` without overwriting, and both stream remote files to disk with a byte count check. Web hands remote transfers to the browser's download manager and uses a blob only for inline data.

**Open and preview.** Pair an `open_download` split primary action with a `split_menu` dropdown containing `download_file`. Both actions return the same download response. Include `mime_type` and `size_bytes` alongside the ID and name in the payload. For PNG, JPEG, GIF and WebP files up to 10 MiB, use an `image` node with `lightbox: true` and `source: { "kind": "download", "service": "...", "plugin_id": "...", "payload": { ... } }`. It requests `download_file` for the thumbnail without saving anything. Desktop and web open supported images in the lightbox. Otherwise, native clients save to `~/Downloads` and open common documents and media with the system viewer; unknown or executable file types are saved without launching. Web falls back to the browser's download manager.

In the conversation plugin the agent calls `attach_file({"path":"report.csv"})` for a workspace file, or `attach_file({"path":"results/chart.png","source":"container"})` for a Linux sandbox file, once per deliverable before its final answer. Paths must be relative and non-hidden. Mentioning a path, running a command, or modifying source does not publish it. The tool stores the completed file before logging an `assistant_attachment` event (attachment metadata and original session ID only). Replays and forks preserve the reference. The UI groups unique outputs under the final assistant message of that turn. Downloads require access to the originating runtime but never read the live workspace or wake a sandbox.

**Cloud storage.** R2 is optional. Without it, you can still deploy, run threads and attach files up to 4 MiB using inline storage. To support larger files, deploy the updated Worker with its private `NACHO_STORAGE` R2 binding and the corresponding sandbox integration. For large deliverables generate the file under `dist/` in Linux (outside source sync), then call `attach_file({"path":"dist/video.mp4","source":"container"})`. The limit is 512 MiB per object. Cloudflare Containers stream the file to R2; Boat sends retryable 8 MiB parts through a write-only grant. Sandbox credentials never include R2 keys. Completed objects live under `nacho/outputs/v1/` in the same private bucket; no public bucket or S3 credentials are needed. Anyone with a download link can read that one file for up to 10 minutes, never past the file's expiration. Click **Download** again for a fresh link while the file is available.

**Retention.** In **Settings → Attachments**, choose 7, 30 (default), 90 or 365 days for new assistant attachments. Existing files keep their deadlines. Older snapshots without a deadline remain readable. This setting does not affect files you upload in the composer.

The card shows the expiration date in UTC. At the deadline the file stops accepting downloads, even if cleanup hasn't run yet. The card stays in the conversation marked **Expired**. Cloud cleanup uses durable timers and doesn't need a running sandbox. Local cleanup resumes when you reopen Nacho.

Archiving a thread doesn't delete files. A fork that includes the attachment shares the original deadline. Permanently deleting the last thread that references a file removes it early. If you're offline, Nacho retries cloud changes on sync.

For a rejected input, an action may return `ok: false` with a `message` and `data.invalid_field` naming one submitted field. Web shows the error inline until the next edit if the unmasked field still has the rejected value. Other clients display the message through their usual feedback.

### Local multi-step forms
Set `style.local_form` on a keyed box to keep edits and navigation in the client. Supply unique `next_id` and `back_id` button IDs, a `submit` action target, a zero-based `initial` index and an ordered `pages` array. Each page has an `id`, an `input` and its own `children`. Put the initial page's children directly in the box instead, with working server actions for older clients. Reuse the navigation IDs on every page.

- `choice`: provide `multiple`, `min`, optional `max`, and `options` with a clickable `id`, submitted `value` and initial `selected` flag. Use a choice action preview for the alternate selected/unselected appearance. One single-choice option may include a `text_input` node to collect a custom, nonempty answer in place of its value. An optional `count_key` identifies a box containing one rich-text selection count.
- `text`: provide `field_id`, `value`, `required` and optional `max_length`. Bind the field to the Next button and set its Enter action.

Only the last step dispatches `submit`. Its payload includes `answers` in page order, each with `step_id` and either `selected` (option values in display order) or `text` (trimmed, or null). Validate the entire submission in the service. Drafts are client-side, not saved to the host on each edit. Pair the submit target with `exit` for immediate dismissal and rollback on rejection.

### `NodeStyle` & Enum Values
- `axis`: `"vertical"` (default) | `"horizontal"`
- `hover_timestamp_ms`: optional Unix milliseconds on a box or clickable. Desktop and web show the viewer's local date and time alongside controls when a box has a direct horizontal child with a matching `reveal_on_hover_group`. Other timed blocks use a tooltip. Nested blocks can supply their own time; disclosure headers keep their icon labels and action buttons keep their tooltips.
- `bg`: `"transparent"`, `"canvas"`, `"panel"`, `"card"`, `"hover"`, `"code"`, `"accent"`, `"accent_soft"`, `"success_soft"`, `"warning_soft"`, `"danger_soft"`, `"user_bubble"`
- `border`: `"all"`, `"top"`, `"bottom"`, `"left"`, `"right"`
- `align`: `"start"`, `"center"`, `"end"`, `"stretch"`
- `justify`: `"start"`, `"center"`, `"end"`, `"between"`
- `tone`: `"default"`, `"accent"`, `"muted"`, `"success"`, `"warning"`, `"danger"`
- `animation`: `{ "kind": "fade_in"|"slide_up"|"slide_down"|"slide_left"|"slide_right"|"scale_in"|"spin"|"pulse", "duration_ms": 180, "easing": "ease_out"|"ease_in_out"|"linear", "repeat": false }`
- `exit`: `{ "kind": "fade"|"slide_up"|"slide_down"|"slide_left"|"slide_right", "duration_ms": 180, "collapse": true, "on": [{ "service": "...", "action_id": "..." }] }` — declarative optimistic exit motion paired with a stable `key`; clients animate out immediately on matching action dispatch and smoothly reverse if the action fails or the server keeps the keyed node.
- Dimensions: `gap`, `width`, `max_width`, `height`, `max_height` (takes precedence over `max_height_pct`), `padding_x`, `padding_y`, `radius` (px u16), `flex_grow` (u8), `center_x` (bool), `full_height` (bool).
- `resize_width`: `{ "min_px": 200, "max_px": 480, "min_remaining_px": 400, "default_px": 252, "on_resize": UiActionTarget }` — add a draggable right edge to a fixed-width, keyed `box` in a horizontal layout. Set `width` to the saved preference. Clients preview locally, reserve room for the rest of the window, and send the new pixel `width` in the action payload on release. Double-click resets to `default_px`.
- Per-node colors (`colors`): `{ "bg": "#15202b", "border": "#38444d", "hover_bg": "#1c2732", "hover_border": "#1d9bf0", "text": "#ffffff", "hover_text": "#1d9bf0" }` — optional `#RGB`/`#RRGGBB`/`#RRGGBBAA` overrides on any `box` or `clickable`.
- Positioning & layering:
  - `position`: `{ "kind": "relative" }` or `{ "kind": "absolute", "top": -24, "left": 16 }` (`top`/`right`/`bottom`/`left` are optional signed `i16` px offsets).
  - `overflow`: `"auto"` (default) | `"visible"` | `"hidden"` | `"scroll_x"` | `"scroll_y"`.
  - `z_index`: optional `u16` scoped to the current layer. Zero uses sibling order. Content cannot paint above dropdowns, drawers, overlays, context menus, the lightbox, banners, or toasts.
  - `opacity`: optional `u8` (`0..=100`).
  - `shadow`: `"none"` | `"sm"` | `"md"` | `"lg"`.
- Generic drag-and-drop (on any `box` or `clickable`):
  - `drag`: `{ "channel": "ticket", "payload": { "id": "INC-42" }, "preview_label": "INC-42" }`
  - `drop`: `{ "channel": "ticket", "service": "service.my_app", "plugin_id": "community.my-app", "action_id": "move_ticket", "payload": { "lane": "resolved" } }` — on drop, dispatches `ui_action` with `{ "target": <drop.payload>, "dragged": <drag.payload> }`.

### Declarative Keyboard Shortcuts (`service.ui` → `register_keybindings`)
Plugins register shortcuts dynamically without touching `nacho-gpui`:
```json
{
  "plugin_id": "community.triage",
  "bindings": [
    {
      "id": "next-ticket",
      "plugin_id": "community.triage",
      "chord": "j",
      "scope": "outside_inputs",
      "service": "service.triage",
      "action_id": "select_next",
      "payload": {},
      "priority": 10
    },
    {
      "id": "command-palette",
      "plugin_id": "community.triage",
      "chord": "cmd+k",
      "scope": "global",
      "service": "service.triage",
      "action_id": "toggle_palette",
      "payload": {},
      "priority": 50
    }
  ]
}
```
- `scope`: `"global"` fires even when a `TextInput`/`Composer` is focused; `"outside_inputs"` only fires when no text field is focused.
- `cmd` normalizes to `Command` on macOS and `Ctrl` on Linux/Windows. Higher `priority` wins; disabling or unloading a plugin automatically removes its bindings.

---

## 4. Recipes

### Recipe A: Instant Live Theme Change (Zero Compile)
Call `ui_set_theme`:
```json
{
  "mode": "dark",
  "canvas": "#0B0E14",
  "panel": "#10141D",
  "surface": "#151B26",
  "accent": "#FF7A18",
  "radius": 10,
  "priority": 60
}
```

### Recipe B: Instant Declarative Widget in Header (Zero Compile)
Call `ui_register_surface`:
```json
{
  "surface_id": "live.header-pill",
  "slot": "header_extra",
  "priority": 10,
  "root": {
    "type": "box",
    "style": {
      "axis": "horizontal",
      "align": "center",
      "gap": 6,
      "padding_x": 10,
      "padding_y": 4,
      "radius": 99,
      "bg": "accent_soft"
    },
    "children": [
      { "type": "icon", "name": "flame", "size": 12, "tone": "accent" },
      { "type": "text", "value": "Focus Mode", "tone": "accent", "bold": true }
    ]
  }
}
```

### Recipe C: Interactive Stateful WASM UI Widget Plugin
1. Call `plugin_scaffold` with `template: "ui_widget"`, `name: "focus-counter"`, `slot: "sidebar_footer"`.
2. Edit the generated `src/lib.rs` (implements `render_ui` returning `UiSurface` and `ui_action` updating `service.storage` and emitting `ui.updated`).
3. Compile with `CARGO_TARGET_DIR="$HOME/.local/share/nacho/plugin-target" cargo build --manifest-path ... --target wasm32-wasip2 --release`.
4. Call `plugin_load_file` with the compiled `.wasm` path — the live widget appears immediately in Nacho's sidebar and survives restarts!

### Recipe D: Live-Editing a Built-In UI Panel
1. Edit e.g. `plugins/ui-sidebar` or `plugins/ui-conversation` in the Nacho repo.
2. Build its WASM component: `cargo build --manifest-path plugins/ui-sidebar/Cargo.toml --target wasm32-wasip2 --release`.
3. Call `plugin_load_file` with `plugins/ui-sidebar/target/wasm32-wasip2/release/nacho_ui_sidebar.wasm`.
4. The kernel hot-swaps `nacho.ui.sidebar` live without restarting Nacho! Call `plugin_revert` with `plugin_id: "nacho.ui.sidebar"` anytime to revert to the bundled build.

### Recipe E: Blank-Canvas Full Application Takeover (Zero Core Edits)
1. Disable `nacho.ui.shell` (which cascades `nacho.ui.sidebar`, `nacho.ui.conversation`, and `nacho.ui.workbench` to `Pending` automatically) or disable all 4 UI plugins via `plugin_disable` / `service.kernel_control`.
2. Mount a standalone WASM plugin that registers a root provider on `service.ui` (`priority: 100`), registers its own `UiKeybinding`s, schedules background polls via `service.timer`, and renders a full custom desktop UI using `split_pane`, `scroll` (`virtualized_top`), `image`, `overlay`, `colors`, `position`, and `drag`/`drop`.
3. Every default sidebar, header, chat panel, and shortcut vanishes cleanly — Nacho becomes your bespoke native GPUI application.

---

## 5. Shared craft conventions

These are design targets for plugins and renderers. Keep the meaning in the plugin and implement layout, interaction and timing in clients. A missing theme, optional view or motion hint must leave the remaining controls usable.

### Tokens and geometry

Use the merged `ThemePatch` from section 2. Apply semantic tones and surface roles first. Pair status color with an icon and text. Preserve higher-priority overrides, including during overlay and theme changes. Check the final composited colors over selection fills and artwork using linearized sRGB relative luminance. Aim for 4.5:1 for ordinary text and 3:1 for large text, focus and meaningful control boundaries. A decorative separator can be quieter. Check Day accent and warning text separately on light surfaces.

| Purpose | Logical pixels |
|---|---|
| Spacing on a 4 px unit | 4 icon to label, 8 related controls, 12 row inset, 16 card inset, 24 gutter, 32 between sections |
| Desktop geometry where space permits | 46 chrome height, 252 expanded sidebar width, 782 maximum reading width |
| Hit targets | 32 desktop, 44 touch, optically center 14–16 glyphs with up to 1 px correction |
| Corner radius | 6 small control, 10 group, 14 floating surface, 16 composer |
| Type size / line height | 12/16 metadata, 13/18 controls, 15/23 prose, 14/21 code, 28/34 page heading, 48/54 welcome, 26/30 narrow Web welcome |

Align title baselines, use tabular figures for numeric comparisons and preserve code alignment. Verify the resolved serif and italic fallback faces. Respect platform window controls. Reserve access and Send/Stop before measuring the model label. Wrap controls or move secondary surfaces out of flow before controls collide. Expose complete truncated names on focus as well as hover.

### Keyboard and focus

- Follow reading order with Tab and Shift+Tab. Keep a visible 2 px focus indicator. Give icon actions accessible names and keyboard equivalents. Enter or Space activates a focused button immediately.
- Focus the first useful field in a modal, cycle Tab within the top modal and dismiss only the topmost eligible layer with Escape. Restore the invoker or the nearest surviving control after removal. Clear stale focus and bindings on unload.
- In a picker, arrows move the visible highlight and preview without committing. Skip disabled entries, keep the highlighted row in view, commit on Enter and cancel on Escape. Distinguish the current selection from the preview.
- In a composer, an active suggestion consumes Enter or Tab first. Respect input composition. Enter submits and Shift+Enter inserts a line break (Alt+Enter is also available in TUI). Preserve draft text, selection and attachment ownership on rejection. Keep shortcuts scoped as in section 3. Cmd/Ctrl+K opens thread and workspace search when registered.

### Motion and identity

| Interaction | Enter / exit or completion target (ms) |
|---|---|
| Button press, release / hover | 60, 100 |
| Menu | 140 / 100, travel ≤4 px |
| Disclosure | 160 / 120 |
| Sheet | 180 / 140, travel ≤8 px |
| Drawer and keyed row relocation | 200–220, drawer reveal offset ≤8 px |
| Submit preview to dock | about 320, full composer distance |

Press enabled action buttons and dropdown triggers to **0.97** of their resting size, centered inside the original hit target. Restore full size on release or cancellation, even when a menu stays open. Keep the pressed fill without scaling for reduced motion and fixed terminal cells.

Use `AnimationSpec` with ease-out and compare painted progress at 25%, 50% and 75% across clients. Check the actual transform and opacity. Use a stable `NodeStyle.key` and `LayoutTransition` for moving siblings, `SubmitPreview` for local acknowledgement. Retarget from current painted positions. Maintain one keyed message through acknowledgement and stream updates, preserve scroll anchors and render received text immediately. Keyboard focus and activation never wait for motion.

Reduced motion reaches final geometry on the first applicable paint, including when enabled mid-transition. Cancel repeating, entering and exiting motion. Render decoration as a still from first paint. Repeating motion runs at 30 fps while focused and visible, throttles to 12.5 fps (80 ms) while unfocused and visible, and pauses completely when the window is hidden or occluded. No global timer, event-bus frames, text-based identity or continuous per-frame layout reflows (one bounded ≤180 ms height reveal/collapse per user-initiated disclosure or `NodeStyle.exit` dismissal is allowed).

### Optional image patches

**Decision at `ee0b68c`** — keep one static `image` child and put an optional `image_patch_atlas` on its `box` style. The [media probe](../scripts/craft-audit/media-probe.cjs) exercised the existing Web image renderer. In Chromium 156 and 158 a two-pixel GIF changed while typing and with reduced motion, and blended colors at 1×, 1.25× and 2×. A background tab in Chromium 156 retained the GIF source. This does not measure hidden decoder work. Web requests pixelated sampling for inline cover PNGs. GPUI's `remote_image::scale_pixel_art` enlarges small static cover PNGs with nearest sampling. Its ordinary image path has no typing or menu reset and cannot promise a return to frame zero on hide. Replacing the child's source with animated media would also expose motion to older clients. Use a separate, optional hint for clients that implement all playback rules. This contract alone does not enable playback.

```json
{
  "type": "box",
  "style": {
    "key": "swatch-layer",
    "image_patch_atlas": {
      "source_width": 2, "source_height": 1,
      "atlas_width": 1, "atlas_height": 1, "rgba_base64": "/wAA/w==",
      "frames": [{"atlas_x": 0, "atlas_y": 0, "width": 1, "height": 1, "x": 1, "y": 0}],
      "timeline": [{"frame": null, "hold_ms": 2400}, {"frame": 0, "hold_ms": 160}]
    }
  },
  "children": [
    {"type": "image", "id": "swatch", "source": {"kind": "asset", "name": "swatch"}, "alt": "Two colors", "fit": "cover"}
  ]
}
```

- The static child owns size, fit, clipping, hits and the single alt label. With no hint, omit the field. Unsupported clients and TUI render the child normally. TUI paints the same single row on every repaint. Ignore the entire hint for an unsupported wrapper, unknown hint field, invalid metadata, missing media, decode error or mismatch with the still's intrinsic dimensions. Keep the child and other style fields intact.
- Dimensions and coordinates are unsigned 16-bit source pixels with a top-left origin. Both grids and every rectangle have positive dimensions. The atlas is row-major straight RGBA8, standard padded base64 without whitespace, exactly four bytes per atlas pixel. Limit the encoded field to 256 KiB and the combined declared still and atlas RGBA8 grids to 4 MiB. Check lengths and bounds with wide arithmetic before allocating. No network requests for patch data.
- Define 1–16 frames. Copy the rectangle starting at `atlas_x, atlas_y` to `x, y` without scaling. Both half-open rectangles must fit fully. Each frame composites over the original still. Transparent pixels preserve it, opaque pixels replace it, including any background needed to erase a prior pose. Apply a single nearest-sampled physical transform and cover crop to both layers. Keep type independent.
- A loop contains one or more holds, each ≥100 ms, total ≤30,000 ms (at most 300 holds). A zero-based frame index can repeat. Null or absent `frame` selects the still. Start on the still and encode the idle lead-in as the first hold. Resolve time locally, schedule only the next changed hold and invalidate only the image. Cache by content hash, release on unmount and switch themes atomically.
- Typing, menus, focus mode, a hidden window and scrolling out of view reset to the still and cancel wakeups, restarting after fresh idle. An unfocused but visible window keeps playback alive with 2× still holds while keeping micro-beats crisp. Keep artwork enablement independent of motion. For welcome art use 2.4 s initial idle, ≥85% still time per 14 s cycle and a 16 px safe inset around the subject on phones. Two alternating cycles can share one 28 s timeline. Limit differences to authored rectangles and keep other covers and thumbnails static.

### Verification and evidence

Use the [capture harness](../scripts/craft-audit/README.md) with isolated state. Record base and candidate SHA, platform, GPU activity, fonts, fixture, scale, input sequence and client-local differences. Keep original captures outside source. Compare the same machine and settings, including a neighboring interaction outside the changed surface.

1. Capture home, submit, resize and archive on real GPUI and Web in Day and Night at 1440×900 and 1024×720. Stress 900×640 with both side surfaces and 390×844 on Web. Dump real 80×24 and 132×40 terminals for shared contracts. Include short, long and localized labels.
2. Exercise pointer enter/down/up/leave, keyboard focus, Escape, interruption, rapid reversal, reduced motion from startup and mid-transition, and disable/re-enable/unload of an adjacent optional plugin. Fail on clipped or overlapping controls, hidden focus, stale actions, draft loss, duplicate messages, false success, silent errors or stationary anchors moving more than 1 px.
3. For motion, capture input-aligned 60 Hz video or lossless timestamped frames from 250 ms before input until 500 ms after settlement. Compare 0/50/100/150/220/320/500 ms and rest. Measure frame intervals separately from capture overhead over ten warm runs. Target p95 local acknowledgement ≤50 ms, p95 frame interval ≤20 ms at 60 Hz, and investigate stalls above 50 ms. Stills alone establish no timing result.
4. Verify unchanged pixels outside patch masks, fixed text bounds and matching grids at 1×, 1.25× and 2×. Test still-only, malformed and unknown hints, theme changes, scrolling, hiding and resuming. Check zero hidden decoration work, no redraw during unchanged holds, no decode on unrelated refresh and no per-frame transport.
