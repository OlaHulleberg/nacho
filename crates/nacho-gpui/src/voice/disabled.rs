use gpui::AnyElement;
use nacho_contracts::voice::Dictation;

use crate::ui_renderer::RenderCtx;

#[derive(Default)]
pub struct Voice;

impl Voice {
    pub fn busy(&self, _key: &str) -> bool {
        false
    }

    pub fn has_audio(&self, _key: &str) -> bool {
        false
    }

    pub fn inject(
        &self,
        _keys: &[String],
        _payload: &mut serde_json::Map<String, serde_json::Value>,
    ) {
    }
}

pub fn control(
    _rctx: &mut RenderCtx<'_, '_>,
    _key: &str,
    _supports_audio: bool,
    _dictation: Option<&Dictation>,
) -> Option<AnyElement> {
    None
}

pub fn tray(_rctx: &mut RenderCtx<'_, '_>, _key: &str) -> Option<AnyElement> {
    None
}
