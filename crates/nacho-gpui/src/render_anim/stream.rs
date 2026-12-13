use std::cell::RefCell;
use std::time::Instant;

use gpui::SharedString;

use crate::ui_renderer::RenderCtx;

#[derive(Default)]
struct Stream {
    target: String,
    visible: usize,
    last_frame: Option<Instant>,
}

impl Stream {
    fn advance(&mut self, text: &str, now: Instant) -> usize {
        if self.last_frame.is_none() || !text.starts_with(&self.target) {
            self.visible = text.len();
        }
        if self.target != text {
            self.target.clear();
            self.target.push_str(text);
        }
        let elapsed = self
            .last_frame
            .replace(now)
            .map_or(0., |at| now.duration_since(at).as_secs_f32());
        if self.visible < text.len() {
            let rest = &text[self.visible..];
            let fraction = 1. - (-elapsed * 18.).exp();
            let step = ((rest.chars().count() as f32 * fraction).ceil() as usize).max(1);
            self.visible += rest
                .char_indices()
                .nth(step)
                .map_or(rest.len(), |(at, _)| at);
        }
        self.visible
    }
}

pub fn visible_text<'a>(rctx: &mut RenderCtx<'_, '_>, id: &str, content: &'a str) -> &'a str {
    if rctx.cx.reduce_motion() {
        return content;
    }
    let state = rctx.window.use_keyed_state(
        SharedString::from(format!("stream-{id}")),
        rctx.cx,
        |_, _| RefCell::new(Stream::default()),
    );
    let end = state
        .read(rctx.cx)
        .borrow_mut()
        .advance(content, Instant::now());
    if end < content.len() {
        if let Some((state, ix)) = rctx.virtual_row.clone() {
            rctx.window.on_next_frame(move |_, _| {
                if ix < state.item_count() {
                    state.remeasure_items(ix..ix + 1);
                }
            });
        }
        rctx.window.request_animation_frame();
    }
    &content[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn remounts_and_replacements_are_immediate_but_appends_reveal_unicode_progressively() {
        let mut stream = Stream::default();
        let start = Instant::now();
        assert_eq!(stream.advance("first", start), 5);
        let target = "first 🐱 świat 🪐";
        let end = stream.advance(target, start + Duration::from_millis(16));
        assert!(end > 5 && end < target.len() && target.is_char_boundary(end));
        assert_eq!(
            stream.advance("changed", start + Duration::from_millis(32)),
            7
        );
        assert_eq!(Stream::default().advance(target, start), target.len());
    }
}
