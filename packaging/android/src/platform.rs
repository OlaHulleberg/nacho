use nacho_contracts::ui::{UiClientContext, UiFormFactor, UiInput, UiViewport};

pub fn client_context(viewport: UiViewport) -> UiClientContext {
    UiClientContext {
        os: "android".into(),
        form_factor: UiFormFactor::Mobile,
        input: UiInput::Touch,
        viewport,
    }
}

