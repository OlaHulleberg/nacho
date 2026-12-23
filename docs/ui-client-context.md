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
