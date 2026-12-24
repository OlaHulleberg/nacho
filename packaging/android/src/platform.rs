use nacho_contracts::ui::{UiClientContext, UiFormFactor, UiInput, UiViewport};

pub fn client_context(viewport: UiViewport) -> UiClientContext {
    UiClientContext {
        os: "android".into(),
        form_factor: UiFormFactor::Mobile,
        input: UiInput::Touch,
        viewport,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_window_does_not_turn_an_android_device_into_a_desktop() {
        for viewport in [UiViewport::Compact, UiViewport::Medium, UiViewport::Wide] {
            let context = client_context(viewport);
            assert_eq!(context.viewport, viewport);
            assert_eq!(context.os, "android");
            assert_eq!(context.form_factor, UiFormFactor::Mobile);
            assert_eq!(context.input, UiInput::Touch);
        }
    }
}
