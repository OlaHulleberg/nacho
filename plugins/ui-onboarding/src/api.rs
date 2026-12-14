use crate::{
    flow,
    host::{Host, HostError, decode, encode},
    manifest::*,
    state::State,
    ui,
};
use nacho_contracts::ui::UiSurface;
use serde_json::{Value, json};

pub(crate) async fn mount(host: &impl Host) -> Result<(), HostError> {
    let req = json!({"id":SURFACE,"plugin_id":ID,"service":UI_SERVICE,"slot":"startup","priority":100,"scoped_invalidation":true});
    let _ = host.call(SHELL, "register_slot_provider", req).await;
    Ok(())
}

#[cfg(feature = "native")]
pub(crate) async fn unmount(host: &impl Host) -> Result<(), HostError> {
    host.call(SHELL, "unregister_plugin", json!({"plugin_id":ID}))
        .await?;
    Ok(())
}

pub(crate) async fn dispatch(
    host: &impl Host,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match (service, method) {
        (UI_SERVICE, "render_ui") => {
            let Some((state, plugins)) = State::load(host).await else {
                return Ok(Value::Null);
            };
            let root = ui::render(host, &state, &plugins).await;
            encode(&UiSurface {
                id: SURFACE.into(),
                plugin_id: ID.into(),
                service: UI_SERVICE.into(),
                priority: 100,
                root,
            })
        }
        (UI_SERVICE, "ui_action") => flow::act(host, decode(input)?).await,
        _ => Err(HostError::new("unknown_method", method)),
    }
}
