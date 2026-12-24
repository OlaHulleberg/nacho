# Client hints for UI plugins

Read the **requesting client**, not the computer running the plugin. The same plugin can serve a Linux desktop and an Android phone concurrently. GPUI supplies four optional presentation hints on snapshot, update and action requests. The UI registry and shell pass them to render providers, including nested slots. No device identifier, credentials or exact dimensions are included.

```json
{
  "slot": "status_bar",
  "client_context": {
    "os": "android",
    "form_factor": "mobile",
    "input": "touch",
    "viewport": "compact"
  }
}
```

- `os`: lowercase platform name such as `android`, `linux`, `macos` or `windows`.
- `form_factor`: `mobile`, `desktop` or `unknown`. An Android tablet window can be wide and still be mobile.
- `input`: `touch`, `pointer` or `unknown`. A preference, not an inventory of peripherals.
- `viewport`: `compact` below 600 usable logical pixels, `medium` from 600 to below 960, `wide` from 960, or `unknown`. A narrow desktop window remains a desktop.

These are **untrusted hints**, not authorization, capabilities, account state or proof of platform. Keep a useful default for older clients. Do not require a hint to access data or to perform an action. Prefer shared layout rules for sizing. Use platform hints for behavior such as showing touch instructions instead of keyboard shortcuts.

## Change layout without changing identity

Use `NodeStyle.media` on a box, clickable or scroll container. GPUI evaluates rules at paint time, including while resizing or showing the keyboard. For example, a row of related settings can stack in a narrow pane and use less padding on a short screen:

```rust
use nacho_contracts::ui::{Axis, NodeStyle, UiMediaRule};

let settings_row = NodeStyle {
    axis: Axis::Horizontal,
    gap: Some(12),
    padding_y: Some(12),
    media: vec![
        UiMediaRule {
            max_width: Some(479),
            axis: Some(Axis::Vertical),
            gap: Some(6),
            ..Default::default()
        },
        UiMediaRule {
            max_height: Some(479),
            padding_y: Some(4),
            ..Default::default()
        },
    ],
    ..Default::default()
};
```

Bounds (`min_width`, `max_width`, `min_height`, `max_height`) are inclusive logical pixels. All specified bounds must match. Rules apply in order, so a short, narrow pane gets **both** changes; later values win field by field. Width accounts for adjacent fixed/resized panes; inside a drawer the width is the drawer’s own content width. Height uses the visible window after safe-area and keyboard insets. Overlays use the window, not the pane. Use `max_width_px` to set the resulting style's width limit, not as a condition. With no matching rule the base style applies, including in clients that don't implement media rules.

Use `hidden: Some(true)` for redundant details such as a breadcrumb prefix, not the only entry point to an action. The [conversation and settings headers](../plugins/ui-conversation/src/nodes/header.rs) keep the current title and controls on one line without rebuilding a different tree. The [composer](../plugins/ui-conversation/src/chat/composer.rs) can omit a passive status strip on short screens, but keeps workspace and runtime choices when needed.

## Navigate in a narrow window

Mark a keyed `UiNode::Box` with `NodeStyle.compact_pane` and give it a short label and icon. Set `primary_selection` on the main pane. Keep that identity independent of width and focus: changing the selection returns to the primary pane, rotating or resizing does not.

- The [shell](../plugins/ui-shell/src/nodes.rs) marks the sidebar as a `drawer`. The [conversation header](../plugins/ui-conversation/src/chat/compact.rs) opens it with an ordinary button targeting service `client.pane`, action `open`, payload `{"key":"shell-rail"}`. The key must exist on the current surface. Use `close` with an empty payload to return. These actions are local and do not contact the host.
- The [GPUI renderer](../crates/nacho-gpui/src/render_layout/responsive/navigation.rs) keeps the selected conversation behind the drawer. The drawer takes 87% of the usable width, capped at 376 logical pixels. Tap outside, use Back/Escape or activate a close button to dismiss it. `dismiss_on` lists service/action pairs that should also close it, including selecting the already active item. The normal plugin request is still dispatched.
- Use `page` for a full-width secondary pane with its own opener and Back control, like the [workbench](../plugins/ui-workbench/src/nodes.rs). Unplaced secondary panes get a labeled shortcut. For navigation within a primary pane, supply a `back` action target, as the shell does for settings detail → index → previous view. Overlays and menus dismiss first.

The conversation owns the bottom of the window in portrait and landscape. Wide windows lay out all visible panes normally. Use compact placements when the request’s viewport is compact or medium, not based on OS.

## Read a hint

`render_ui` at the registry level accepts `UiRenderReq`, which has an optional `client_context`. For a shell slot or a `ui_action` call, use `UiClientRequest<T>`. Its request fields are flattened: `client_context` is a sibling of `slot` or `payload`, never part of the action payload.

```rust
use nacho_contracts::ui::{UiActionReq, UiClientContext, UiClientRequest, UiFormFactor, UiInput};
use serde::Deserialize;

#[derive(Deserialize)]
struct Slot {
    slot: String,
}

fn instruction(client: Option<&UiClientContext>) -> &'static str {
    match client {
        Some(c) if c.os == "android" && c.form_factor == UiFormFactor::Mobile => "Use Android Back to dismiss",
        Some(c) if c.input == UiInput::Touch => "Tap to dismiss",
        _ => "Dismiss",
    }
}

fn slot_label(input: UiClientRequest<Slot>) -> String {
    format!("{}: {}", input.request.slot, instruction(input.client_context.as_ref()))
}

fn action(input: UiClientRequest<UiActionReq>) -> UiActionReq {
    input.request
}
```

When delegating to a child slot, forward the same optional context on the **new request**, not in global state. Key any rendered-node cache and last-good result by the client hints that affect it. Discard stale asynchronous completions. Changing a breakpoint must not change the key of a selected thread or a draft.

The HTTP transport uses a single `x-nacho-ui-client` header containing the compact JSON **context object** (up to 512 bytes). Only a valid header is accepted for HTTP; body fields cannot supply this hint. In-process and RPC transports use the typed request. Absent hints remain absent. Changing hints triggers a fresh render even when the previous UI version would otherwise still be current.

See the [real registry/shell integration test](../plugins/ui-registry/tests/client_context.rs), [transport tests](../crates/nacho-host-local/tests/ui_client_context.rs) and [GPUI viewport test](../crates/nacho-gpui/tests/viewport.rs).
